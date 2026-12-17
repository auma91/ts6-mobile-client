use super::{
    Mode, PermissionWatch, RoomConsent, Scope, SendError, Stop, check_room_roster, pending_message,
    text_command,
};
use std::future::{Future, poll_fn};
use std::num::NonZeroU64;
use std::sync::Arc;
use tokio::time::Instant;
use ts6_bindings::Session;
use ts6_session::chat::{self, Payload, wire::ChannelRoute};
use ts6_session::control::{Command, Intent, SCHEMA, Target};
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
        let route = session.channel_text_route().ok_or(Stop::Projection)?;
        let sender = Self {
            session,
            scope: Scope {
                client,
                consent,
                mode: Mode::Channel,
                revision,
                deadline,
                cancel: cancel.into(),
            },
            projection: route.scope(),
            roster_sequence,
        };
        sender.check_room()?;
        sender.check_route(route, false)?;
        sender
            .scope
            .within(watch_permission(
                &sender.scope.cancel,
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
        sender.check_room()?;
        sender.check_route(session.channel_text_route().ok_or(Stop::Projection)?, false)?;
        Ok(sender)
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
        let command = payload.command();
        if command != grant.command
            || grant.scope != self.projection
            || command.schema != SCHEMA
            || command.context != self.scope.consent.context
            || !matches!(command.intent, Intent::Send { target: Target::Channel(channel), .. }
                if channel == self.scope.consent.channel)
        {
            return Err(SendError::InvalidPayload);
        }

        self.scope.deadline = self.scope.deadline.min(grant.expires_at);
        let check = || {
            self.session.tick().map_err(|_| Stop::Projection)?;
            self.check_room()?;
            self.check_route(
                self.session.channel_text_route().ok_or(Stop::Projection)?,
                true,
            )?;
            if !pending_message(self.session.snapshot(), command) {
                return Err(Stop::Projection);
            }
            let active = active_grant();
            check_grant(grant, active, &self.scope.cancel, Instant::now())?;
            self.scope.check_session()
        };
        check().map_err(SendError::Stopped)?;
        let line = text_command(Mode::Channel, self.scope.consent.peer.slot, payload.text())?;
        drop(payload);

        let send = async { self.scope.client.send_command_no_wait(line.as_str()).await };
        match self.scope.within(checked_send(check, send)).await {
            Ok(Ok(result)) => result.map_err(|_| SendError::Unconfirmed),
            _ => Err(SendError::Unconfirmed),
        }
    }

    fn check_room(&self) -> Result<(), Stop> {
        self.scope.check_session()?;
        let consent = &self.scope.consent;
        if Zeroizing::new(self.scope.client.uid()).as_str() != consent.local.uid {
            return Err(Stop::RoomChanged);
        }
        self.scope.check_members()?;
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

    fn check_route(&self, route: ChannelRoute, published: bool) -> Result<(), Stop> {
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
