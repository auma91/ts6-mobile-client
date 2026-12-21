//! Receive-only SDK ingress for a retained, admitted Session.

use super::{MAX_TEXT_BYTES, Mode, PermissionWatch, Stop, valid_slot};
use crate::projection::Active;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Weak};
use tokio::sync::mpsc;
use ts6_bindings::{Context, Session, roster};
use ts6_session::chat::{Incoming, wire::ChannelRoute};
use ts6_session::control::Target;
use ts6_session::ports::{AudioSource, Clock, Transport};
use tsclient_rs::{ClientType, Event, EventMiddleware, TextMessage};
use zeroize::Zeroizing;

const CAPACITY: usize = 16;
const MAX_UID_BYTES: usize = 256;
const INGRESS_OPEN: u8 = u8::MAX;

/// An inbox for exactly one SDK view and one admitted Session roster.
/// Run SDK dispatch and Session operations on the same serialized owner (the
/// local current-thread runtime). Disable SDK reconnect for this owner.
pub struct RetainedChannelReceiver<'a, T: Transport, A: AudioSource, C: Clock> {
    active: &'a Active<'a>,
    session: &'a Session<T, A, C>,
    cancel: PermissionWatch,
    inbox: Result<Inbox, Stop>,
}

impl<'a, T: Transport, A: AudioSource, C: Clock> RetainedChannelReceiver<'a, T, A, C> {
    /// Open once per SDK client owner with the original admission evidence.
    /// Supply the exact issued context captured at admission, and publish
    /// Chat membership with the same member IDs before opening.
    /// The SDK retains one weak event hook until client teardown.
    pub fn open(
        placement: &crate::lab_policy::Placement<'_>,
        active: &'a Active<'a>,
        session: &'a Session<T, A, C>,
        admitted: Context,
        identities: &BTreeMap<String, roster::MemberId>,
        roster_sequence: NonZeroU64,
        cancel: impl Into<PermissionWatch>,
    ) -> Result<Self, Stop> {
        let cancel = cancel.into();
        check_owner(active, &cancel)?;
        let route = session.channel_text_route().ok_or(Stop::Projection)?;
        if !matches_admission(route, admitted, active.scope) || route.channel() != active.room {
            return Err(Stop::RoomChanged);
        }
        let membership = matching_roster(session, route, roster_sequence)?;
        let bindings = bind_members(active, identities, &membership)?;
        check_owner(active, &cancel)?;
        let (revision, local_slot) = (active.revision, active.own);
        if !std::ptr::eq(placement.client(), active.client)
            || !placement.current_muted_loopback()
            || !placement.claim_inbox()
        {
            return Err(Stop::RoomChanged);
        }
        let inbox = Inbox::new(
            route,
            roster_sequence,
            revision,
            local_slot,
            bindings,
            cancel.clone(),
        );
        active
            .client
            .use_event_middleware(vec![Box::new(Hook::new(&inbox.ingress))]);
        Ok(Self {
            active,
            session,
            cancel,
            inbox: Ok(inbox),
        })
    }

    pub(super) fn sender_watch(
        &self,
        client: &tsclient_rs::Client,
        session: &Session<T, A, C>,
    ) -> Result<(PermissionWatch, InboxWatch), Stop> {
        if !std::ptr::eq(client, self.active.client) || !std::ptr::eq(session, self.session) {
            return Err(Stop::Projection);
        }
        self.inbox.as_ref().map_err(|stop| *stop)?.sender_watch()
    }

    /// Deliver at most one message at the owner's next Chat feed position.
    /// Advance `sequence` on `Ok(true)` and retain it on `Ok(false)`.
    /// An error retires the inbox and drops all queued text. `ReceiveClosed`
    /// includes queue overflow. Recover the Chat feed through owner admission.
    pub fn try_receive(&mut self, sequence: NonZeroU64) -> Result<bool, Stop> {
        self.receive(None, sequence).map(|text| text.is_some())
    }

    /// Take one projected message for a room the owner explicitly verified.
    /// Supply the original independently verified remote member on every call.
    /// Advance the Chat feed sequence on `Some` and retain it on `None`.
    /// An error retires this inbox and drops queued text.
    pub fn try_receive_verified(
        &mut self,
        peer: roster::MemberId,
        sequence: NonZeroU64,
    ) -> Result<Option<Zeroizing<String>>, Stop> {
        self.receive(Some(peer), sequence)
    }

    fn receive(
        &mut self,
        peer: Option<roster::MemberId>,
        sequence: NonZeroU64,
    ) -> Result<Option<Zeroizing<String>>, Stop> {
        let check = || {
            check_owner(self.active, &self.cancel)?;
            if peer.is_some() && self.active.client.clients_in(self.active.room.get()).len() != 2 {
                return Err(Stop::RoomChanged);
            }
            Ok(())
        };
        Inbox::receive(&mut self.inbox, self.session, peer, sequence, check)
    }
}

fn matches_admission(route: ChannelRoute, admitted: Context, candidate: Context) -> bool {
    // The SDK projection precedes the private instance issued by Control.
    route.context() == admitted
        && Context::new(admitted.server, admitted.identity, admitted.epoch) == candidate
}

fn check_owner(active: &Active<'_>, cancel: &PermissionWatch) -> Result<(), Stop> {
    cancel.check()?;
    active.current().then_some(()).ok_or(Stop::RoomChanged)
}

fn matching_roster(
    session: &Session<impl Transport, impl AudioSource, impl Clock>,
    route: ChannelRoute,
    sequence: NonZeroU64,
) -> Result<roster::Membership, Stop> {
    let view = session
        .roster_snapshot(session.snapshot().cursor())
        .map_err(|_| Stop::RoomChanged)?;
    let membership = view.membership.ok_or(Stop::RoomChanged)?;
    if view.cursor.context != route.context()
        || view.channel != route.channel()
        || membership.sequence != sequence.get()
    {
        return Err(Stop::RoomChanged);
    }
    Ok(membership)
}

struct Binding {
    uid: Zeroizing<String>,
    member: roster::MemberId,
}

fn bind_members(
    active: &Active<'_>,
    identities: &BTreeMap<String, roster::MemberId>,
    roster: &roster::Membership,
) -> Result<BTreeMap<i32, Binding>, Stop> {
    let own_uid = Zeroizing::new(active.client.uid());
    if own_uid.is_empty() || identities.get(own_uid.as_str()) != Some(&roster.local) {
        return Err(Stop::RoomChanged);
    }
    let mut expected: BTreeSet<_> = roster
        .members
        .iter()
        .filter(|member| member.channel == active.room)
        .map(|member| member.id)
        .collect();
    let mut bindings = BTreeMap::new();
    let rows = active.client.clients_in(active.room.get());
    for row in rows
        .into_iter()
        .filter(|row| row.r#type == i32::from(ClientType::Voice))
    {
        let local = row.id == active.own;
        let mut uid = Zeroizing::new(row.uid.unwrap_or_default());
        if local && uid.is_empty() {
            uid = own_uid.clone();
        }
        let member = *identities.get(uid.as_str()).ok_or(Stop::RoomChanged)?;
        if !valid_slot(row.id)
            || row.channel_id != active.room.get()
            || uid.is_empty()
            || uid.len() > MAX_UID_BYTES
            || local != (member == roster.local)
            || (local && uid.as_str() != own_uid.as_str())
            || !expected.remove(&member)
            || bindings.insert(row.id, Binding { uid, member }).is_some()
        {
            return Err(Stop::RoomChanged);
        }
    }
    if !expected.is_empty() || !bindings.contains_key(&active.own) {
        return Err(Stop::RoomChanged);
    }
    Ok(bindings)
}

type Notice = (roster::MemberId, Zeroizing<String>);

struct Ingress {
    cancel: PermissionWatch,
    route: ChannelRoute,
    revision: u64,
    local_slot: i32,
    bindings: BTreeMap<i32, Binding>,
    sender: mpsc::Sender<Notice>,
    state: AtomicU8,
}

impl Ingress {
    fn check(&self) -> Result<(), Stop> {
        self.cancel.check()?;
        match self.state.load(Ordering::Acquire) {
            INGRESS_OPEN => Ok(()),
            state if state == Stop::RoomChanged as u8 => Err(Stop::RoomChanged),
            _ => Err(Stop::ReceiveClosed),
        }
    }

    fn stop(&self, reason: Stop) {
        let _ = self.state.compare_exchange(
            INGRESS_OPEN,
            reason as u8,
            Ordering::Release,
            Ordering::Relaxed,
        );
    }

    fn observe(&self, event: &Event) {
        match event {
            Event::TextMessage(message) => self.offer(message),
            Event::ViewChanged(view) if view.revision != self.revision => {
                self.stop(Stop::RoomChanged);
            }
            Event::NotificationOverflow { .. } => self.stop(Stop::ReceiveClosed),
            _ => {}
        }
    }

    fn offer(&self, message: &TextMessage) {
        if self.check().is_err()
            || !Mode::Channel.matches_recipient(
                message.target_mode,
                message.target_id,
                self.route.channel().get(),
                self.local_slot,
            )
        {
            return;
        }
        let Some(binding) = self
            .bindings
            .get(&message.invoker_id)
            .filter(|binding| binding.uid.as_str() == message.invoker_uid.as_str())
        else {
            self.stop(Stop::RoomChanged);
            return;
        };
        if message.invoker_id == self.local_slot
            || message.message.is_empty()
            || message.message.len() > MAX_TEXT_BYTES
            || message.message.contains('\0')
        {
            return;
        }
        if self
            .sender
            .try_send((binding.member, Zeroizing::new(message.message.clone())))
            .is_err()
        {
            self.stop(Stop::ReceiveClosed);
        }
    }
}

struct Hook {
    ingress: Weak<Ingress>,
    withdraw: Handler,
}

impl Hook {
    fn new(ingress: &Arc<Ingress>) -> Self {
        Self {
            ingress: Arc::downgrade(ingress),
            withdraw: ingress.cancel.listener(),
        }
    }
}

type Handler = Arc<dyn Fn(Event) + Send + Sync>;

impl EventMiddleware for Hook {
    fn wrap(&self, next: Handler) -> Handler {
        // SDK text and permission handlers run in separate spawned tasks. The
        // event middleware sees both in dispatch order without calling SDK or
        // Session methods from the hook.
        let ingress = self.ingress.clone();
        // The inbox can retire before a pending send. Watch permission
        // withdrawal independently, using only weak grant references.
        let withdraw = self.withdraw.clone();
        Arc::new(move |event| {
            if matches!(event, Event::OwnPermissionsChanged) {
                withdraw(Event::OwnPermissionsChanged);
            } else if let Some(ingress) = ingress.upgrade() {
                ingress.observe(&event);
            }
            next(event);
        })
    }
}

/// Bind sends to the installed ingress without keeping a retired inbox alive.
pub(super) struct InboxWatch(Weak<Ingress>);

impl InboxWatch {
    pub(super) fn check(&self) -> Result<(), Stop> {
        self.0.upgrade().ok_or(Stop::ReceiveClosed)?.check()
    }
}

struct Inbox {
    ingress: Arc<Ingress>,
    receiver: mpsc::Receiver<Notice>,
    roster_sequence: NonZeroU64,
}

impl Inbox {
    fn new(
        route: ChannelRoute,
        roster_sequence: NonZeroU64,
        revision: u64,
        local_slot: i32,
        bindings: BTreeMap<i32, Binding>,
        cancel: PermissionWatch,
    ) -> Self {
        let (sender, receiver) = mpsc::channel(CAPACITY);
        Self {
            ingress: Arc::new(Ingress {
                cancel,
                route,
                revision,
                local_slot,
                bindings,
                sender,
                state: AtomicU8::new(INGRESS_OPEN),
            }),
            receiver,
            roster_sequence,
        }
    }

    fn sender_watch(&self) -> Result<(PermissionWatch, InboxWatch), Stop> {
        self.ingress.check()?;
        Ok((
            self.ingress.cancel.clone(),
            InboxWatch(Arc::downgrade(&self.ingress)),
        ))
    }

    fn receive(
        inbox: &mut Result<Self, Stop>,
        session: &Session<impl Transport, impl AudioSource, impl Clock>,
        peer: Option<roster::MemberId>,
        sequence: NonZeroU64,
        check_owner: impl Fn() -> Result<(), Stop>,
    ) -> Result<Option<Zeroizing<String>>, Stop> {
        let result =
            inbox
                .as_mut()
                .map_err(|stop| *stop)?
                .project(session, peer, sequence, check_owner);
        if let Err(stop) = result {
            *inbox = Err(stop);
        }
        result
    }

    fn project(
        &mut self,
        session: &Session<impl Transport, impl AudioSource, impl Clock>,
        peer: Option<roster::MemberId>,
        sequence: NonZeroU64,
        check_owner: impl Fn() -> Result<(), Stop>,
    ) -> Result<Option<Zeroizing<String>>, Stop> {
        self.ingress.check()?;
        check_owner()?;
        let route = self.ingress.route;
        let roster = matching_roster(session, route, self.roster_sequence)?;
        let local = self.ingress.bindings[&self.ingress.local_slot].member;
        if roster.local != local {
            return Err(Stop::RoomChanged);
        }
        if let Some(peer) = peer {
            let current = session.channel_text_route().ok_or(Stop::RoomChanged)?;
            let remotes = roster
                .members
                .iter()
                .filter(|member| member.channel == route.channel() && member.id != local)
                .map(|member| member.id);
            if current.context() != route.context()
                || current.channel() != route.channel()
                || current.scope() != route.scope()
                || self.ingress.bindings.len() != 2
                || !self
                    .ingress
                    .bindings
                    .values()
                    .any(|binding| binding.member == peer)
                || !remotes.eq([peer])
            {
                return Err(Stop::RoomChanged);
            }
        }
        let (sender, text) = match self.receiver.try_recv() {
            Ok(notice) => notice,
            Err(mpsc::error::TryRecvError::Empty) => return Ok(None),
            Err(mpsc::error::TryRecvError::Disconnected) => return Err(Stop::ReceiveClosed),
        };
        if peer.is_some_and(|peer| peer != sender) {
            return Err(Stop::RoomChanged);
        }
        let incoming = Incoming {
            sender: sender.0,
            recipient: Target::Channel(route.channel()),
            text: text.as_str(),
            echo: None,
        };
        // This serialized handoff is the last cancellation point. A successful
        // receive commits this exact text and consumes the sequence. Do not
        // turn a committed receive into an error or clone the whole history.
        check_owner()?;
        self.ingress.check()?;
        session
            .receive_chat(route.scope(), sequence, incoming)
            .map_err(|_| Stop::Projection)?;
        Ok(Some(text))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{native_send::checked_inbox_send, publish_channel_membership};
    use super::*;
    use std::cell::Cell;
    use std::future::{Future, poll_fn};
    use std::pin::pin;
    use std::task::{Context as TaskContext, Poll, Waker};
    use ts6_session::chat::{Membership, Payloads, Peer};
    use ts6_session::control::{Capability, Context, Control, Evidence, Room};
    use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey, MockTransport};
    use tsclient_rs::TextMessageTarget;

    const FIRST: NonZeroU64 = NonZeroU64::MIN;
    const SECOND: NonZeroU64 = FIRST.saturating_add(1);
    const THIRD: NonZeroU64 = FIRST.saturating_add(2);
    const LOCAL: roster::MemberId = roster::MemberId(FIRST);
    const PEER: roster::MemberId = roster::MemberId(SECOND);
    type Fixture = Session<MockTransport, MockAudio, FakeClock>;

    fn install_roster(session: &Fixture, sequence: NonZeroU64) {
        let rows = [LOCAL, PEER].map(|id| roster::Member {
            id,
            channel: FIRST,
            name: roster::DisplayName::new("Fixture").unwrap(),
            talk_power: roster::TalkPower::Unknown,
        });
        let cursor = session.snapshot().cursor();
        let stamp = roster::Stamp { cursor, sequence };
        session.replace_roster(stamp, LOCAL, &rows).unwrap();
    }

    fn fixture() -> (Fixture, Inbox) {
        let keys = MockKey {
            server: FIRST,
            identity: FIRST,
            locked: false,
        };
        let session = Session::open(
            Control::ready(
                Context::new(FIRST, FIRST, FIRST),
                FIRST,
                &keys,
                MockTransport::default(),
                MockAudio::default(),
                FakeClock::default(),
            )
            .unwrap(),
        );
        let room = Room {
            id: FIRST,
            parent: None,
            locked: false,
            visible: None,
        };
        session
            .replace_tree(session.snapshot().context, 1, &[room])
            .unwrap();
        install_roster(&session, FIRST);
        session.enable_chat(Payloads::default()).unwrap();
        let route = session.channel_text_route().unwrap();
        let peer = Peer {
            uid: PEER.0,
            channel: Some(FIRST),
            send_private: Capability::Unknown,
        };
        let membership = Membership {
            local: LOCAL.0,
            peers: &[peer],
            send_server: Capability::Unknown,
            send_channel: Capability::Unknown,
        };
        session
            .replace_chat_membership(route.scope(), FIRST, membership)
            .unwrap();
        let binding = |uid: &str, member| Binding {
            uid: Zeroizing::new(uid.into()),
            member,
        };
        let bindings = BTreeMap::from([(1, binding("local", LOCAL)), (2, binding("peer", PEER))]);
        (
            session,
            Inbox::new(
                route,
                FIRST,
                1,
                1,
                bindings,
                tsclient_rs::AbortSignal::new().into(),
            ),
        )
    }

    fn text(slot: i32, uid: &str, body: &str) -> Event {
        Event::TextMessage(TextMessage {
            invoker_name: String::new(),
            invoker_uid: uid.into(),
            message: body.into(),
            invoker_groups: None,
            target_mode: i32::from(TextMessageTarget::Channel),
            target_id: 0,
            invoker_id: slot,
        })
    }

    #[test]
    fn admission_must_match_both_the_original_owner_and_the_sdk_candidate() {
        let (session, inbox) = fixture();
        let (other, _) = fixture();
        let route = inbox.ingress.route;
        let admitted = session.snapshot().context;
        let candidate = Context::new(FIRST, FIRST, FIRST);
        assert!(matches_admission(route, admitted, candidate));
        assert!(!matches_admission(
            route,
            other.snapshot().context,
            candidate
        ));
        assert!(!matches_admission(route, candidate, candidate));
        assert!(!matches_admission(
            route,
            admitted,
            Context::new(FIRST, FIRST, SECOND),
        ));
    }

    #[test]
    fn dispatch_revokes_the_shared_sender_before_the_sdk_listener_runs() {
        let (_session, inbox) = fixture();
        let sender = inbox.ingress.cancel.clone();
        let hook = Hook::new(&inbox.ingress).wrap(Arc::new(move |_| {
            assert_eq!(sender.check(), Err(Stop::Permission));
        }));
        assert_eq!(inbox.ingress.check(), Ok(()));
        hook(Event::OwnPermissionsChanged);
        assert_eq!(inbox.ingress.check(), Err(Stop::Permission));
    }

    #[test]
    fn withdrawal_after_overflow_still_precedes_sender_dispatch() {
        let (_session, inbox) = fixture();
        let sender = inbox.ingress.cancel.clone();
        let hook = Hook::new(&inbox.ingress);
        for _ in 0..=CAPACITY {
            inbox.ingress.observe(&text(2, "peer", "queued"));
        }
        assert_eq!(inbox.ingress.check(), Err(Stop::ReceiveClosed));
        drop(inbox);
        assert!(hook.ingress.upgrade().is_none());
        assert_eq!(sender.check(), Ok(()));
        let dispatch = hook.wrap(Arc::new(move |_| {
            assert_eq!(sender.check(), Err(Stop::Permission));
        }));
        dispatch(Event::OwnPermissionsChanged);
    }

    #[test]
    fn inbox_stop_blocks_sdk_poll_without_a_read_or_roster_change() {
        for stop in [Stop::RoomChanged, Stop::ReceiveClosed] {
            for polls_before_stop in [0, 1] {
                let (session, inbox) = fixture();
                let route = inbox.ingress.route;
                publish_channel_membership(
                    &session,
                    route,
                    SECOND,
                    LOCAL,
                    PEER,
                    Capability::Available(Evidence::ServerPermissions),
                )
                .unwrap();
                let (cancel, watch) = inbox.sender_watch().unwrap();
                let hook = Hook::new(&inbox.ingress).wrap(Arc::new(drop));
                let check = || {
                    cancel.check()?;
                    matching_roster(&session, route, FIRST)?;
                    let current = session.channel_text_route().ok_or(Stop::Projection)?;
                    assert!(current.can_send());
                    assert_eq!(current.membership_sequence(), Some(SECOND));
                    Ok(())
                };
                let polls = Cell::new(0);
                let sdk = poll_fn(|_| {
                    let prior = polls.get();
                    polls.set(prior + 1);
                    if prior == 0 {
                        Poll::Pending
                    } else {
                        Poll::Ready(())
                    }
                });
                let mut send = pin!(checked_inbox_send(&watch, check, sdk));
                let mut cx = TaskContext::from_waker(Waker::noop());
                if polls_before_stop == 1 {
                    assert_eq!(send.as_mut().poll(&mut cx), Poll::Pending);
                }

                if stop == Stop::RoomChanged {
                    hook(text(2, "wrong-uid", "wrong sender"));
                } else {
                    for _ in 0..=CAPACITY {
                        hook(text(2, "peer", "queued"));
                    }
                }

                assert_eq!(send.as_mut().poll(&mut cx), Poll::Ready(Err(stop)));
                assert_eq!(polls.get(), polls_before_stop);
                drop(inbox);
                assert_eq!(watch.check(), Err(Stop::ReceiveClosed));
            }
        }
    }

    #[test]
    fn cancelled_hook_rejects_new_text_without_a_consumer_poll() {
        let (_session, mut inbox) = fixture();
        inbox.ingress.cancel.signal.abort();
        inbox.ingress.observe(&text(2, "peer", "late"));
        assert!(matches!(
            inbox.receiver.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }

    #[test]
    fn delivers_two_distinct_messages_through_one_hook() {
        let (session, mut inbox) = fixture();
        let hook = Hook::new(&inbox.ingress).wrap(Arc::new(drop));
        hook(text(1, "local", "echo"));
        hook(text(2, "peer", "first"));
        let mut project = |sequence| {
            inbox
                .project(&session, None, sequence, || Ok(()))
                .map(|text| text.is_some())
        };
        assert_eq!(project(SECOND), Ok(true));
        assert_eq!(project(THIRD), Ok(false));
        hook(text(2, "peer", "second"));
        assert_eq!(project(THIRD), Ok(true));
        let view = session.chat_view(session.snapshot().cursor()).unwrap();
        assert_eq!(view.messages.len(), 2);
        assert!(view.messages[0].text == "first" && view.messages[1].text == "second");
        assert!(
            view.messages
                .iter()
                .all(|entry| entry.sender == PEER.0 && entry.echo.is_none())
        );
    }

    #[test]
    fn verified_receive_projects_identical_messages_once_each() {
        let (session, inbox) = fixture();
        let hook = Hook::new(&inbox.ingress).wrap(Arc::new(drop));
        hook(text(2, "peer", "same"));
        hook(text(2, "peer", "same"));
        let mut inbox = Ok(inbox);
        let mut take =
            |sequence| Inbox::receive(&mut inbox, &session, Some(PEER), sequence, || Ok(()));
        assert_eq!(take(SECOND).unwrap().unwrap().as_str(), "same");
        let view = session.chat_view(session.snapshot().cursor()).unwrap();
        assert_eq!(view.messages.len(), 1);
        assert_eq!(view.messages[0].sequence, SECOND);
        assert_eq!(take(THIRD).unwrap().unwrap().as_str(), "same");
        assert!(take(THIRD.saturating_add(1)).unwrap().is_none());

        // An identical queued message cannot be matched to the old history entry.
        hook(text(2, "peer", "same"));
        assert!(matches!(take(THIRD), Err(Stop::Projection)));
        assert!(matches!(
            take(THIRD.saturating_add(1)),
            Err(Stop::Projection)
        ));
        let view = session.chat_view(session.snapshot().cursor()).unwrap();
        assert_eq!(view.messages.len(), 2);
        assert_eq!(view.messages[1].sequence, THIRD);
    }

    #[test]
    fn cancellation_before_handoff_leaves_the_chat_position_unused() {
        let (session, inbox) = fixture();
        let scope = inbox.ingress.route.scope();
        inbox.ingress.observe(&text(2, "peer", "withdrawn"));
        let mut inbox = Ok(inbox);
        let first_check = std::cell::Cell::new(true);
        let result = Inbox::receive(&mut inbox, &session, Some(PEER), SECOND, || {
            if first_check.replace(false) {
                Ok(())
            } else {
                Err(Stop::RoomChanged)
            }
        });
        assert!(matches!(result, Err(Stop::RoomChanged)));
        assert!(inbox.is_err());
        assert!(
            session
                .chat_view(session.snapshot().cursor())
                .unwrap()
                .messages
                .is_empty()
        );
        session
            .receive_chat(
                scope,
                SECOND,
                Incoming {
                    sender: PEER.0,
                    recipient: Target::Channel(FIRST),
                    text: "current",
                    echo: None,
                },
            )
            .unwrap();
    }

    #[test]
    fn cancellation_after_handoff_cannot_turn_a_commit_into_failure() {
        let (session, inbox) = fixture();
        inbox.ingress.observe(&text(2, "peer", "committed"));
        let mut inbox = Ok(inbox);
        let result = Inbox::receive(&mut inbox, &session, Some(PEER), SECOND, || {
            if session
                .chat_view(session.snapshot().cursor())
                .unwrap()
                .messages
                .is_empty()
            {
                Ok(())
            } else {
                Err(Stop::RoomChanged)
            }
        });
        assert_eq!(result.unwrap().unwrap().as_str(), "committed");
        let view = session.chat_view(session.snapshot().cursor()).unwrap();
        assert_eq!(view.messages.len(), 1);
        assert_eq!(view.messages[0].sequence, SECOND);
        assert_eq!(view.messages[0].text, "committed");
    }

    #[test]
    fn verified_receive_retires_on_wrong_peer_or_stale_roster() {
        for peer in [LOCAL, roster::MemberId(THIRD), PEER] {
            let (session, inbox) = fixture();
            let ingress = Arc::downgrade(&inbox.ingress);
            inbox.ingress.observe(&text(2, "peer", "queued"));
            if peer == PEER {
                install_roster(&session, SECOND);
            }
            let mut inbox = Ok(inbox);
            assert!(matches!(
                Inbox::receive(&mut inbox, &session, Some(peer), SECOND, || Ok(())),
                Err(Stop::RoomChanged)
            ));
            assert!(ingress.upgrade().is_none());
            let view = session.chat_view(session.snapshot().cursor()).unwrap();
            assert!(view.messages.is_empty());
        }
    }

    #[test]
    fn empty_poll_rejects_a_replaced_roster() {
        let (session, mut inbox) = fixture();
        let idle = inbox.project(&session, None, SECOND, || Ok(()));
        assert!(idle.unwrap().is_none());
        install_roster(&session, SECOND);
        assert!(matches!(
            inbox.project(&session, None, SECOND, || Ok(())),
            Err(Stop::RoomChanged)
        ));
    }

    #[test]
    fn invalidation_rejects_queued_delivery() {
        for stop in [Stop::RoomChanged, Stop::Permission, Stop::ReceiveClosed] {
            let (session, mut inbox) = fixture();
            let hook = Hook::new(&inbox.ingress).wrap(Arc::new(drop));
            hook(text(2, "peer", "queued"));
            match stop {
                Stop::RoomChanged => install_roster(&session, SECOND),
                Stop::Permission => hook(Event::OwnPermissionsChanged),
                Stop::ReceiveClosed => {
                    for _ in 0..CAPACITY {
                        hook(text(2, "peer", "overflow"));
                    }
                }
                _ => unreachable!(),
            }
            let result = inbox.project(&session, None, SECOND, || Ok(()));
            assert_eq!(result.err(), Some(stop));
            let view = session.chat_view(session.snapshot().cursor()).unwrap();
            assert!(view.messages.is_empty());
        }
    }
}
