//! Paired channel text on the lab owner's admitted SDK client and Session.

use super::{
    ChannelReceiver, ChannelSender, Outbox, RoomConsent, SendError, Stop,
    publish_channel_membership,
};
use std::future::{Future, poll_fn};
use std::{num::NonZeroU64 as Id, sync::Arc};
use tokio::time::Instant;
use ts6_bindings::{ReceiptId, Session, chat::Message};
use ts6_session::{
    ChannelId,
    chat::{self, wire::ChannelRoute},
    control::{Capability, Context, Evidence, Target},
    ports::{AudioSource, Clock, Transport},
    roster::MemberId,
};
use tsclient_rs::{AbortSignal, Client};

pub(crate) const CHALLENGE: &str = "TS6 native Android check";
pub(crate) const REPLY: &str = "TS6 native Windows reply";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairSide {
    Android,
    Windows,
}

/// Reserve a fresh Control request and four consecutive Chat feed positions
/// for receive setup, grant publication, peer ingress and grant retirement.
pub struct PairPlan<'a> {
    pub side: PairSide,
    pub consent: RoomConsent<'a>,
    pub revision: u64,
    pub first_sequence: Id,
    pub request: Id,
    pub deadline: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairError {
    Sequence,
    Receiver(Stop),
    Grant(Stop),
    Sender(Stop),
    Stopped(Stop),
    Permission,
    Barrier(Stop),
    Enqueue(Stop),
    Send(SendError),
    UnexpectedMessage,
}

impl From<Stop> for PairError {
    fn from(stop: Stop) -> Self {
        Self::Stopped(stop)
    }
}

pub struct PairResult {
    pub received_text: String,
    pub peer: MemberId,
    pub channel: ChannelId,
    pub received_sequence: Id,
    /// Identity of the local SDK handoff. Use the Session for receipt state.
    pub sdk_handoff: ReceiptId,
}

impl PairPlan<'_> {
    /// Run with Tokio time enabled. The owner supplies isolation, the original
    /// admission and the same Outbox used by the Session's transport. Serialize
    /// the exchange with SDK/Session changes and give it the Chat feed until
    /// retirement. Propagate remote stop into `cancel`.
    ///
    /// First poll of `ready` signals local readiness. It must resolve `Ok` only
    /// while both sides have a ready receiver and a current grant for this run.
    pub async fn exchange(
        self,
        client: &Client,
        session: &Session<impl Transport, impl AudioSource, impl Clock>,
        outbox: &Outbox,
        cancel: AbortSignal,
        ready: impl Future<Output = Result<(), Stop>>,
    ) -> Result<PairResult, PairError> {
        let next = |offset| {
            self.first_sequence
                .get()
                .checked_add(offset)
                .and_then(Id::new)
        };
        let grant_sequence = next(1).ok_or(PairError::Sequence)?;
        let received_sequence = next(2).ok_or(PairError::Sequence)?;
        let retire_sequence = next(3).ok_or(PairError::Sequence)?;
        let (outgoing, expected) = match self.side {
            PairSide::Android => (CHALLENGE, REPLY),
            PairSide::Windows => (REPLY, CHALLENGE),
        };
        let mut receiver = ChannelReceiver::open(
            client,
            session,
            self.consent,
            self.revision,
            self.first_sequence,
            self.deadline,
            cancel,
        )
        .map_err(PairError::Receiver)?;
        // Keep the receiver's cancellation signal alive through both legs.
        // The sender watches SDK revocation before it queries the grant.
        let sender = while_current(
            &receiver,
            false,
            ChannelSender::open(
                client,
                session,
                self.consent,
                self.revision,
                receiver.roster_sequence,
                self.deadline,
                Arc::clone(&receiver.scope.cancel),
            ),
        )
        .await?
        .map_err(|stop| match stop {
            Stop::Permission => PairError::Permission,
            other => PairError::Sender(other),
        })?;
        let route = current_route(&receiver, false).map_err(PairError::Grant)?;
        publish_channel_membership(
            session,
            route,
            grant_sequence,
            receiver.local,
            receiver.peer,
            Capability::Available(Evidence::ServerPermissions),
        )
        .map_err(PairError::Grant)?;
        let retire = RetireGrant {
            session,
            scope: route.scope(),
            sequence: retire_sequence,
        };
        while_current(&receiver, true, ready)
            .await
            .map_err(PairError::Barrier)?
            .map_err(PairError::Barrier)?;
        let (payload, grant) = outbox
            .enqueue_native(
                session,
                route.scope(),
                grant_sequence,
                self.request,
                self.deadline,
                outgoing,
            )
            .map_err(PairError::Enqueue)?;
        sender
            .send_once(payload, grant, || {
                current_route(&receiver, true).is_ok().then_some(grant)
            })
            .await
            .map_err(PairError::Send)?;

        let peer = receiver.peer;
        if !receiver
            .receive_if(received_sequence, |text| text == expected)
            .await?
        {
            return Err(PairError::UnexpectedMessage);
        }
        current_route(&receiver, true)?;
        let view = session
            .chat_view(session.snapshot().cursor())
            .map_err(|_| Stop::Projection)?;
        let context = self.consent.context;
        let channel = self.consent.channel;
        let event = view.messages.last().ok_or(PairError::UnexpectedMessage)?;
        if view.scope != route.scope()
            || !matches_peer_event(event, context, channel, peer, received_sequence, expected)
        {
            return Err(PairError::UnexpectedMessage);
        }
        let result = PairResult {
            received_text: event.text.clone(),
            peer,
            channel,
            received_sequence,
            sdk_handoff: ReceiptId {
                context,
                request: self.request,
            },
        };
        // The SDK callback holds a weak reference to the receiver's signal.
        // Retire the grant before the final cancellation and deadline check.
        drop(retire);
        receiver.scope.check_session()?;
        Ok(result)
    }
}

fn current_route(
    receiver: &ChannelReceiver<'_, impl Transport, impl AudioSource, impl Clock>,
    require_grant: bool,
) -> Result<ChannelRoute, Stop> {
    receiver.scope.check_session()?;
    receiver.scope.check_members()?;
    receiver.check_roster()?;
    let route = receiver
        .session
        .channel_text_route()
        .ok_or(Stop::Projection)?;
    if route.scope() != receiver.projection
        || route.context() != receiver.scope.consent.context
        || route.channel() != receiver.scope.consent.channel
        || (require_grant && !route.can_send())
    {
        return Err(Stop::Projection);
    }
    receiver.scope.check_session()?;
    Ok(route)
}

async fn while_current<T>(
    receiver: &ChannelReceiver<'_, impl Transport, impl AudioSource, impl Clock>,
    require_grant: bool,
    operation: impl Future<Output = T>,
) -> Result<T, Stop> {
    tokio::pin!(operation);
    let result = receiver
        .scope
        .within(poll_fn(|cx| {
            current_route(receiver, require_grant)?;
            operation.as_mut().poll(cx).map(Ok::<_, Stop>)
        }))
        .await??;
    current_route(receiver, require_grant)?;
    Ok(result)
}

fn matches_peer_event(
    event: &Message,
    context: Context,
    channel: ChannelId,
    peer: MemberId,
    sequence: Id,
    expected: &str,
) -> bool {
    event.context == context
        && event.sequence == sequence
        && event.sender == peer.0
        && event.conversation == Target::Channel(channel)
        && event.echo.is_none()
        && event.text == expected
}

struct RetireGrant<'a, T: Transport, A: AudioSource, C: Clock> {
    session: &'a Session<T, A, C>,
    scope: chat::Scope,
    sequence: Id,
}

impl<T: Transport, A: AudioSource, C: Clock> Drop for RetireGrant<'_, T, A, C> {
    fn drop(&mut self) {
        // A changed placement already invalidated this grant.
        let _ = self
            .session
            .invalidate_chat_membership(self.scope, self.sequence);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_current_peer_history_proves_the_inbound_leg() {
        let id = |n| Id::new(n).unwrap();
        let context = Context::new(id(1), id(2), id(3));
        let (channel, peer, sequence) = (id(4), MemberId(id(5)), id(6));
        let mut event = Message {
            context,
            sequence,
            sender: peer.0,
            conversation: Target::Channel(channel),
            echo: None,
            text: REPLY.to_owned(),
        };
        let matches =
            |event: &Message| matches_peer_event(event, context, channel, peer, sequence, REPLY);
        assert!(matches(&event));
        event.sequence = id(5);
        assert!(!matches(&event));
        event.sequence = sequence;
        event.echo = Some(ReceiptId {
            context,
            request: id(1),
        });
        assert!(!matches(&event));
        event.echo = None;
        event.sender = id(7);
        assert!(!matches(&event));
    }
}
