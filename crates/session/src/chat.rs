//! In-memory classic chat for one Control and its serialized owner.
//! The adapter supplies normalized membership and message events. No wire IDs,
//! recipient delivery confirmation, or server history are inferred here.

use crate::control::{self, Batch, Capability, Command, Context, Control, Cursor, Intent};
use crate::control::{Outcome, Phase, Receipt, ReceiptId, Target, View};
use crate::ports::{AudioSource, Clock, KeyPort, Transport};
use crate::transport::welcome::members::{Admitted, Completed};
use crate::transport::{Backend, Driver};
use crate::{ChannelId, RequestId};
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::num::NonZeroU64 as Id;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub mod wire;

#[cfg(test)]
mod tests;

pub const MAX_TEXT_BYTES: usize = 4096;
pub const MAX_DRAFTS: usize = 32;
pub const MAX_ATTEMPTS: usize = control::RECEIPT_CAPACITY;
pub const MAX_HISTORY: usize = 128;
pub const MAX_PEERS: usize = crate::roster::MAX_MEMBERS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Control(control::Error),
    InvalidText,
    InvalidMembership,
    Gap,
    /// The adapter took the payload but Control could not admit the write.
    /// The attempt is retained as uncertain and the draft cannot be retried.
    HandoffUncertain,
}

impl From<control::Error> for Error {
    fn from(error: control::Error) -> Self {
        Self::Control(error)
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Text(Arc<str>);

impl Text {
    fn new(text: &str) -> Result<Self, Error> {
        if text.is_empty() || text.len() > MAX_TEXT_BYTES || text.contains('\0') {
            return Err(Error::InvalidText);
        }
        Ok(Self(Arc::from(text)))
    }
}

/// Placement evidence from this chat projection. Capture it when registering
/// the feed or selecting a conversation and never restamp delayed work.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Scope {
    boundary: Cursor,
    channel: Option<ChannelId>,
}

impl fmt::Debug for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scope").finish_non_exhaustive()
    }
}

/// Current classic text send access for the selected destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAccess {
    Allowed,
    /// Classic channel text requires membership in the selected room.
    MembershipRequired,
    /// The current evidence denies sending or marks it unsupported.
    Denied,
    /// The current evidence does not establish send permission.
    Unknown,
}

/// A point-in-time destination sample. Sending still requires admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextDestination {
    pub target: Target,
    pub actual_channel: ChannelId,
    pub access: TextAccess,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    /// Opaque reference to a stable UID in this server, as in `Target::Peer`.
    pub uid: Id,
    /// Confirmed placement, when visible to the local identity.
    pub channel: Option<ChannelId>,
    pub send_private: Capability,
}

/// Full authority supplied by the serialized owner for the current placement.
/// Peers are currently visible and online. The local UID is supplied separately.
pub struct Membership<'a> {
    pub local: Id,
    pub peers: &'a [Peer],
    pub send_server: Capability,
    pub send_channel: Capability,
}

struct Access {
    membership_sequence: Id,
    peers: BTreeMap<Id, Peer>,
    send_server: Capability,
    send_channel: Capability,
}

/// A normalized event from the server. For private text, `recipient` contains
/// the actual recipient UID, including the local UID on inbound messages.
pub struct Incoming<'a> {
    pub sender: Id,
    pub recipient: Target,
    pub text: &'a str,
    /// Supply only with trustworthy request correlation from the adapter.
    /// A first echo requires a retained attempt to verify its text and target.
    pub echo: Option<ReceiptId>,
}

pub struct Message {
    scope: Scope,
    sequence: Id,
    sender: Id,
    conversation: Target,
    echo: Option<ReceiptId>,
    text: Text,
}

impl Message {
    pub fn context(&self) -> Context {
        self.scope.boundary.context
    }

    pub fn sequence(&self) -> Id {
        self.sequence
    }

    pub fn sender(&self) -> Id {
        self.sender
    }

    pub fn conversation(&self) -> Target {
        self.conversation
    }

    pub fn echo(&self) -> Option<ReceiptId> {
        self.echo
    }

    pub fn text(&self) -> &str {
        &self.text.0
    }
}

impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message").finish_non_exhaustive()
    }
}

/// Immutable text bound to the exact Control command for an enqueue attempt.
pub struct Payload {
    command: Command,
    text: Text,
}

impl Payload {
    pub fn command(&self) -> Command {
        self.command
    }

    pub fn text(&self) -> &str {
        &self.text.0
    }
}

impl fmt::Debug for Payload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Payload").finish_non_exhaustive()
    }
}

struct Staged {
    command: Command,
    payload: Option<Payload>,
}

/// Give a clone to the injected transport and the same slot to `Chat::new`.
/// Reserve queue capacity before taking text and reject the send if `take`
/// fails. Return `Ok` once a write may have escaped. Control requires a
/// synchronous take for admission and handles acknowledgement or timeout.
/// Before transmission, verify the original context and channel or resolve
/// the approved peer UID against live membership. A changed route fails closed.
#[derive(Clone, Default)]
pub struct Payloads {
    slot: Arc<Mutex<Option<Staged>>>,
}

impl Payloads {
    /// Called synchronously by `Transport::enqueue`. Checks the draft handle,
    /// target, request, schema, and full admitted context before taking the text.
    pub fn take(&self, command: Command) -> Option<Payload> {
        self.take_prepared(command, |_| Ok(()))
            .ok()
            .map(|(payload, ())| payload)
    }

    /// Keep the payload staged unless preparation succeeds under the slot lock.
    fn take_prepared<R>(
        &self,
        command: Command,
        prepare: impl FnOnce(&Payload) -> Result<R, control::Error>,
    ) -> Result<(Payload, R), control::Error> {
        let mut slot = self.slot.lock().expect("chat payload slot poisoned");
        let staged = slot
            .as_mut()
            .filter(|staged| staged.command == command)
            .ok_or(control::Error::Unverified)?;
        let prepared = prepare(staged.payload.as_ref().ok_or(control::Error::Unverified)?)?;
        let payload = staged.payload.take().expect("prepared a staged payload");
        Ok((payload, prepared))
    }

    pub(crate) fn stage(&self, payload: Payload) -> Result<Handoff<'_>, control::Error> {
        let mut slot = self.slot.lock().expect("chat payload slot poisoned");
        if slot.is_some() {
            return Err(control::Error::Busy);
        }
        *slot = Some(Staged {
            command: payload.command,
            payload: Some(payload),
        });
        Ok(Handoff {
            payloads: Some(self),
        })
    }
}

pub(crate) struct Handoff<'a> {
    payloads: Option<&'a Payloads>,
}

impl Handoff<'_> {
    /// Check whether the adapter took the text and close the slot under the
    /// same lock so a late take cannot consume a refused draft.
    pub(crate) fn finish(mut self) -> bool {
        self.clear().is_some_and(|staged| staged.payload.is_none())
    }

    fn clear(&mut self) -> Option<Staged> {
        self.payloads
            .take()?
            .slot
            .lock()
            .expect("chat payload slot poisoned")
            .take()
    }
}

impl Drop for Handoff<'_> {
    fn drop(&mut self) {
        self.clear();
    }
}

struct Draft {
    scope: Scope,
    target: Target,
    text: Text,
}

/// Local echo and Control receipt state. `Accepted` is a server acknowledgement.
pub struct Attempt {
    payload: Payload,
    outcome: Outcome,
    echo: Option<Id>,
}

impl Attempt {
    pub fn identity(&self) -> ReceiptId {
        ReceiptId {
            context: self.payload.command.context,
            request: self.payload.command.id,
        }
    }

    pub fn payload(&self) -> &Payload {
        &self.payload
    }

    pub fn outcome(&self) -> Outcome {
        self.outcome
    }

    /// Sequence of a correlated authoritative event in this attempt's epoch.
    /// The event may have aged out of the bounded history.
    pub fn echo_sequence(&self) -> Option<Id> {
        self.echo
    }
}

impl fmt::Debug for Attempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Attempt")
            .field("outcome", &self.outcome)
            .finish_non_exhaustive()
    }
}

/// Binds a single peer opt-in to its originating chat and placement.
/// It carries no authority until a fresh membership reports the grant.
pub struct PeerCheck {
    token: Arc<()>,
    scope: Scope,
    peer: Id,
}

/// Chat projection. Call `sync` after processing Control updates or deadlines
/// and before acknowledging chat receipts. Use `reconnect` to keep the
/// projection across epochs of the same Control.
pub struct Chat {
    cursor: Cursor,
    scope: Scope,
    payloads: Payloads,
    // A dense chat feed per epoch, independent of Control's event sequence.
    sequence: u64,
    local: Option<Id>,
    access: Option<Access>,
    peer_check: Option<Arc<()>>,
    last_send: u64,
    drafts: BTreeMap<Id, Draft>,
    attempts: VecDeque<Attempt>,
    accepted: VecDeque<Attempt>,
    // Current-context attempts kept only to verify a late echo after release.
    uncertain: VecDeque<Attempt>,
    history: VecDeque<Message>,
}

impl fmt::Debug for Chat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Chat")
            .field("membership_known", &self.access.is_some())
            .field("drafts", &self.drafts.len())
            .field("attempts", &self.attempts.len())
            .field("accepted_without_echo", &self.accepted.len())
            .field("history", &self.history.len())
            .finish_non_exhaustive()
    }
}

impl Chat {
    pub fn new<T: Transport, A: AudioSource, C: Clock>(
        control: &Control<T, A, C>,
        payloads: Payloads,
    ) -> Self {
        let state = control.snapshot();
        Self {
            cursor: state.cursor(),
            scope: Scope {
                boundary: state.cursor(),
                channel: settled_channel(state.view),
            },
            payloads,
            sequence: 0,
            local: None,
            access: None,
            peer_check: None,
            last_send: 0,
            drafts: BTreeMap::new(),
            attempts: VecDeque::new(),
            accepted: VecDeque::new(),
            uncertain: VecDeque::new(),
            history: VecDeque::new(),
        }
    }

    /// Refresh placement and project exact Control receipts. A Control history
    /// gap invalidates placement evidence even if the current room is unchanged.
    pub fn sync<T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &Control<T, A, C>,
    ) -> Result<Scope, Error> {
        let state = control.snapshot();
        if self.cursor.context != state.context {
            return Err(control::Error::Stale.into());
        }
        let cursor = state.cursor();
        if self.cursor == cursor {
            return Ok(self.scope);
        }
        let changed = match control.next_batch(self.cursor, control::HISTORY) {
            Batch::Resync => true,
            Batch::Delta { changes, .. } => changes
                .iter()
                .any(|change| settled_channel(change.view) != self.scope.channel),
        };
        if changed {
            self.scope = Scope {
                boundary: cursor,
                channel: settled_channel(state.view),
            };
            self.access = None;
        }
        let terminal = control.terminal_receipts(cursor)?;
        for attempt in &mut self.attempts {
            if attempt.outcome == Outcome::Pending {
                let matches = |receipt: &Receipt| receipt.command == attempt.payload.command;
                attempt.outcome = terminal
                    .iter()
                    .find(|receipt| matches(receipt))
                    .copied()
                    .or_else(|| state.view.message.filter(matches))
                    .map_or(Outcome::Uncertain, |receipt| receipt.outcome);
            }
        }
        self.cursor = cursor;
        Ok(self.scope)
    }

    pub fn reconnect<T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &mut Control<T, A, C>,
        context: Context,
        channel: ChannelId,
        keys: &impl KeyPort,
    ) -> Result<Scope, Error> {
        self.sync(control)?;
        control.reconnect(context, channel, keys)?;
        Ok(self.resume(control.snapshot()))
    }

    /// Like [Self::reconnect], with placement and admission owned by the driver.
    /// A failed handoff must leave the previous chat epoch intact.
    pub fn reconnect_driver<B: Backend, D: Clock, A: AudioSource, C: Clock>(
        &mut self,
        control: &mut Control<&RefCell<Driver<B, D>>, A, C>,
        driver: &RefCell<Driver<B, D>>,
        context: Context,
        keys: &impl KeyPort,
    ) -> Result<Scope, Error> {
        self.reconnect_driver_with_members(control, driver, context, keys, None)
            .map(|(scope, _)| scope)
    }

    /// Preserve the chat projection across driver admission. The owner must
    /// publish any returned roster evidence separately from chat permissions.
    pub fn reconnect_driver_with_members<B: Backend, D: Clock, A: AudioSource, C: Clock>(
        &mut self,
        control: &mut Control<&RefCell<Driver<B, D>>, A, C>,
        driver: &RefCell<Driver<B, D>>,
        context: Context,
        keys: &impl KeyPort,
        members: Option<Completed>,
    ) -> Result<(Scope, Option<Admitted>), Error> {
        self.sync(control)?;
        let admitted = Driver::reconnect_with_members(driver, context, keys, control, members)?;
        Ok((self.resume(control.snapshot()), admitted))
    }

    fn resume(&mut self, state: control::Snapshot) -> Scope {
        self.cursor = state.cursor();
        self.scope = Scope {
            boundary: self.cursor,
            channel: settled_channel(state.view),
        };
        self.access = None;
        self.sequence = 0;
        self.last_send = 0;
        self.uncertain.clear();
        self.scope
    }

    /// Replace membership and permission evidence atomically. A full snapshot
    /// can advance across a gap, without restoring any missed messages.
    pub fn replace_membership<T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &Control<T, A, C>,
        scope: Scope,
        sequence: Id,
        membership: Membership<'_>,
    ) -> Result<(), Error> {
        self.check_scope(control, scope)?;
        self.advance(sequence)?;
        self.access = None;
        if membership.peers.len() > MAX_PEERS
            || self.local.is_some_and(|uid| uid != membership.local)
        {
            return Err(Error::InvalidMembership);
        }
        let mut peers = BTreeMap::new();
        for peer in membership.peers {
            if peer.uid == membership.local || peers.insert(peer.uid, *peer).is_some() {
                return Err(Error::InvalidMembership);
            }
        }
        self.local = Some(membership.local);
        self.access = Some(Access {
            membership_sequence: sequence,
            peers,
            send_server: membership.send_server,
            send_channel: membership.send_channel,
        });
        Ok(())
    }

    /// Mark evidence unknown immediately on a reported feed loss. Recovery
    /// requires a full membership snapshot newer than this watermark.
    pub fn invalidate_membership<T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &Control<T, A, C>,
        scope: Scope,
        sequence: Id,
    ) -> Result<(), Error> {
        self.check_scope(control, scope)?;
        self.advance(sequence)?;
        self.access = None;
        Ok(())
    }

    /// Sample a selection after synchronizing with Control. A pending move
    /// leaves placement unsettled even if Control has seen a new room ID.
    /// A local peer or a peer absent from known membership is a wrong target.
    pub fn text_destination<T: Transport, A: AudioSource, C: Clock>(
        &self,
        control: &Control<T, A, C>,
        scope: Scope,
        target: Target,
    ) -> Result<TextDestination, Error> {
        if self.cursor != control.snapshot().cursor() || self.scope != scope {
            return Err(control::Error::Stale.into());
        }
        let actual_channel = scope.channel.ok_or(control::Error::NotReady)?;
        if matches!(target, Target::Peer(uid) if self.local == Some(uid)) {
            return Err(control::Error::WrongTarget.into());
        }
        let access = match self.access.as_ref() {
            _ if matches!(target, Target::Channel(room) if room != actual_channel) => {
                TextAccess::MembershipRequired
            }
            None => TextAccess::Unknown,
            Some(access) => match access.require_send(target) {
                Ok(()) => TextAccess::Allowed,
                Err(Error::Control(control::Error::Denied | control::Error::Unsupported)) => {
                    TextAccess::Denied
                }
                Err(Error::Control(control::Error::Unverified)) => TextAccess::Unknown,
                Err(error) => return Err(error),
            },
        };
        Ok(TextDestination {
            target,
            actual_channel,
            access,
        })
    }

    /// Read channel send authority from the last synchronized placement and
    /// membership. Call sync first and refresh after every membership change.
    pub fn can_send_channel(&self, scope: Scope) -> bool {
        self.scope == scope
            && scope.channel.is_some()
            && self
                .access
                .as_ref()
                .is_some_and(|access| require_permission(access.send_channel).is_ok())
    }

    /// Call after subscribing to revocations. Forget the old permission so
    /// the next send needs a fresh snapshot. Supersede any previous opt-in.
    pub fn begin_peer_check(&mut self, peer: Id) -> PeerCheck {
        if let Some(entry) = self.access.as_mut().and_then(|a| a.peers.get_mut(&peer)) {
            entry.send_private = Capability::Unknown;
        }
        let token = Arc::new(());
        self.peer_check = Some(token.clone());
        PeerCheck {
            token,
            scope: self.scope,
            peer,
        }
    }

    /// Call sync first. A check from a different owner or placement is stale.
    pub fn can_send_peer(&self, check: &PeerCheck, peer: Id) -> bool {
        self.scope == check.scope
            && self.scope.channel.is_some()
            && peer == check.peer
            && self
                .peer_check
                .as_ref()
                .is_some_and(|token| Arc::ptr_eq(token, &check.token))
            && self
                .access
                .as_ref()
                .is_some_and(|access| access.require_peer_send(peer).is_ok())
    }

    /// Create a single-use draft with immutable text and target. The caller can
    /// read or discard a stale draft and must select a fresh scope to compose again.
    pub fn draft<T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &Control<T, A, C>,
        scope: Scope,
        target: Target,
        text: &str,
    ) -> Result<Id, Error> {
        let channel = self.check_scope(control, scope)?;
        if matches!(target, Target::Channel(room) if room != channel)
            || matches!(target, Target::Peer(uid) if self.local == Some(uid))
        {
            return Err(control::Error::WrongTarget.into());
        }
        if self.drafts.len() == MAX_DRAFTS {
            return Err(control::Error::Busy.into());
        }
        let text = Text::new(text)?;
        static LAST_DRAFT: AtomicU64 = AtomicU64::new(0);
        let previous = LAST_DRAFT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .map_err(|_| control::Error::Busy)?;
        let handle = Id::new(previous + 1).expect("allocated a nonzero draft handle");
        self.drafts.insert(
            handle,
            Draft {
                scope,
                target,
                text,
            },
        );
        Ok(handle)
    }

    pub fn draft_text(&self, handle: Id) -> Option<&str> {
        self.drafts.get(&handle).map(|draft| draft.text.0.as_ref())
    }

    pub fn discard_draft(&mut self, handle: Id) -> bool {
        self.drafts.remove(&handle).is_some()
    }

    pub fn send<T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &mut Control<T, A, C>,
        handle: Id,
        request: RequestId,
    ) -> Result<ReceiptId, Error> {
        // A due move can invalidate placement before Control calls enqueue.
        self.sync(control)?;
        control.tick();
        let scope = self.sync(control)?;
        let draft = self
            .drafts
            .get(&handle)
            .ok_or(control::Error::WrongTarget)?;
        if draft.scope != scope {
            return Err(control::Error::Stale.into());
        }
        if request.get() <= self.last_send {
            return Err(control::Error::Duplicate.into());
        }
        if self.attempts.len() == MAX_ATTEMPTS {
            return Err(control::Error::Busy.into());
        }
        let access = self.access.as_ref().ok_or(control::Error::Unverified)?;
        access.require_send(draft.target)?;
        let command = Command {
            schema: control::SCHEMA,
            context: self.cursor.context,
            id: request,
            intent: Intent::Send {
                target: draft.target,
                draft: handle,
            },
        };
        let text = draft.text.clone();
        let (result, taken) = control.submit_chat(
            &self.payloads,
            Payload {
                command,
                text: text.clone(),
            },
        );
        if let Err(error) = result {
            if !taken {
                self.sync(control)?;
                return Err(error.into());
            }
        }
        let outcome = if result.is_ok() {
            Outcome::Pending
        } else {
            Outcome::Uncertain
        };
        self.last_send = request.get();
        self.drafts.remove(&handle);
        self.attempts.push_back(Attempt {
            payload: Payload { command, text },
            outcome,
            echo: None,
        });
        self.sync(control)?;
        result.map_err(|_| Error::HandoffUncertain)?;
        Ok(ReceiptId {
            context: command.context,
            request,
        })
    }

    pub fn attempts(&self) -> impl Iterator<Item = &Attempt> {
        self.attempts.iter()
    }

    /// Local copies of accepted sends after receipt release, bounded separately
    /// to MAX_HISTORY entries. These have no server sequence or delivery proof.
    /// An exact echo moves the text into history. Never resend these entries.
    pub fn accepted_without_echo(&self) -> impl Iterator<Item = &Attempt> {
        self.accepted.iter()
    }

    /// Release a terminal receipt after the consumer has handled its outcome.
    pub fn acknowledge_attempt<T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &mut Control<T, A, C>,
        id: ReceiptId,
    ) -> Result<(), Error> {
        self.sync(control)?;
        let index = self
            .attempts
            .iter()
            .position(|attempt| attempt.identity() == id)
            .ok_or(control::Error::WrongTarget)?;
        let attempt = &self.attempts[index];
        if attempt.outcome == Outcome::Pending {
            return Err(control::Error::Busy.into());
        }
        if control
            .terminal_receipts(self.cursor)?
            .iter()
            .any(|receipt| receipt.command == attempt.payload.command)
        {
            control.acknowledge_receipt(id)?;
        }
        let attempt = self.attempts.remove(index).expect("retained attempt");
        if attempt.echo.is_some() {
            return Ok(());
        }
        let retained = match attempt.outcome {
            Outcome::Accepted => &mut self.accepted,
            Outcome::Uncertain if id.context == self.cursor.context => &mut self.uncertain,
            _ => return Ok(()),
        };
        if retained.len() == MAX_HISTORY {
            retained.pop_front();
        }
        retained.push_back(attempt);
        Ok(())
    }

    pub fn history(&self) -> impl Iterator<Item = &Message> {
        self.history.iter()
    }

    pub fn receive<T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &Control<T, A, C>,
        scope: Scope,
        sequence: Id,
        incoming: Incoming<'_>,
    ) -> Result<(), Error> {
        let channel = self.begin_receive(control, scope, sequence)?;
        self.project_incoming(scope, channel, sequence, incoming)
    }

    fn begin_receive<T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &Control<T, A, C>,
        scope: Scope,
        sequence: Id,
    ) -> Result<ChannelId, Error> {
        let channel = self.check_scope(control, scope)?;
        if !self.advance(sequence)? {
            self.access = None;
            return Err(Error::Gap);
        }
        Ok(channel)
    }

    fn project_incoming(
        &mut self,
        scope: Scope,
        channel: ChannelId,
        sequence: Id,
        incoming: Incoming<'_>,
    ) -> Result<(), Error> {
        let access = self.access.as_ref().ok_or(control::Error::Unverified)?;
        let local = self.local.expect("known membership has a local UID");
        let conversation = access.conversation(channel, local, &incoming)?;
        let text = Text::new(incoming.text)?;
        let echo = self.correlate_echo(&incoming, local, conversation, &text, sequence)?;
        if self.history.len() == MAX_HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(Message {
            scope,
            sequence,
            sender: incoming.sender,
            conversation,
            echo,
            text,
        });
        Ok(())
    }

    fn correlate_echo(
        &mut self,
        incoming: &Incoming<'_>,
        local: Id,
        conversation: Target,
        text: &Text,
        sequence: Id,
    ) -> Result<Option<ReceiptId>, Error> {
        let Some(id) = incoming.echo else {
            return Ok(None);
        };
        if incoming.sender != local || id.context != self.cursor.context {
            return Err(control::Error::WrongTarget.into());
        }
        let Some(attempt) = self
            .attempts
            .iter_mut()
            .chain(self.accepted.iter_mut())
            .chain(self.uncertain.iter_mut())
            .find(|attempt| attempt.identity() == id)
        else {
            if self.history.iter().any(|message| message.echo == Some(id)) {
                return Err(control::Error::Duplicate.into());
            }
            // An evicted or unknown attempt cannot prove the target or text.
            return Err(control::Error::Unverified.into());
        };
        let intent = attempt.payload.command.intent;
        if !matches!(intent, Intent::Send { target, .. } if target == conversation)
            || attempt.payload.text != *text
            || attempt.outcome == Outcome::Denied
        {
            return Err(control::Error::WrongTarget.into());
        }
        if attempt.echo.is_some() {
            return Err(control::Error::Duplicate.into());
        }
        attempt.echo = Some(sequence);
        self.accepted.retain(|entry| entry.identity() != id);
        self.uncertain.retain(|entry| entry.identity() != id);
        Ok(Some(id))
    }

    fn check_scope<T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &Control<T, A, C>,
        scope: Scope,
    ) -> Result<ChannelId, Error> {
        if self.sync(control)? != scope {
            return Err(control::Error::Stale.into());
        }
        scope.channel.ok_or(control::Error::NotReady.into())
    }

    fn advance(&mut self, sequence: Id) -> Result<bool, Error> {
        if sequence.get() <= self.sequence {
            return Err(control::Error::Duplicate.into());
        }
        let consecutive = sequence.get() - self.sequence == 1;
        self.sequence = sequence.get();
        Ok(consecutive)
    }
}

impl Access {
    fn require_send(&self, target: Target) -> Result<(), Error> {
        match target {
            Target::Server => require_permission(self.send_server),
            Target::Channel(_) => require_permission(self.send_channel),
            Target::Peer(uid) => self.require_peer_send(uid),
        }
    }

    fn require_peer_send(&self, uid: Id) -> Result<(), Error> {
        let peer = self.peers.get(&uid).ok_or(control::Error::WrongTarget)?;
        require_permission(peer.send_private)
    }

    fn conversation(
        &self,
        channel: ChannelId,
        local: Id,
        incoming: &Incoming<'_>,
    ) -> Result<Target, Error> {
        let author = self.peers.get(&incoming.sender);
        let is_local = incoming.sender == local;
        let target = match incoming.recipient {
            Target::Server if is_local || author.is_some() => Target::Server,
            Target::Channel(room)
                if room == channel
                    && (is_local || author.is_some_and(|peer| peer.channel == Some(room))) =>
            {
                Target::Channel(room)
            }
            Target::Peer(uid) if is_local && self.peers.contains_key(&uid) => Target::Peer(uid),
            Target::Peer(uid) if uid == local && author.is_some() => Target::Peer(incoming.sender),
            _ => return Err(control::Error::WrongTarget.into()),
        };
        Ok(target)
    }
}

fn settled_channel(view: View) -> Option<ChannelId> {
    if view.phase == Phase::Ready
        && !view
            .movement
            .is_some_and(|receipt| receipt.outcome == Outcome::Pending)
    {
        return view.channel;
    }
    None
}

fn require_permission(permission: Capability) -> Result<(), Error> {
    let error = match permission {
        Capability::Unknown => control::Error::Unverified,
        Capability::Denied(..) => control::Error::Denied,
        Capability::Unsupported(..) => control::Error::Unsupported,
        Capability::Available(_) => return Ok(()),
    };
    Err(error.into())
}
