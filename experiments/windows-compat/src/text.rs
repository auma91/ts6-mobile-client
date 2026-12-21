//! One-shot text probes on an already admitted tsclient-rs 0.4.0 client.
//!
//! The caller owns consent, admission and teardown. Use a dedicated room with
//! only the two consenting participants and an independently verified roster.
//! Configure the SDK with its no-op logger and omit logging middleware. Disable
//! automatic reconnect and serialize this probe with room-changing operations.
//! Use one bridge per admitted client and abort it on any external scope loss.

use std::collections::BTreeMap;
use std::future::{Future, poll_fn};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::time::Duration;

use std::num::NonZeroU64;
use std::sync::Mutex;
use tokio::sync::oneshot;
use tokio::time::{self, Instant, MissedTickBehavior};
use ts6_bindings::Session;
use ts6_session::ChannelId;
use ts6_session::chat::{MAX_TEXT_BYTES, Membership, Peer, wire::ChannelRoute};
use ts6_session::control::{Capability, Command, Context, Outcome, Snapshot, Target};
use ts6_session::{
    chat::{self, Incoming},
    ports::{AudioSource, Clock, Transport},
    roster::MemberId,
};
#[cfg(any(windows, test))]
use ts6_session::{
    chat::{Chat, Payload},
    control::{Control, Intent, Phase, SCHEMA},
};
use tsclient_rs::{
    AbortSignal, Client, ClientInfo, ClientStatus, ClientType, Event, TextMessageTarget, ViewStatus,
};
use zeroize::Zeroizing;

mod interactive;
mod native_send;
mod outbox;
pub(crate) mod pair;
mod receipt;
mod retained;
pub use interactive::{InteractiveChannel, InteractiveChannelPlan};
pub use native_send::{
    ChannelGrantSnapshot, ChannelSender, InteractiveChannelGrant, InteractiveChannelSender,
};
pub use outbox::Outbox;
pub use pair::{PairError, PairPlan, PairResult, PairSide};
pub use retained::RetainedChannelReceiver;

const ROOM_CHECK_INTERVAL: Duration = Duration::from_millis(50);

/// A separately verified UID and its current SDK client slot.
#[derive(Clone, Copy)]
pub struct Member<'a> {
    pub slot: i32,
    pub uid: &'a str,
}

/// Explicit opt-in for one admitted connection and two known regular clients.
/// The owner supplies the SDK session number from admission and the matching
/// project Control context. Neither an event nor a nickname grants consent.
#[derive(Clone, Copy)]
pub struct RoomConsent<'a> {
    pub context: Context,
    /// The mapping built during the same admission that populated Roster.
    pub identities: &'a BTreeMap<String, MemberId>,
    pub sdk_session: u64,
    pub channel: ChannelId,
    pub local: Member<'a>,
    pub peer: Member<'a>,
}

impl RoomConsent<'_> {
    fn member_ids(&self) -> Result<(MemberId, MemberId), Stop> {
        let local = *self
            .identities
            .get(self.local.uid)
            .ok_or(Stop::RoomChanged)?;
        let peer = *self
            .identities
            .get(self.peer.uid)
            .ok_or(Stop::RoomChanged)?;
        (local != peer)
            .then_some((local, peer))
            .ok_or(Stop::RoomChanged)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Cancelled,
    Deadline,
    Permission,
    RoomChanged,
    ReceiveUsed,
    ReceiveClosed,
    Projection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    SendUsed,
    InvalidPayload,
    Stopped(Stop),
    Unconfirmed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Channel,
    Peer,
}

impl Mode {
    fn matches_recipient(self, mode: i32, target: u64, channel: u64, local_slot: i32) -> bool {
        match self {
            Self::Channel => {
                mode == i32::from(TextMessageTarget::Channel) && (target == 0 || target == channel)
            }
            Self::Peer => mode == 1 && valid_slot(local_slot) && target == local_slot as u64,
        }
    }
}

/// Track permission withdrawal separately from the caller's Stop signal.
/// A later Stop cannot replace a withdrawal already observed by the SDK.
#[derive(Clone)]
pub struct PermissionWatch {
    signal: Arc<AbortSignal>,
    revoked: Arc<AtomicBool>,
}

impl From<AbortSignal> for PermissionWatch {
    fn from(signal: AbortSignal) -> Self {
        Arc::new(signal).into()
    }
}

impl From<Arc<AbortSignal>> for PermissionWatch {
    fn from(signal: Arc<AbortSignal>) -> Self {
        Self {
            signal,
            revoked: Arc::default(),
        }
    }
}

impl PermissionWatch {
    fn withdraw(&self) {
        self.revoked.store(true, Ordering::Release);
        self.signal.abort();
    }

    fn listener(&self) -> Arc<dyn Fn(Event) + Send + Sync> {
        let signal = Arc::downgrade(&self.signal);
        let revoked = Arc::downgrade(&self.revoked);
        Arc::new(move |_| {
            if let (Some(signal), Some(revoked)) = (signal.upgrade(), revoked.upgrade()) {
                Self { signal, revoked }.withdraw();
            }
        })
    }

    fn cause(&self) -> Stop {
        if self.revoked.load(Ordering::Acquire) {
            Stop::Permission
        } else {
            Stop::Cancelled
        }
    }

    fn check(&self) -> Result<(), Stop> {
        if self.signal.is_aborted() {
            return Err(self.cause());
        }
        if self.revoked.load(Ordering::Acquire) {
            return Err(Stop::Permission);
        }
        Ok(())
    }
}

struct Scope<'a> {
    client: &'a Client,
    consent: RoomConsent<'a>,
    mode: Mode,
    revision: u64,
    deadline: Instant,
    cancel: PermissionWatch,
}

type Delivery = (Arc<Inbox>, oneshot::Receiver<Zeroizing<String>>);

impl Scope<'_> {
    fn subscribe(&self) -> Delivery {
        let mode = self.mode;
        let RoomConsent {
            channel,
            local,
            peer,
            ..
        } = &self.consent;
        let channel = channel.get();
        let (sender, receiver) = oneshot::channel();
        let inbox = Arc::new(Inbox {
            deadline: self.deadline,
            cancel: self.cancel.signal.as_ref().clone(),
            peer_slot: peer.slot,
            peer_uid: Zeroizing::new(peer.uid.to_owned()),
            sender: Mutex::new(Some(sender)),
        });
        let weak_inbox = Arc::downgrade(&inbox);
        let local_slot = local.slot;
        self.client.on_text_message(Arc::new(move |event| {
            let Event::TextMessage(message) = event else {
                return;
            };
            let text = Zeroizing::new(message.message);
            let Some(inbox) = weak_inbox.upgrade() else {
                return;
            };
            if mode.matches_recipient(message.target_mode, message.target_id, channel, local_slot) {
                inbox.offer(message.invoker_id, &message.invoker_uid, text);
            }
        }));

        (inbox, receiver)
    }

    fn check(&self) -> Result<(), Stop> {
        self.check_session()?;
        if self.mode == Mode::Peer {
            self.check_members()?;
            self.check_session()?;
        }
        Ok(())
    }

    fn check_session(&self) -> Result<(), Stop> {
        self.cancel.check()?;
        if Instant::now() >= self.deadline {
            return Err(Stop::Deadline);
        }
        let client = self.client;
        if self.consent.sdk_session == 0
            || client.status() != ClientStatus::Connected
            || client.session() != self.consent.sdk_session
            || client.view_status() != ViewStatus::Live
            || client.client_id() != self.consent.local.slot
            || client.channel_id() != self.consent.channel.get()
            || client.view_revision() != self.revision
        {
            return Err(Stop::RoomChanged);
        }
        Ok(())
    }

    fn check_members(&self) -> Result<(), Stop> {
        let room = &self.consent;
        let channel = room.channel.get();
        let members = self.client.clients_in(channel);
        matches_room(&members, channel, &room.local, &room.peer)
            .then_some(())
            .ok_or(Stop::RoomChanged)
    }

    async fn within<T>(&self, operation: impl Future<Output = T>) -> Result<T, Stop> {
        tokio::pin!(operation);
        let mut checks = time::interval(ROOM_CHECK_INTERVAL);
        checks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = self.cancel.signal.wait_for_abort() => return Err(self.cancel.cause()),
                _ = time::sleep_until(self.deadline) => return Err(Stop::Deadline),
                _ = checks.tick() => self.check()?,
                result = poll_fn(|cx| {
                    if let Err(stop) = self.check() {
                        return Poll::Ready(Err(stop));
                    }
                    operation.as_mut().poll(cx).map(Ok)
                }) => {
                    let result = result?;
                    self.check()?;
                    return Ok(result);
                }
            }
        }
    }
}

/// Receive one SDK channel event into the admitted session's existing Chat.
/// The serialized owner supplies the original SDK view revision and admission
/// identity map, and opens this only after both room members explicitly opt in.
/// Serialize with SDK and Session updates, including membership and revocation.
pub struct ChannelReceiver<'a, T: Transport, A: AudioSource, C: Clock> {
    session: &'a Session<T, A, C>,
    scope: Scope<'a>,
    projection: chat::Scope,
    local: MemberId,
    peer: MemberId,
    roster_sequence: NonZeroU64,
    delivery: Delivery,
}

impl<'a, T: Transport, A: AudioSource, C: Clock> ChannelReceiver<'a, T, A, C> {
    /// Publish receive membership at the next Chat feed position. The caller
    /// already owns a Chat-enabled session with the matching admitted roster.
    /// The membership carries unknown send capabilities for every target.
    pub fn open(
        client: &'a Client,
        session: &'a Session<T, A, C>,
        consent: RoomConsent<'a>,
        revision: u64,
        membership_sequence: NonZeroU64,
        deadline: Instant,
        cancel: AbortSignal,
    ) -> Result<Self, Stop> {
        let scope = Scope {
            client,
            consent,
            mode: Mode::Channel,
            revision,
            deadline,
            cancel: Arc::new(cancel).into(),
        };
        scope.check_session()?;
        if Zeroizing::new(client.uid()).as_str() != scope.consent.local.uid {
            return Err(Stop::RoomChanged);
        }
        let (local, peer) = scope.consent.member_ids()?;
        scope.check_members()?;
        let route = session.channel_text_route().ok_or(Stop::Projection)?;
        if route.context() != scope.consent.context || route.channel() != scope.consent.channel {
            return Err(Stop::RoomChanged);
        }
        let cursor = session.snapshot().cursor();
        let sequence = session
            .roster_snapshot(cursor)
            .ok()
            .and_then(|view| view.membership)
            .and_then(|members| NonZeroU64::new(members.sequence))
            .ok_or(Stop::RoomChanged)?;
        let receiver = Self {
            roster_sequence: sequence,
            delivery: scope.subscribe(),
            session,
            scope,
            projection: route.scope(),
            local,
            peer,
        };
        receiver.check_roster()?;
        receiver.scope.check_session()?;
        publish_channel_membership(
            session,
            route,
            membership_sequence,
            local,
            peer,
            Capability::Unknown,
        )?;
        Ok(receiver)
    }

    /// Accept only the first matching message delivered by this SDK client.
    /// The serialized owner supplies the original Chat feed sequence.
    pub async fn receive_once(mut self, sequence: NonZeroU64) -> Result<(), Stop> {
        self.receive_if(sequence, |_| true).await.map(drop)
    }

    async fn receive_if(
        &mut self,
        sequence: NonZeroU64,
        accepts: impl FnOnce(&str) -> bool,
    ) -> Result<bool, Stop> {
        let text = self
            .scope
            .within(&mut self.delivery.1)
            .await?
            .map_err(|_| Stop::ReceiveClosed)?;
        self.scope.check_members()?;
        self.check_roster()?;
        self.scope.check_session()?;
        if !accepts(text.as_str()) {
            return Ok(false);
        }
        self.session
            .receive_chat(
                self.projection,
                sequence,
                Incoming {
                    sender: self.peer.0,
                    recipient: Target::Channel(self.scope.consent.channel),
                    text: text.as_str(),
                    echo: None,
                },
            )
            .map_err(|_| Stop::Projection)?;
        Ok(true)
    }

    fn check_roster(&self) -> Result<(), Stop> {
        let roster = self
            .session
            // An outbound command advances the control cursor. Require the
            // original room, chat scope and roster sequence across that send.
            .roster_snapshot(self.session.snapshot().cursor())
            .map_err(|_| Stop::RoomChanged)?;
        check_room_roster(
            roster,
            &self.scope.consent,
            self.roster_sequence,
            self.local,
            self.peer,
        )
    }
}

fn check_room_roster(
    roster: ts6_bindings::roster::Snapshot,
    consent: &RoomConsent<'_>,
    sequence: NonZeroU64,
    local: MemberId,
    peer: MemberId,
) -> Result<(), Stop> {
    let membership = roster.membership.ok_or(Stop::RoomChanged)?;
    let mut in_room = membership
        .members
        .iter()
        .filter(|member| member.channel == consent.channel);
    if membership.sequence != sequence.get()
        || roster.cursor.context != consent.context
        || roster.channel != consent.channel
        || membership.local != local
        || in_room.clone().count() != 2
        || !in_room.all(|member| member.id == local || member.id == peer)
    {
        return Err(Stop::RoomChanged);
    }
    Ok(())
}

fn publish_channel_membership(
    session: &Session<impl Transport, impl AudioSource, impl Clock>,
    route: ChannelRoute,
    sequence: NonZeroU64,
    local: MemberId,
    peer: MemberId,
    send_channel: Capability,
) -> Result<(), Stop> {
    session
        .replace_chat_membership(
            route.scope(),
            sequence,
            Membership {
                local: local.0,
                peers: &[Peer {
                    uid: peer.0,
                    channel: Some(route.channel()),
                    send_private: Capability::Unknown,
                }],
                send_server: Capability::Unknown,
                send_channel,
            },
        )
        .map_err(|_| Stop::Projection)
}

struct Inbox {
    deadline: Instant,
    cancel: AbortSignal,
    peer_slot: i32,
    peer_uid: Zeroizing<String>,
    sender: Mutex<Option<oneshot::Sender<Zeroizing<String>>>>,
}

impl Inbox {
    fn offer(&self, slot: i32, uid: &str, text: Zeroizing<String>) {
        if slot == self.peer_slot
            && uid == self.peer_uid.as_str()
            && !text.is_empty()
            && text.len() <= MAX_TEXT_BYTES
            && !text.contains('\0')
            && let Ok(mut slot) = self.sender.lock()
            && let Some(sender) = slot.take()
            && !self.cancel.is_aborted()
            && Instant::now() < self.deadline
        {
            let _ = sender.send(text);
        }
    }
}

// Keep the legacy SDK sender on Windows. Android sends only through
// the Session-bound ChannelSender with a current channel grant.
#[cfg(windows)]
pub struct ChannelText<'a> {
    scope: Scope<'a>,
    local_member: MemberId,
    peer_member: MemberId,
    projection: chat::Scope,
    peer_check: Option<chat::PeerCheck>,
    inbox: Option<Delivery>,
    send_used: bool,
}

#[cfg(windows)]
impl<'a> ChannelText<'a> {
    /// Open separately from login, with an absolute Tokio deadline. A change
    /// to the SDK view revision invalidates the entire opt-in.
    pub fn open(
        client: &'a Client,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        chat: &mut Chat,
        consent: RoomConsent<'a>,
        deadline: Instant,
        cancel: AbortSignal,
    ) -> Result<Self, Stop> {
        Self::open_mode(
            client,
            control,
            chat,
            consent,
            deadline,
            cancel,
            Mode::Channel,
        )
    }

    /// Explicitly opt in to direct text with the consenting peer in a dedicated
    /// two-member test room. Before enqueueing, publish a fresh, independently
    /// verified per-peer grant to Chat. Abort on any external loss of scope or
    /// permission. An SDK own-permissions change also revokes this opt-in.
    pub fn open_peer(
        client: &'a Client,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        chat: &mut Chat,
        consent: RoomConsent<'a>,
        deadline: Instant,
        cancel: AbortSignal,
    ) -> Result<Self, Stop> {
        Self::open_mode(client, control, chat, consent, deadline, cancel, Mode::Peer)
    }

    fn open_mode(
        client: &'a Client,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        chat: &mut Chat,
        consent: RoomConsent<'a>,
        deadline: Instant,
        cancel: AbortSignal,
        mode: Mode,
    ) -> Result<Self, Stop> {
        let state = control.snapshot();
        if state.context != consent.context
            || state.view.phase != Phase::Ready
            || state.view.channel != Some(consent.channel)
            || state
                .view
                .movement
                .is_some_and(|r| r.outcome == Outcome::Pending)
            || client.uid() != consent.local.uid
        {
            return Err(Stop::RoomChanged);
        }
        let projection = chat.sync(control).map_err(|_| Stop::Projection)?;
        let scope = Scope {
            client,
            consent,
            mode,
            revision: client.view_revision(),
            deadline,
            cancel: Arc::new(cancel).into(),
        };
        scope.check_session()?;
        let (local_member, peer_member) = scope.consent.member_ids()?;
        scope.check_members()?;
        scope.check_session()?;
        let peer_check = if mode == Mode::Peer {
            client.on_own_permissions_changed(scope.cancel.listener());
            Some(chat.begin_peer_check(peer_member.0))
        } else {
            None
        };
        // Subscribe before handing off a send so a fast reply cannot be lost.
        let inbox = scope.subscribe();
        scope.check()?;
        Ok(Self {
            scope,
            local_member,
            peer_member,
            projection,
            peer_check,
            inbox: Some(inbox),
            send_used: false,
        })
    }

    /// Project exactly one verified peer event into the original Chat placement.
    /// Sequence comes from the serialized project feed. Never infer an echo.
    pub async fn receive_once(
        &mut self,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        chat: &mut Chat,
        sequence: NonZeroU64,
    ) -> Result<(), Stop> {
        let (_hold, receiver) = self.inbox.take().ok_or(Stop::ReceiveUsed)?;
        let text = self
            .scope
            .within(receiver)
            .await?
            .map_err(|_| Stop::ReceiveClosed)?;
        chat.receive(
            control,
            self.projection,
            sequence,
            Incoming {
                sender: self.peer_member.0,
                recipient: match self.scope.mode {
                    Mode::Channel => Target::Channel(self.scope.consent.channel),
                    Mode::Peer => Target::Peer(self.local_member.0),
                },
                text: text.as_str(),
                echo: None,
            },
        )
        .map_err(|_| Stop::Projection)
    }

    /// Calling this method is the explicit send opt-in. Supply the exact
    /// payload taken during the project's synchronous Chat enqueue.
    /// Success means SDK handoff only. Once attempted, an error may leave the
    /// outcome unknown. The bridge never submits a second command.
    pub async fn send_once(
        &mut self,
        control: &mut Control<impl Transport, impl AudioSource, impl Clock>,
        chat: &mut Chat,
        payload: Payload,
    ) -> Result<(), SendError> {
        if self.send_used {
            return Err(SendError::SendUsed);
        }
        self.scope.check().map_err(SendError::Stopped)?;
        let command = payload.command();
        let mode = self.scope.mode;
        let target = match mode {
            Mode::Channel => Target::Channel(self.scope.consent.channel),
            Mode::Peer => Target::Peer(self.peer_member.0),
        };
        control.tick();
        if command.context != self.scope.consent.context
            || !handoff_allowed(
                control,
                chat,
                self.projection,
                command,
                target,
                self.peer_check.as_ref(),
            )
        {
            return Err(SendError::InvalidPayload);
        }
        let line = text_command(mode, self.scope.consent.peer.slot, payload.text())?;
        drop(payload);
        self.scope.check().map_err(SendError::Stopped)?;
        self.send_used = true;

        // The SDK acknowledgement helpers can resubmit after flood refusal.
        // This call hands off once, without waiting for a server command result.
        let send = self.scope.client.send_command_no_wait(line.as_str());
        tokio::pin!(send);
        match self
            .scope
            .within(poll_fn(|cx| {
                // The SDK throttle may suspend. Expire a due receipt before each poll.
                control.tick();
                let allowed = match mode {
                    Mode::Channel => pending_message(control.snapshot(), command),
                    Mode::Peer => handoff_allowed(
                        control,
                        chat,
                        self.projection,
                        command,
                        target,
                        self.peer_check.as_ref(),
                    ),
                };
                if !allowed || self.scope.check().is_err() {
                    return Poll::Ready(Err(tsclient_rs::Error::NotConnected));
                }
                send.as_mut().poll(cx)
            }))
            .await
        {
            Ok(Ok(())) => Ok(()),
            _ => Err(SendError::Unconfirmed),
        }
    }
}

fn pending_message(state: Snapshot, command: Command) -> bool {
    state
        .view
        .message
        .is_some_and(|receipt| receipt.command == command && receipt.outcome == Outcome::Pending)
}

#[cfg(any(windows, test))]
fn handoff_allowed(
    control: &Control<impl Transport, impl AudioSource, impl Clock>,
    chat: &mut Chat,
    projection: chat::Scope,
    command: Command,
    target: Target,
    check: Option<&chat::PeerCheck>,
) -> bool {
    let state = control.snapshot();
    command.schema == SCHEMA
        && command.context == state.context
        && matches!(command.intent, Intent::Send { target: actual, .. } if actual == target)
        && pending_message(state, command)
        && chat.sync(control) == Ok(projection)
        && match target {
            Target::Channel(_) => chat.can_send_channel(projection),
            Target::Peer(peer) => check.is_some_and(|watch| chat.can_send_peer(watch, peer)),
            Target::Server => false,
        }
}

fn matches_room(
    members: &[ClientInfo],
    channel: u64,
    local: &Member<'_>,
    peer: &Member<'_>,
) -> bool {
    let has_member = |member| {
        members
            .iter()
            .any(|info| matches_member(info, channel, member))
    };
    local.slot != peer.slot
        && local.uid != peer.uid
        && members.len() == 2
        && has_member(local)
        && has_member(peer)
}

fn valid_slot(slot: i32) -> bool {
    (1..=i32::from(u16::MAX)).contains(&slot)
}

fn matches_member(info: &ClientInfo, channel: u64, member: &Member<'_>) -> bool {
    valid_slot(member.slot)
        && !member.uid.is_empty()
        && info.id == member.slot
        && info.channel_id == channel
        && info.r#type == i32::from(ClientType::Voice)
        && info.uid.as_deref() == Some(member.uid)
}

fn text_command(mode: Mode, peer_slot: i32, text: &str) -> Result<Zeroizing<String>, SendError> {
    if text.is_empty()
        || text.len() > MAX_TEXT_BYTES
        || text.chars().any(|ch| {
            ch.is_control() && !matches!(ch, '\x07' | '\x08' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
        })
    {
        return Err(SendError::InvalidPayload);
    }

    let escaped = Zeroizing::new(tsclient_rs::escape(text).0);
    let line = Zeroizing::new(match mode {
        Mode::Channel => format!("sendtextmessage targetmode=2 msg={}", escaped.as_str()),
        Mode::Peer if valid_slot(peer_slot) => format!(
            "sendtextmessage targetmode=1 target={peer_slot} msg={}",
            escaped.as_str()
        ),
        Mode::Peer => return Err(SendError::InvalidPayload),
    });
    drop(escaped);

    Ok(line)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use ts6_session::chat::Payloads;
    use ts6_session::control::{ACK_TIMEOUT_MS, Error, Evidence, Update};
    use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey, MockTransport};

    #[test]
    fn channel_ingress_requires_current_sender_and_original_chat_scope() {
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
        let context = route.context();
        let identities = BTreeMap::from([
            ("local".to_owned(), MemberId(id(10))),
            ("peer".to_owned(), MemberId(id(11))),
        ]);
        let sdk_member = |slot, uid| Member { slot, uid };
        let consent = RoomConsent {
            context,
            identities: &identities,
            sdk_session: context.epoch.get(),
            channel: room,
            local: sdk_member(12, "local"),
            peer: sdk_member(17, "peer"),
        };
        // Exercise normalized ingress without opening an SDK connection.
        let (local, peer) = consent.member_ids().unwrap();
        publish_channel_membership(&session, route, id(1), local, peer, Capability::Unknown)
            .unwrap();
        assert!(!session.channel_text_route().unwrap().can_send());

        let row = |slot, uid: &str| ClientInfo {
            id: slot,
            channel_id: room.get(),
            r#type: i32::from(ClientType::Voice),
            uid: Some(uid.into()),
            ..Default::default()
        };
        let mode = i32::from(TextMessageTarget::Channel);
        let rows = [row(12, "local"), row(17, "peer")];
        let reused = [row(12, "local"), row(17, "replacement")];
        assert!(matches_room(
            &rows,
            room.get(),
            &consent.local,
            &consent.peer
        ));
        assert!(!matches_room(
            &reused,
            room.get(),
            &consent.local,
            &consent.peer
        ));
        assert!(!Mode::Channel.matches_recipient(mode, 31, room.get(), consent.local.slot));
        let valid = || Incoming {
            sender: peer.0,
            recipient: Target::Channel(room),
            text: "synthetic",
            echo: None,
        };
        session.receive_chat(route.scope(), id(2), valid()).unwrap();
        assert_eq!(
            session.receive_chat(route.scope(), id(2), valid()),
            Err(Error::Duplicate.into())
        );
        session
            .update(context, 1, Update::Placement(id(31)))
            .unwrap();
        session.update(context, 2, Update::Placement(room)).unwrap();
        assert_eq!(
            session.receive_chat(route.scope(), id(3), valid()),
            Err(Error::Stale.into())
        );
        let view = session.chat_view(session.snapshot().cursor()).unwrap();
        assert_eq!(view.messages.len(), 1);
        let message = &view.messages[0];
        assert_eq!(message.sender, peer.0);
        assert_eq!(message.conversation, Target::Channel(room));
        assert_eq!(message.text, "synthetic");
    }

    #[test]
    fn inbox_accepts_only_one_current_message_from_the_bound_peer() {
        for (cancel_first, expired) in [(true, false), (false, true), (false, false)] {
            let cancel = AbortSignal::new();
            if cancel_first {
                cancel.abort();
            }
            let deadline = if expired {
                Instant::now()
            } else {
                Instant::now() + Duration::from_secs(30)
            };
            let (sender, mut rx) = oneshot::channel();
            let inbox = Inbox {
                cancel,
                deadline,
                peer_slot: 2,
                peer_uid: Zeroizing::new("peer".to_owned()),
                sender: Mutex::new(Some(sender)),
            };
            inbox.offer(3, "peer", Zeroizing::new("wrong slot".to_owned()));
            inbox.offer(2, "other", Zeroizing::new("wrong UID".to_owned()));
            inbox.offer(2, "peer", Zeroizing::new("direct".to_owned()));
            inbox.offer(2, "peer", Zeroizing::new("duplicate".to_owned()));
            if cancel_first || expired {
                assert!(matches!(
                    rx.try_recv(),
                    Err(oneshot::error::TryRecvError::Closed)
                ));
            } else {
                assert_eq!(rx.try_recv().unwrap().as_str(), "direct");
            }
        }
    }

    #[test]
    fn channel_text_cannot_add_a_command_or_another_target() {
        let text = "A |targetmode=3\nB\\";
        assert_eq!(
            text_command(Mode::Channel, 0, text).unwrap().as_str(),
            r"sendtextmessage targetmode=2 msg=A\s\ptargetmode=3\nB\\"
        );
        for text in ["", "\0", "\u{1b}", &"x".repeat(MAX_TEXT_BYTES + 1)] {
            assert!(matches!(
                text_command(Mode::Channel, 0, text),
                Err(SendError::InvalidPayload)
            ));
        }
        assert_eq!(
            text_command(Mode::Peer, 17, text).unwrap().as_str(),
            r"sendtextmessage targetmode=1 target=17 msg=A\s\ptargetmode=3\nB\\"
        );
        for slot in [-1, 0, 65536] {
            assert!(text_command(Mode::Peer, slot, "x").is_err());
        }
    }

    #[test]
    fn peer_text_requires_direct_mode_and_own_slot() {
        assert!(Mode::Peer.matches_recipient(1, 12, 30, 12));
        for (mode, target) in [(1, 0), (1, 17), (2, 30), (2, 12)] {
            assert!(!Mode::Peer.matches_recipient(mode, target, 30, 12));
        }
    }

    #[test]
    fn peer_binding_rejects_reused_slots_and_a_third_member() {
        let [local, peer] = [(12, "local"), (17, "peer")].map(|(slot, uid)| Member { slot, uid });
        let row = |id, uid: &str| ClientInfo {
            id,
            channel_id: 30,
            r#type: i32::from(ClientType::Voice),
            uid: Some(uid.into()),
            ..Default::default()
        };
        let mut rows = vec![row(12, "local"), row(17, "peer")];
        assert!(matches_room(&rows, 30, &local, &peer));
        rows[1] = row(17, "other");
        assert!(!matches_room(&rows, 30, &local, &peer));
        rows[1] = row(18, "peer");
        assert!(!matches_room(&rows, 30, &local, &peer));
        rows[1] = row(17, "peer");
        rows.push(row(18, "other"));
        assert!(!matches_room(&rows, 30, &local, &peer));
    }

    struct Outbox(Payloads);

    impl Transport for Outbox {
        fn enqueue(&mut self, command: Command) -> Result<(), Error> {
            self.0.take(command).map(drop).ok_or(Error::WrongTarget)
        }

        fn complete(&mut self, _: Context, _: NonZeroU64) {}
        fn cancel(&mut self, _: Context, _: NonZeroU64) {}
        fn disconnect(&mut self, _: Context) {}
    }

    struct TestClock<'a>(&'a Cell<u64>);

    impl Clock for TestClock<'_> {
        fn now_ms(&self) -> u64 {
            self.0.get()
        }
    }

    #[test]
    fn peer_handoff_rechecks_exact_command_grant_and_pending_receipt() {
        let id = |n| NonZeroU64::new(n).unwrap();
        let (local, peer, other, room) = (id(10), id(11), id(12), id(30));
        let keys = MockKey {
            server: id(1),
            identity: id(2),
            locked: false,
        };
        let context = Context::new(keys.server, keys.identity, id(1));
        let now = Cell::new(0);
        let payloads = Payloads::default();
        let outbox = Outbox(payloads.clone());
        let audio = MockAudio::default();
        let mut control =
            Control::ready(context, room, &keys, outbox, audio, TestClock(&now)).unwrap();
        let mut chat = Chat::new(&control, payloads);
        let scope = chat.sync(&control).unwrap();
        let allowed = Capability::Available(Evidence::Synthetic);
        let access = |chat: &mut Chat, control: &_, sequence, send_private| {
            chat.replace_membership(
                control,
                scope,
                id(sequence),
                Membership {
                    local,
                    peers: &[Peer {
                        uid: peer,
                        channel: Some(room),
                        send_private,
                    }],
                    send_server: Capability::Unknown,
                    send_channel: allowed,
                },
            )
            .unwrap();
        };
        access(&mut chat, &control, 1, allowed);
        let old = chat.begin_peer_check(peer);
        assert!(!chat.can_send_peer(&old, peer));
        access(&mut chat, &control, 2, allowed);
        assert!(chat.can_send_peer(&old, peer));
        let watch = chat.begin_peer_check(peer);
        assert!(!chat.can_send_peer(&watch, peer));
        access(&mut chat, &control, 3, allowed);
        assert!(!chat.can_send_peer(&old, peer));
        assert!(!chat.can_send_peer(&watch, other));
        let target = Target::Peer(peer);
        let draft = chat.draft(&control, scope, target, "direct").unwrap();
        chat.send(&mut control, draft, id(1)).unwrap();
        let command = chat.attempts().next().unwrap().payload().command();
        let current = |control: &_, chat: &mut Chat| {
            handoff_allowed(control, chat, scope, command, target, Some(&watch))
        };
        assert!(current(&control, &mut chat));
        for wrong in [Target::Peer(other), Target::Channel(room)] {
            let intent = Intent::Send {
                target: wrong,
                draft,
            };
            let changed = Command { intent, ..command };
            assert!(!handoff_allowed(
                &control,
                &mut chat,
                scope,
                changed,
                wrong,
                Some(&watch)
            ));
            assert!(!handoff_allowed(
                &control,
                &mut chat,
                scope,
                command,
                wrong,
                Some(&watch)
            ));
        }
        access(&mut chat, &control, 4, Capability::Unknown);
        assert!(!current(&control, &mut chat));
        access(&mut chat, &control, 5, allowed);
        assert!(current(&control, &mut chat));
        now.set(ACK_TIMEOUT_MS);
        control.tick();
        assert!(!current(&control, &mut chat));
        chat.sync(&control).unwrap();
        let attempt = chat.attempts().next().unwrap();
        assert_eq!(attempt.outcome(), Outcome::Uncertain);
        let replay = chat.send(&mut control, draft, id(2));
        assert_eq!(replay, Err(Error::WrongTarget.into()));
        assert_eq!(chat.attempts().count(), 1);
    }
}
