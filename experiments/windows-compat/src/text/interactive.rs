//! Repeatable channel chat on the existing local muted owner.

use super::{
    InteractiveChannelGrant, InteractiveChannelSender, Mode, Outbox, PermissionWatch,
    RetainedChannelReceiver, RoomConsent, Scope, SendError, Stop, check_room_roster, matches_room,
    publish_channel_membership,
};
use crate::{lab_policy::Placement, projection::Active};
use std::{num::NonZeroU64 as Id, sync::Arc};
use tokio::time::Instant;
use ts6_bindings::{ReceiptId, Session};
use ts6_session::{
    chat::wire::ChannelRoute,
    control::{Capability, Context, Evidence, Outcome},
    ports::{AudioSource, Clock, Transport},
    roster::MemberId,
};
use tsclient_rs::AbortSignal;
use zeroize::Zeroizing;

const SEND_CHANNEL: Capability = Capability::Available(Evidence::ServerPermissions);

pub struct InteractiveChannelPlan<'a> {
    pub consent: RoomConsent<'a>,
    pub roster_sequence: Id,
    /// The owner's next Chat feed position, reserved through retirement.
    pub first_chat_sequence: Id,
    pub deadline: Instant,
}

/// Serialize calls on the existing current-thread owner and reserve the Chat
/// feed through retirement.
pub struct InteractiveChannel<'a, T: Transport, A: AudioSource, C: Clock> {
    live: Option<LiveChannel<'a, T, A, C>>,
}

struct LiveChannel<'a, T: Transport, A: AudioSource, C: Clock> {
    feed: ChatFeed<'a, T, A, C>,
    receiver: RetainedChannelReceiver<'a, T, A, C>,
    sender: InteractiveChannelSender<'a, T, A, C>,
    placement: &'a Placement<'a>,
    scope: Scope<'a>,
    peer: MemberId,
    roster_sequence: Id,
    membership_sequence: Id,
    last_ack: Option<Id>,
}

impl<'a, T: Transport, A: AudioSource, C: Clock> InteractiveChannel<'a, T, A, C> {
    /// Use the original admission, a Chat-enabled Session and the Outbox
    /// already bound to its transport. The owner supplies independent consent
    /// for the pair and shares its cancellation signal with this path.
    pub async fn open(
        placement: &'a Placement<'a>,
        active: &'a Active<'a>,
        session: &'a Session<T, A, C>,
        outbox: &'a Outbox,
        plan: InteractiveChannelPlan<'a>,
        cancel: Arc<AbortSignal>,
    ) -> Result<Self, Stop> {
        let consent = plan.consent;
        let context = consent.context;
        if !std::ptr::eq(placement.client(), active.client)
            || Context::new(context.server, context.identity, context.epoch) != active.scope
            || consent.sdk_session != active.scope.epoch.get()
            || consent.local.slot != active.own
            || consent.channel != active.room
        {
            return Err(Stop::RoomChanged);
        }
        let scope = Scope {
            client: active.client,
            consent,
            mode: Mode::Channel,
            revision: active.revision,
            deadline: plan.deadline,
            cancel: PermissionWatch::from(Arc::clone(&cancel)),
        };
        check_muted(placement, &scope, session)?;
        let (local, peer) = consent.member_ids()?;
        let route = session.channel_text_route().ok_or(Stop::Projection)?;
        if route.context() != context || route.channel() != consent.channel || route.can_send() {
            return Err(Stop::Projection);
        }
        let roster = session
            .roster_snapshot(session.snapshot().cursor())
            .map_err(|_| Stop::RoomChanged)?;
        check_room_roster(roster, &consent, plan.roster_sequence, local, peer)?;

        // Reserve setup, at least one receive, and retirement.
        if plan.first_chat_sequence.get() > u64::MAX - 3 {
            return Err(Stop::Projection);
        }
        let mut feed = ChatFeed {
            session,
            route,
            next: plan.first_chat_sequence,
            cancel,
        };
        feed.publish(local, peer, Capability::Unknown)?;
        let receiver = RetainedChannelReceiver::open(
            placement,
            active,
            session,
            context,
            consent.identities,
            plan.roster_sequence,
            scope.cancel.clone(),
        )?;
        let sender = InteractiveChannelSender::open(
            placement,
            session,
            outbox,
            consent,
            (active.revision, plan.roster_sequence),
            plan.deadline,
            &receiver,
        )
        .await?;
        check_muted(placement, &scope, session)?;
        let membership_sequence = feed.publish(local, peer, SEND_CHANNEL)?;
        scope.check_session()?;
        Ok(Self {
            live: Some(LiveChannel {
                feed,
                receiver,
                sender,
                placement,
                scope,
                peer,
                roster_sequence: plan.roster_sequence,
                membership_sequence,
                last_ack: None,
            }),
        })
    }

    /// Supply one explicit request and the owner's next Control ack sequence.
    /// Approval is rechecked through the final SDK poll. An unconfirmed
    /// send retires this path without a retry.
    pub async fn send(
        &mut self,
        request: Id,
        ack_sequence: Id,
        text: &str,
        still_approved: impl Fn() -> bool,
    ) -> Result<(ReceiptId, Outcome), SendError> {
        // A dropped send future must also retire any in-flight grant.
        let mut live = self
            .live
            .take()
            .ok_or(SendError::Stopped(Stop::ReceiveClosed))?;
        if Some(ack_sequence) <= live.last_ack {
            return Err(SendError::Stopped(Stop::Projection));
        }
        live.last_ack = Some(ack_sequence);
        let approval = InteractiveChannelGrant {
            scope: live.feed.route.scope(),
            roster_sequence: live.roster_sequence,
            sdk_revision: live.scope.revision,
            membership_sequence: live.membership_sequence,
            capability: SEND_CHANNEL,
            request,
            expires_at: live.scope.deadline,
        };
        let active_grant = || still_approved().then_some(approval);
        let receipt = live
            .sender
            .send(approval, text, ack_sequence, active_grant)
            .await?;
        let receipt = checked_receipt(receipt, still_approved, || {
            live.check()?;
            live.sender.check_inbox()
        })?;
        self.live = Some(live);
        Ok(receipt)
    }

    /// Nonblocking. Take only one projected message from the original peer.
    pub fn take(&mut self) -> Result<Option<Zeroizing<String>>, Stop> {
        let mut live = self.live.take().ok_or(Stop::ReceiveClosed)?;
        live.check()?;
        let text = live
            .feed
            .receive(|sequence| live.receiver.try_receive_verified(live.peer, sequence))?;
        live.check()?;
        self.live = Some(live);
        Ok(text)
    }

    /// Poll alongside the owner's request wait so idle cancellation or expiry
    /// retires membership on this same owner.
    pub async fn wait_for_stop(&mut self) -> Stop {
        let Some(live) = &self.live else {
            return Stop::ReceiveClosed;
        };
        let idle = std::future::pending::<()>();
        let stop = live.scope.within(idle).await.unwrap_err();
        self.live = None;
        stop
    }
}

// Session settlement can race withdrawal after the last SDK poll. Never
// expose that receipt to a retired caller or offer the message for retry.
fn checked_receipt(
    receipt: (ReceiptId, Outcome),
    still_approved: impl FnOnce() -> bool,
    check_scope: impl FnOnce() -> Result<(), Stop>,
) -> Result<(ReceiptId, Outcome), SendError> {
    if !still_approved() || check_scope().is_err() {
        return Err(SendError::Unconfirmed);
    }
    Ok(receipt)
}

impl<T: Transport, A: AudioSource, C: Clock> LiveChannel<'_, T, A, C> {
    fn check(&self) -> Result<(), Stop> {
        check_muted(self.placement, &self.scope, self.feed.session)?;
        self.feed.check_membership(self.membership_sequence)
    }
}

fn check_muted(
    placement: &Placement<'_>,
    scope: &Scope<'_>,
    session: &Session<impl Transport, impl AudioSource, impl Clock>,
) -> Result<(), Stop> {
    scope.check_session()?;
    let room = scope.consent;
    let members = scope.client.clients_in(room.channel.get());
    if !placement.current_muted_loopback()
        || session.snapshot().view.microphone_open
        || !matches_room(&members, room.channel.get(), &room.local, &room.peer)
        || members
            .iter()
            .any(|member| member.input_muted != Some(true))
    {
        return Err(Stop::RoomChanged);
    }
    scope.check_session()
}

struct ChatFeed<'a, T: Transport, A: AudioSource, C: Clock> {
    session: &'a Session<T, A, C>,
    route: ChannelRoute,
    next: Id,
    cancel: Arc<AbortSignal>,
}

impl<T: Transport, A: AudioSource, C: Clock> ChatFeed<'_, T, A, C> {
    fn check_membership(&self, expected: Id) -> Result<(), Stop> {
        let route = self.session.channel_text_route().ok_or(Stop::Projection)?;
        (route.scope() == self.route.scope()
            && route.can_send()
            && route.membership_sequence() == Some(expected))
        .then_some(())
        .ok_or(Stop::Projection)
    }

    fn advance(&mut self) -> Result<Id, Stop> {
        let sequence = self.next;
        self.next = sequence
            .get()
            .checked_add(1)
            .and_then(Id::new)
            .ok_or(Stop::Projection)?;
        Ok(sequence)
    }

    fn publish(
        &mut self,
        local: MemberId,
        peer: MemberId,
        capability: Capability,
    ) -> Result<Id, Stop> {
        let sequence = self.advance()?;
        publish_channel_membership(self.session, self.route, sequence, local, peer, capability)?;
        Ok(sequence)
    }

    fn receive(
        &mut self,
        poll: impl FnOnce(Id) -> Result<Option<Zeroizing<String>>, Stop>,
    ) -> Result<Option<Zeroizing<String>>, Stop> {
        let sequence = self.advance()?;
        let text = poll(sequence)?;
        if text.is_none() {
            self.next = sequence;
        }
        Ok(text)
    }
}

impl<T: Transport, A: AudioSource, C: Clock> Drop for ChatFeed<'_, T, A, C> {
    fn drop(&mut self) {
        self.cancel.abort();
        let _ = self
            .session
            .invalidate_chat_membership(self.route.scope(), self.next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        future::{Future, pending},
        task::{Context as TaskContext, Poll, Waker},
    };
    use ts6_session::{
        chat::{Incoming, Payloads},
        control::{Control, Target},
        ports::mock::{FakeClock, MockAudio, MockKey, MockTransport},
    };

    type Fixture = Session<MockTransport, MockAudio, FakeClock>;
    const LOCAL: MemberId = MemberId(Id::MIN);
    const PEER: MemberId = MemberId(Id::MIN.saturating_add(1));

    fn fixture() -> Fixture {
        let keys = MockKey {
            server: Id::MIN,
            identity: Id::MIN,
            locked: false,
        };
        let session = Session::open(
            Control::ready(
                Context::new(keys.server, keys.identity, Id::MIN),
                Id::MIN,
                &keys,
                MockTransport::default(),
                MockAudio::default(),
                FakeClock::default(),
            )
            .unwrap(),
        );
        session.enable_chat(Payloads::default()).unwrap();
        session
    }

    fn feed(session: &Fixture) -> ChatFeed<'_, MockTransport, MockAudio, FakeClock> {
        ChatFeed {
            session,
            route: session.channel_text_route().unwrap(),
            next: Id::MIN,
            cancel: Arc::new(AbortSignal::new()),
        }
    }

    #[test]
    fn settlement_does_not_authorize_a_revoked_handoff() {
        let session = fixture();
        let mut feed = feed(&session);
        let membership = feed.publish(LOCAL, PEER, SEND_CHANNEL).unwrap();
        let id = ReceiptId {
            context: session.snapshot().context,
            request: Id::MIN,
        };
        let authorized = || feed.check_membership(membership);
        for outcome in [Outcome::Accepted, Outcome::Denied] {
            let receipt = (id, outcome);
            assert_eq!(checked_receipt(receipt, || true, authorized), Ok(receipt));
            assert_eq!(
                checked_receipt(receipt, || false, authorized),
                Err(SendError::Unconfirmed)
            );
        }
        // Even a new publication granting the same permission cannot
        // authorize the previous request's handoff.
        let receipt = (id, Outcome::Accepted);
        feed.publish(LOCAL, PEER, SEND_CHANNEL).unwrap();
        assert!(session.channel_text_route().unwrap().can_send());
        assert_eq!(
            checked_receipt(receipt, || true, || feed.check_membership(membership)),
            Err(SendError::Unconfirmed)
        );
    }

    #[test]
    fn empty_read_keeps_sequence_and_projection_failure_leaves_room_to_retire() {
        let session = fixture();
        let mut feed = feed(&session);
        feed.publish(LOCAL, PEER, Capability::Unknown).unwrap();
        feed.publish(LOCAL, PEER, SEND_CHANNEL).unwrap();
        assert!(feed.receive(|_| Ok(None)).unwrap().is_none());

        let route = feed.route;
        let mut receive = |sender: MemberId| {
            feed.receive(|sequence| {
                let incoming = Incoming {
                    sender: sender.0,
                    recipient: Target::Channel(route.channel()),
                    text: "synthetic",
                    echo: None,
                };
                session
                    .receive_chat(route.scope(), sequence, incoming)
                    .map_err(|_| Stop::Projection)?;
                Ok(Some(Zeroizing::new("synthetic".into())))
            })
        };
        assert!(receive(PEER).unwrap().is_some());
        assert!(receive(PEER).unwrap().is_some());
        assert!(matches!(
            receive(MemberId(PEER.0.saturating_add(1))),
            Err(Stop::Projection)
        ));
        drop(feed);
        assert!(!session.channel_text_route().unwrap().can_send());
    }

    #[test]
    fn dropping_pending_setup_retires_the_receive_only_publication() {
        let session = fixture();
        let mut feed = feed(&session);
        let cancel = Arc::clone(&feed.cancel);
        let route = feed.route;
        let mut setup = Box::pin(async move {
            feed.publish(LOCAL, PEER, Capability::Unknown).unwrap();
            assert!(!feed.session.channel_text_route().unwrap().can_send());
            pending::<()>().await;
            drop(feed);
        });
        let mut cx = TaskContext::from_waker(Waker::noop());
        assert_eq!(setup.as_mut().poll(&mut cx), Poll::Pending);
        assert!(!cancel.is_aborted());
        drop(setup);
        assert!(cancel.is_aborted());
        let grant = publish_channel_membership(&session, route, PEER.0, LOCAL, PEER, SEND_CHANNEL);
        assert!(grant.is_err());
    }
}
