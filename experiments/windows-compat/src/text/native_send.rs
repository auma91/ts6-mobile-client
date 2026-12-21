use super::receipt::{Receipt, ReceiptTransport};
use super::retained::InboxWatch;
use super::{
    Mode, Outbox, PermissionWatch, RoomConsent, Scope, SendError, Stop, check_room_roster,
    matches_room, pending_message, text_command,
};
use crate::lab_policy::Placement;
use std::cell::Cell;
use std::future::{Future, poll_fn};
use std::num::NonZeroU64;
use std::sync::Arc;
use tokio::time::Instant;
use ts6_bindings::{ReceiptId, Session};
use ts6_session::chat::{self, Payload};
use ts6_session::control::{
    Capability, Command, Evidence, Intent, Outcome, SCHEMA, Target, Update,
};
use ts6_session::ports::{AudioSource, Clock, Transport};
use tsclient_rs::Client;
use zeroize::Zeroizing;

const CHANNEL_PERMISSION: &str = "b_client_channel_textmessage_send";
type PermissionListener = Arc<dyn Fn(tsclient_rs::Event) + Send + Sync>;

// A permission notification need not advance the SDK view revision. Start
// watching before the first poll of the permission query and keep watching
// on the same cancellation signal through the handoff.
async fn watch_permission(
    cancel: &PermissionWatch,
    subscribe: impl FnOnce(PermissionListener),
    query: impl Future<Output = bool>,
) -> Result<(), Stop> {
    subscribe(cancel.listener());
    cancel.check()?;
    let allowed = query.await;
    cancel.check()?;
    allowed.then_some(()).ok_or(Stop::Permission)
}

/// The owner's existing permission grant as bound at outbox enqueue. Allocate
/// a fresh generation on replacement and retire it on any loss of authority.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ChannelGrantSnapshot {
    pub generation: NonZeroU64,
    pub scope: chat::Scope,
    pub command: Command,
    pub expires_at: Instant,
}

/// Outbound opt-in for a dedicated test channel with two consenting clients.
/// The owner verifies isolation and serializes SDK and Session updates with
/// this handoff. Ordinary admission and receive-only setup grant no send access.
pub struct ChannelSender<'a, T: Transport, A: AudioSource, C: Clock> {
    channel: ChannelHandoff<'a, T, A, C>,
}

struct ChannelHandoff<'a, T: Transport, A: AudioSource, C: Clock> {
    session: &'a Session<T, A, C>,
    scope: Scope<'a>,
    projection: chat::Scope,
    roster_sequence: NonZeroU64,
}

impl<'a, T: Transport, A: AudioSource, C: Clock> ChannelSender<'a, T, A, C> {
    /// Use the admitted SDK client, original view revision and roster sequence,
    /// and the UID map from that admission. Start with receive-only membership.
    /// Publish the verified permission only after this succeeds. Share the
    /// receiver's cancellation signal until the owner retires the grant.
    pub async fn open(
        client: &'a Client,
        session: &'a Session<T, A, C>,
        consent: RoomConsent<'a>,
        revision: u64,
        roster_sequence: NonZeroU64,
        deadline: Instant,
        cancel: impl Into<PermissionWatch>,
    ) -> Result<Self, Stop> {
        let channel = ChannelHandoff::bind(
            client,
            session,
            consent,
            revision,
            roster_sequence,
            deadline,
            cancel.into(),
        )?;
        channel
            .verify_permission(|| {
                channel.check_room(false)?;
                channel.check_route(false)
            })
            .await?;
        Ok(Self { channel })
    }

    /// Consume the exact payload and grant snapshot from synchronous enqueue.
    /// `active_grant` reads current owner state on every poll. Return `None` on
    /// revocation, cancellation or loss of eligibility and never revive a retired
    /// generation. Call outside Session and transport callbacks.
    /// Success reports SDK handoff only. A failure after polling is uncertain.
    pub async fn send_once(
        mut self,
        payload: Payload,
        grant: ChannelGrantSnapshot,
        active_grant: impl Fn() -> Option<ChannelGrantSnapshot>,
    ) -> Result<(), SendError> {
        let channel = &mut self.channel;
        let command = payload.command();
        if command != grant.command
            || grant.scope != channel.projection
            || command.schema != SCHEMA
            || command.context != channel.scope.consent.context
            || !matches!(command.intent, Intent::Send { target: Target::Channel(room), .. }
                if room == channel.scope.consent.channel)
        {
            return Err(SendError::InvalidPayload);
        }

        channel.scope.deadline = channel.scope.deadline.min(grant.expires_at);
        let check = || {
            channel.session.tick().map_err(|_| Stop::Projection)?;
            channel.check_room(false)?;
            channel.check_route(true)?;
            channel.check_pending(command)?;
            let active = active_grant();
            check_grant(grant, active, &channel.scope.cancel, Instant::now())?;
            channel.scope.check_session()
        };
        check().map_err(SendError::Stopped)?;
        let line = text_command(
            Mode::Channel,
            channel.scope.consent.peer.slot,
            payload.text(),
        )?;
        drop(payload);

        let send = async {
            channel
                .scope
                .client
                .send_command_no_wait(line.as_str())
                .await
        };
        match channel.scope.within(checked_send(check, send)).await {
            Ok(Ok(result)) => result.map_err(|_| SendError::Unconfirmed),
            _ => Err(SendError::Unconfirmed),
        }
    }
}

impl<'a, T: Transport, A: AudioSource, C: Clock> ChannelHandoff<'a, T, A, C> {
    fn bind(
        client: &'a Client,
        session: &'a Session<T, A, C>,
        consent: RoomConsent<'a>,
        revision: u64,
        roster_sequence: NonZeroU64,
        deadline: Instant,
        cancel: PermissionWatch,
    ) -> Result<Self, Stop> {
        let route = session.channel_text_route().ok_or(Stop::Projection)?;
        Ok(Self {
            session,
            scope: Scope {
                client,
                consent,
                mode: Mode::Channel,
                revision,
                deadline,
                cancel,
            },
            projection: route.scope(),
            roster_sequence,
        })
    }

    async fn verify_permission(&self, check: impl Fn() -> Result<(), Stop>) -> Result<(), Stop> {
        check()?;
        let client = self.scope.client;
        self.scope
            .within(watch_permission(
                &self.scope.cancel,
                |listener| {
                    client.on_own_permissions_changed(listener);
                },
                async {
                    client
                        .get_own_permission(CHANNEL_PERMISSION)
                        .await
                        .is_ok_and(|permission| {
                            permission.name == CHANNEL_PERMISSION && permission.value == 1
                        })
                },
            ))
            .await??;
        check()
    }

    fn check_room(&self, require_muted: bool) -> Result<(), Stop> {
        self.scope.check_session()?;
        let consent = &self.scope.consent;
        if Zeroizing::new(self.scope.client.uid()).as_str() != consent.local.uid {
            return Err(Stop::RoomChanged);
        }
        let members = self.scope.client.clients_in(consent.channel.get());
        if !matches_room(
            &members,
            consent.channel.get(),
            &consent.local,
            &consent.peer,
        ) || (require_muted
            && members
                .iter()
                .any(|member| member.input_muted != Some(true)))
        {
            return Err(Stop::RoomChanged);
        }
        let (local, peer) = consent.member_ids()?;
        // Enqueue changes the Control cursor. The roster observation must
        // still have the original sequence and placement.
        let roster = self
            .session
            .roster_snapshot(self.session.snapshot().cursor())
            .map_err(|_| Stop::RoomChanged)?;
        check_room_roster(roster, consent, self.roster_sequence, local, peer)?;
        self.scope.check_session()
    }

    fn check_route(&self, published: bool) -> Result<(), Stop> {
        let route = self.session.channel_text_route().ok_or(Stop::Projection)?;
        if route.context() != self.scope.consent.context
            || route.channel() != self.scope.consent.channel
            || route.scope() != self.projection
        {
            return Err(Stop::RoomChanged);
        }
        (route.can_send() == published)
            .then_some(())
            .ok_or(Stop::Projection)
    }

    fn check_pending(&self, command: Command) -> Result<(), Stop> {
        pending_message(self.session.snapshot(), command)
            .then_some(())
            .ok_or(Stop::Projection)
    }
}

/// The owner's approval for one explicit send under its current Chat membership.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct InteractiveChannelGrant {
    pub scope: chat::Scope,
    pub roster_sequence: NonZeroU64,
    pub sdk_revision: u64,
    pub membership_sequence: NonZeroU64,
    pub capability: Capability,
    pub request: NonZeroU64,
    pub expires_at: Instant,
}

/// Serial channel sends on one admitted muted placement. The owner retains
/// the original Session, Outbox and Chat feed, and retires grants on scope loss.
pub struct InteractiveChannelSender<'a, T: Transport, A: AudioSource, C: Clock> {
    receipts: ReceiptTransport<'a>,
    channel: ChannelHandoff<'a, T, A, C>,
    inbox: InboxWatch,
    placement: &'a Placement<'a>,
    outbox: &'a Outbox,
    last_request: Option<NonZeroU64>,
}

impl<'a, T: Transport, A: AudioSource, C: Clock> InteractiveChannelSender<'a, T, A, C> {
    /// Open once for this admitted placement from receive-only Chat. Pass the
    /// exact Session context in `consent` and the original `(SDK revision,
    /// roster sequence)` from admission. Publish verified send membership only
    /// after this returns. Require the installed inbox and its dispatch watch.
    pub async fn open(
        placement: &'a Placement<'a>,
        session: &'a Session<T, A, C>,
        outbox: &'a Outbox,
        consent: RoomConsent<'a>,
        (revision, roster_sequence): (u64, NonZeroU64),
        deadline: Instant,
        inbox: &super::RetainedChannelReceiver<'a, T, A, C>,
    ) -> Result<Self, Stop> {
        let (cancel, inbox) = inbox.sender_watch(placement.client(), session)?;
        if !placement.current_muted_loopback() || !placement.claim_sender() {
            return Err(Stop::RoomChanged);
        }
        let sender = Self {
            receipts: ReceiptTransport::install(placement.client()),
            channel: ChannelHandoff::bind(
                placement.client(),
                session,
                consent,
                revision,
                roster_sequence,
                deadline,
                cancel,
            )?,
            inbox,
            placement,
            outbox,
            last_request: None,
        };
        sender
            .channel
            .verify_permission(|| {
                check_muted_channel(&sender.channel, placement, false)?;
                sender.check_inbox()
            })
            .await?;
        Ok(sender)
    }

    pub(super) fn check_inbox(&self) -> Result<(), Stop> {
        self.inbox.check()
    }

    /// Submit one fresh, increasing request ID. `active_grant` reads the
    /// owner's current per-request approval, including the sequence of the
    /// current verified membership publication. Clear approval on revocation,
    /// replacement, cancellation or loss of consent. Serialize these changes
    /// with dispatch and call outside Session and transport callbacks.
    /// Reserve the next Control update sequence for this serialized command.
    /// Only a correlated server response settles a receipt. Never resubmit
    /// uncertain sends. Server acceptance does not establish peer delivery.
    pub async fn send(
        &mut self,
        approval: InteractiveChannelGrant,
        text: &str,
        update_sequence: NonZeroU64,
        active_grant: impl Fn() -> Option<InteractiveChannelGrant>,
    ) -> Result<(ReceiptId, Outcome), SendError> {
        let channel = &self.channel;
        let scope = Scope {
            deadline: channel.scope.deadline.min(approval.expires_at),
            cancel: channel.scope.cancel.clone(),
            ..channel.scope
        };
        if approval.scope != channel.projection
            || approval.roster_sequence != channel.roster_sequence
            || approval.sdk_revision != scope.revision
        {
            return Err(SendError::Stopped(Stop::Projection));
        }
        let current_grant = || {
            check_interactive_grant(channel.session, approval, active_grant(), &scope.cancel)?;
            scope.check_session()
        };
        check_muted_channel(channel, self.placement, true).map_err(SendError::Stopped)?;
        current_grant().map_err(SendError::Stopped)?;
        self.check_inbox().map_err(SendError::Stopped)?;
        let (line, grant) = enqueue_interactive(
            self.outbox,
            channel.session,
            &mut self.last_request,
            approval,
            text,
        )?;
        let check = || {
            channel.session.tick().map_err(|_| Stop::Projection)?;
            check_muted_channel(channel, self.placement, true)?;
            channel.check_pending(grant.command)?;
            current_grant()
        };
        let polled = Cell::new(false);
        let send = async {
            polled.set(true);
            self.receipts.send(line).await
        };
        match scope
            .within(checked_inbox_send(&self.inbox, check, send))
            .await
        {
            Ok(Ok(result)) => settle(channel.session, grant.command, update_sequence, result),
            Ok(Err(stop)) | Err(stop) if !polled.get() => Err(SendError::Stopped(stop)),
            _ => Err(SendError::Unconfirmed),
        }
    }
}

fn settle(
    session: &Session<impl Transport, impl AudioSource, impl Clock>,
    command: Command,
    sequence: NonZeroU64,
    receipt: Receipt,
) -> Result<(ReceiptId, Outcome), SendError> {
    let accepted = match receipt {
        Receipt::Accepted => true,
        Receipt::Refused { .. } => false,
        Receipt::Unknown => return Err(SendError::Unconfirmed),
    };
    if !pending_message(session.snapshot(), command) {
        return Err(SendError::Unconfirmed);
    }
    session
        .update(
            command.context,
            sequence.get(),
            Update::Ack(command.id, accepted),
        )
        .map_err(|_| SendError::Unconfirmed)?;
    session
        .recover()
        .terminal_receipts
        .iter()
        .find(|r| r.command == command && matches!(r.outcome, Outcome::Accepted | Outcome::Denied))
        .map(|r| (r.identity(), r.outcome))
        .ok_or(SendError::Unconfirmed)
}

fn check_muted_channel(
    channel: &ChannelHandoff<'_, impl Transport, impl AudioSource, impl Clock>,
    placement: &Placement<'_>,
    published: bool,
) -> Result<(), Stop> {
    channel.scope.check_session()?;
    if !placement.current_muted_loopback() || channel.session.snapshot().view.microphone_open {
        return Err(Stop::RoomChanged);
    }
    channel.check_room(true)?;
    channel.check_route(published)
}

fn enqueue_interactive(
    outbox: &Outbox,
    session: &Session<impl Transport, impl AudioSource, impl Clock>,
    last_request: &mut Option<NonZeroU64>,
    approval: InteractiveChannelGrant,
    text: &str,
) -> Result<(Zeroizing<String>, ChannelGrantSnapshot), SendError> {
    if Some(approval.request) <= *last_request {
        return Err(SendError::SendUsed);
    }
    *last_request = Some(approval.request);
    let line = text_command(Mode::Channel, 0, text)?;
    let (payload, grant) = outbox
        .enqueue_native(
            session,
            approval.scope,
            approval.membership_sequence,
            approval.request,
            approval.expires_at,
            text,
        )
        .map_err(SendError::Stopped)?;
    // Outbox matches the staged payload to this text and admitted command.
    drop(payload);
    Ok((line, grant))
}

fn check_interactive_grant(
    session: &Session<impl Transport, impl AudioSource, impl Clock>,
    expected: InteractiveChannelGrant,
    active: Option<InteractiveChannelGrant>,
    cancel: &PermissionWatch,
) -> Result<(), Stop> {
    cancel.check()?;
    if Instant::now() >= expected.expires_at {
        return Err(Stop::Deadline);
    }
    if expected.capability != Capability::Available(Evidence::ServerPermissions) {
        return Err(Stop::Permission);
    }
    let route = session.channel_text_route().ok_or(Stop::Projection)?;
    (active == Some(expected)
        && route.scope() == expected.scope
        && route.can_send()
        && route.membership_sequence() == Some(expected.membership_sequence))
    .then_some(())
    .ok_or(Stop::Projection)
}

fn check_grant(
    expected: ChannelGrantSnapshot,
    active: Option<ChannelGrantSnapshot>,
    cancel: &PermissionWatch,
    now: Instant,
) -> Result<(), Stop> {
    cancel.check()?;
    if now >= expected.expires_at {
        return Err(Stop::Deadline);
    }
    (active == Some(expected))
        .then_some(())
        .ok_or(Stop::Projection)
}

pub(super) async fn checked_inbox_send<T>(
    inbox: &InboxWatch,
    check: impl Fn() -> Result<(), Stop>,
    send: impl Future<Output = T>,
) -> Result<T, Stop> {
    checked_send(
        || {
            check()?;
            inbox.check()
        },
        send,
    )
    .await
}

async fn checked_send<T>(
    check: impl Fn() -> Result<(), Stop>,
    send: impl Future<Output = T>,
) -> Result<T, Stop> {
    tokio::pin!(send);
    poll_fn(|cx| {
        check()?;
        let result = send.as_mut().poll(cx);
        if result.is_ready() {
            check()?;
        }
        result.map(Ok)
    })
    .await
}

#[cfg(test)]
mod interactive_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::pin::pin;
    use std::task::{Context as TaskContext, Poll, Waker};
    use std::time::Duration;
    use ts6_session::chat::Payloads;
    use ts6_session::control::{Context, Control};
    use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey, MockTransport};
    use tsclient_rs::AbortSignal;

    #[test]
    fn permission_change_during_lookup_invalidates_even_a_positive_reply() {
        let stop = Arc::new(AbortSignal::new());
        let cancel = PermissionWatch::from(stop.clone());
        let receiver = cancel.clone();
        let listener = std::cell::OnceCell::new();
        let mut pending = true;
        let query = poll_fn(|_| {
            assert!(listener.get().is_some());
            if std::mem::take(&mut pending) {
                Poll::Pending
            } else {
                Poll::Ready(true)
            }
        });
        let mut request = pin!(watch_permission(
            &cancel,
            |handler| assert!(listener.set(handler).is_ok()),
            query,
        ));
        let mut cx = TaskContext::from_waker(Waker::noop());
        assert_eq!(request.as_mut().poll(&mut cx), Poll::Pending);
        listener.get().unwrap()(tsclient_rs::Event::OwnPermissionsChanged);
        assert!(stop.is_aborted());
        stop.abort();
        assert_eq!(receiver.check(), Err(Stop::Permission));
        assert_eq!(
            request.as_mut().poll(&mut cx),
            Poll::Ready(Err(Stop::Permission))
        );
    }

    #[test]
    fn suspended_sdk_send_cannot_resume_with_a_stale_or_cancelled_grant() {
        let id = |n| NonZeroU64::new(n).unwrap();
        let room = id(30);
        let keys = MockKey {
            server: id(1),
            identity: id(2),
            locked: false,
        };
        let session = Session::open(
            Control::ready(
                Context::new(keys.server, keys.identity, id(1)),
                room,
                &keys,
                MockTransport::default(),
                MockAudio::default(),
                FakeClock::default(),
            )
            .unwrap(),
        );
        session.enable_chat(Payloads::default()).unwrap();
        let route = session.channel_text_route().unwrap();
        let start = Instant::now();
        let grant = ChannelGrantSnapshot {
            generation: id(1),
            scope: route.scope(),
            command: Command {
                schema: SCHEMA,
                context: route.context(),
                id: id(1),
                intent: Intent::Send {
                    target: Target::Channel(room),
                    draft: id(1),
                },
            },
            expires_at: start + Duration::from_secs(1),
        };
        let replacement = ChannelGrantSnapshot {
            generation: id(2),
            ..grant
        };
        for (current, aborted, at, expected) in [
            (None, false, start, Err(Stop::Projection)),
            (Some(replacement), false, start, Err(Stop::Projection)),
            (Some(grant), true, start, Err(Stop::Cancelled)),
            (Some(grant), false, grant.expires_at, Err(Stop::Deadline)),
            (Some(grant), false, start, Ok(())),
        ] {
            let active = Cell::new(Some(grant));
            let now = Cell::new(start);
            let cancel = PermissionWatch::from(Arc::new(AbortSignal::new()));
            let polls = Cell::new(0);
            let sdk = poll_fn(|_| {
                polls.set(polls.get() + 1);
                if polls.get() == 1 {
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            });
            let check = || check_grant(grant, active.get(), &cancel, now.get());
            let mut send = pin!(checked_send(check, sdk));
            let mut cx = TaskContext::from_waker(Waker::noop());
            assert_eq!(send.as_mut().poll(&mut cx), Poll::Pending);
            active.set(current);
            now.set(at);
            if aborted {
                cancel.signal.abort();
            }
            assert_eq!(send.as_mut().poll(&mut cx), Poll::Ready(expected));
            assert_eq!(polls.get(), if expected.is_ok() { 2 } else { 1 });
        }
    }
}
