//! Offline control boundary. All calls are serialized by one owner.
//! The transport and device ports run outside a real-time callback.
use crate::chat::{Payload, Payloads};
use crate::files::ApprovedTransfer;
use crate::ports::{Admission, AudioSource, Clock, KeyPort, Transport};
use crate::roster::DisplayName;
use crate::transport::KeyRequest;
use crate::{ChannelId, Event, RequestId, Session, Share};
use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroU64 as Id;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(test)]
mod tests;

#[cfg(any(test, feature = "fixtures"))]
use crate::ports::mock::{FakeClock, MockAudio, MockTransport};

pub const SCHEMA: u32 = 5;
pub const HISTORY: usize = 64;
/// Pending writes and source choices reserve capacity until their receipts are acknowledged.
pub const RECEIPT_CAPACITY: usize = 64;
pub const ACK_TIMEOUT_MS: u64 = 5_000;

/// Obtain this token from the snapshot that prompted the capture action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureGeneration {
    context: Context,
    channel: Option<ChannelId>,
    revision: u64,
}

/// A device registration's token. Capture and transmission must use the
/// original token even after a new registration in the same context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioCapture {
    context: Context,
    generation: u64,
}

// Only uniqueness is shared across owners. Never wrap and reissue an old value.
fn next_generation(last: &AtomicU64) -> Result<u64, Error> {
    last.try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
        value.checked_add(1)
    })
    .map(|previous| previous + 1)
    .map_err(|_| Error::Busy)
}

impl AudioCapture {
    fn allocate(context: Context) -> Result<Self, Error> {
        static LAST: AtomicU64 = AtomicU64::new(0);
        Ok(Self {
            context,
            generation: next_generation(&LAST)?,
        })
    }
}

/// A candidate until admitted by `Control`. Copy the full snapshot context
/// when creating commands or registering callbacks. Never retag delayed work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Context {
    pub server: Id,
    pub identity: Id,
    pub epoch: Id,
    instance: u64,
}

impl Context {
    /// Describe the synchronized candidate for `Control::ready` or `Control::reconnect`.
    pub const fn new(server: Id, identity: Id, epoch: Id) -> Self {
        Self {
            server,
            identity,
            epoch,
            instance: 0,
        }
    }
}

impl KeyRequest {
    fn admit(
        self,
        previous: Option<Context>,
        channel: ChannelId,
        keys: &impl KeyPort,
        transport: &mut impl Transport,
    ) -> Result<(Context, InitialTree), Error> {
        static LAST: AtomicU64 = AtomicU64::new(0);
        // The caller may have copied a previous snapshot, even from another owner.
        let context = self.context;
        let candidate = Context::new(context.server, context.identity, context.epoch);
        let result = if self.token.is_some() {
            keys.unlock_for_connection(&self)
        } else {
            keys.unlock_for_attempt(candidate)
        }
        .and_then(|handle| {
            let instance = next_generation(&LAST)?;
            let issued = Context {
                instance,
                ..candidate
            };
            let mut initial = InitialTree::default();
            transport.bind_scope(Admission {
                previous,
                channel,
                issued,
                token: self.token,
                initial: &mut initial,
                handle,
            })?;
            Ok((issued, initial))
        });
        result.map_err(|error| {
            transport.disconnect(candidate);
            if transport.terminal_failure(candidate) {
                Error::Closed
            } else {
                error
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Server,
    Channel(ChannelId),
    Peer(Id), // An opaque reference to a stable UID, never a client slot.
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Upload,
    Download,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Move(ChannelId),
    Send {
        target: Target,
        draft: Id,
    },
    /// Legacy single-slot transfer. No direction is implied.
    Transfer {
        channel: ChannelId,
        file: Id,
    },
    Abort(RequestId),
    Press(CaptureGeneration),
    Release,
    Mute,
    Deafen(bool),
    ChooseSource(CaptureGeneration),
    StopShare,
    /// Admission negotiates a data path. Acceptance alone never confirms publication.
    NegotiateTransfer {
        channel: ChannelId,
        file: Id,
        direction: Direction,
        /// Exact approved upload length or expected download length in bytes.
        bytes: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    pub schema: u32,
    pub context: Context,
    pub id: RequestId,
    pub intent: Intent,
}

/// These discriminants are the versioned public reason codes. No raw host strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Error {
    Schema = 1,
    Stale = 2,
    Closed = 3,
    Duplicate = 4,
    WrongTarget = 5,
    Busy = 6,
    Denied = 7,
    Unsupported = 8,
    Unverified = 9,
    MicDenied = 10,
    KeyUnavailable = 11,
    InvalidTree = 12,
    NotReady = 13,
}
impl Error {
    pub fn retryable(self) -> bool {
        matches!(self, Self::Busy | Self::NotReady)
    }
}

/// Stable denial codes for a supported feature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum DenialReason {
    InsufficientTalkPower = 1,
    PermissionMissing = 2,
}

/// Stable, request-specific reasons supplied by the server for a denied move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum MoveDenial {
    Full = 1,
    PasswordRequired = 2,
    PasswordRejected = 3,
    PermissionMissing = 4,
    Unspecified = 5,
}

/// Conditions for submitting a new move at the user's request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum MoveRetry {
    WhenSpaceAvailable = 1,
    WithPassword = 2,
    AfterPermissionChange = 3,
    Unknown = 4,
}

impl MoveDenial {
    pub fn retry(self) -> MoveRetry {
        match self {
            Self::Full => MoveRetry::WhenSpaceAvailable,
            Self::PasswordRequired | Self::PasswordRejected => MoveRetry::WithPassword,
            Self::PermissionMissing => MoveRetry::AfterPermissionChange,
            Self::Unspecified => MoveRetry::Unknown,
        }
    }
}

/// Stable codes for an unavailable feature path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum UnsupportedReason {
    ServerFeatureUnavailable = 1,
    IncompatibleCodec = 2,
}

/// Source of the determination for this feature in the current scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Evidence {
    Synthetic = 1,
    ServerPermissions = 2,
    Negotiation = 3,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Capability {
    #[default]
    Unknown,
    Available(Evidence),
    Denied(DenialReason, Evidence),
    Unsupported(UnsupportedReason, Evidence),
}
impl Capability {
    fn is_available(self) -> bool {
        matches!(self, Self::Available(_))
    }

    fn same_availability_as(self, other: Self) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }

    fn require(self) -> Result<(), Error> {
        match self {
            Self::Unknown => Err(Error::Unverified),
            Self::Denied(..) => Err(Error::Denied),
            Self::Unsupported(..) => Err(Error::Unsupported),
            Self::Available(_) => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Permissions {
    pub talk: Capability,
    pub broadcast: Capability,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    pub id: ChannelId,
    pub parent: Option<ChannelId>,
    pub locked: bool,
    /// None means unknown or hidden. Some(0) means confirmed empty.
    pub visible: Option<u32>,
}

/// Empty for ports that synchronize placement alone.
#[derive(Default)]
pub(crate) struct InitialTree {
    pub sequence: u64,
    pub rooms: Vec<Room>,
    pub names: BTreeMap<ChannelId, DisplayName>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Update {
    Placement(ChannelId),
    Permissions(ChannelId, Permissions),
    MicPermission(bool),
    /// Legacy acknowledgement with no request-specific reason.
    Ack(RequestId, bool),
    /// Authoritative placement bundled with a positive ACK for a move request.
    MoveConfirmed(RequestId, ChannelId),
    /// Legacy callback. True requires both picker consent and negotiated media startup.
    /// False gives no reason.
    BroadcastResult(RequestId, bool),
    Interrupted,
    Lost,
    MoveDenied(RequestId, MoveDenial),
    BroadcastCompleted(RequestId, BroadcastOutcome),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    Accepted,
    Denied,
    Uncertain,
    /// Local transfer cleanup completed. Server completion and rollback remain unverified.
    Aborted,
    MoveDenied(MoveDenial),
    Broadcast(BroadcastOutcome),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum BroadcastOutcome {
    /// Both picker consent and negotiated media startup were confirmed.
    Started = 1,
    Canceled = 2,
    Failed = 3,
    /// A legacy callback said startup did not complete.
    Unconfirmed = 4,
    /// The source choice was invalidated before startup completed.
    Interrupted = 5,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub command: Command,
    pub outcome: Outcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReceiptId {
    pub context: Context,
    pub request: RequestId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BroadcastReceipt {
    pub identity: ReceiptId,
    pub outcome: BroadcastOutcome,
}

impl Receipt {
    pub fn identity(self) -> ReceiptId {
        ReceiptId {
            context: self.command.context,
            request: self.command.id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Ready,
    Reconnecting,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub phase: Phase,
    pub channel: Option<ChannelId>,
    pub permissions: Permissions,
    pub mic_allowed: bool,
    pub microphone_open: bool,
    pub deafened: bool,
    pub share: Share,
    pub capture_generation: CaptureGeneration,
    pub movement: Option<Receipt>,
    pub message: Option<Receipt>,
    /// Latest negotiation change. Files tracks all active transfers by receipt.
    pub transfer: Option<Receipt>,
    /// Latest reported broadcast outcome, independent of current capture state.
    pub broadcast_result: Option<BroadcastReceipt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub schema: u32,
    pub context: Context,
    pub revision: u64,
    pub view: View,
    pub tree_revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub schema: u32,
    pub context: Context,
    pub revision: u64,
}
impl Snapshot {
    pub fn cursor(self) -> Cursor {
        Cursor {
            schema: self.schema,
            context: self.context,
            revision: self.revision,
        }
    }
}

/// A change replaces the small control view atomically. The tree is fetched by revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    pub view: View,
    pub tree_revision: u64,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Batch {
    Delta {
        from: Cursor,
        to: Cursor,
        changes: Vec<Change>,
    },
    Resync,
}

/// Initial admission failed. The caller still owns the transport, including
/// any failure event or asynchronous disconnect it needs to drive.
pub struct ReadyError<T> {
    pub error: Error,
    pub transport: T,
}

// Transport handles may contain private endpoint or identity information.
impl<T> std::fmt::Debug for ReadyError<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadyError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

pub struct Control<T: Transport, A: AudioSource, C: Clock> {
    state: Snapshot,
    highest_attempted_epoch: Id,
    room: Session,
    history: VecDeque<Change>,
    terminal: Vec<Receipt>,
    pending_choice: Option<Command>,
    tree: Vec<Room>,
    names: BTreeMap<ChannelId, DisplayName>,
    last_id: u64,
    sequence: u64,
    message_deadline: Option<u64>,
    // Admission order is also deadline order under the monotonic clock.
    transfers: VecDeque<(Receipt, u64)>,
    move_deadline: Option<u64>,
    move_acknowledged: bool,
    transport: T,
    audio: A,
    active_audio: Option<AudioCapture>,
    clock: C,
}

#[derive(Clone, Copy)]
enum Write {
    Move,
    Message,
    Transfer(usize),
}

impl<T: Transport, A: AudioSource, C: Clock> Control<T, A, C> {
    /// Take ownership of synchronized transport at a confirmed placement.
    /// Scoped transports bind callbacks before the first snapshot is available.
    /// On rejection inspect [`ReadyError::error`] and recover [`ReadyError::transport`].
    /// A failed preflight leaves an unrelated or mismatched attempt untouched.
    pub fn ready(
        context: Context,
        channel: ChannelId,
        keys: &impl KeyPort,
        mut transport: T,
        mut audio: A,
        clock: C,
    ) -> Result<Self, ReadyError<T>> {
        audio.stop_playback();
        audio.stop_and_purge();
        let mut request = KeyRequest::new(context);
        let admission = transport
            .check_attempt(None, &mut request, channel)
            .and_then(|()| request.admit(None, channel, keys, &mut transport));
        let (context, initial) = match admission {
            Ok(issued) => issued,
            Err(error) => return Err(ReadyError { error, transport }),
        };
        let mut room = Session::default();
        room.apply(context.epoch.get(), Event::Ready(channel));
        let view = View {
            phase: Phase::Ready,
            channel: Some(channel),
            permissions: Permissions::default(),
            mic_allowed: false,
            microphone_open: false,
            deafened: false,
            share: Share::Off,
            capture_generation: CaptureGeneration {
                context,
                channel: Some(channel),
                revision: 1,
            },
            movement: None,
            message: None,
            transfer: None,
            broadcast_result: None,
        };
        Ok(Self {
            state: Snapshot {
                schema: SCHEMA,
                context,
                revision: 1,
                view,
                tree_revision: u64::from(!initial.rooms.is_empty()),
            },
            highest_attempted_epoch: context.epoch,
            room,
            history: VecDeque::with_capacity(HISTORY),
            terminal: Vec::with_capacity(RECEIPT_CAPACITY),
            pending_choice: None,
            tree: initial.rooms,
            names: initial.names,
            last_id: 0,
            sequence: initial.sequence,
            message_deadline: None,
            transfers: VecDeque::new(),
            move_deadline: None,
            move_acknowledged: false,
            transport,
            audio,
            active_audio: None,
            clock,
        })
    }

    pub fn snapshot(&self) -> Snapshot {
        self.state
    }

    /// Validate the original capture token and source liveness at transmission.
    pub fn can_transmit_audio(&self, capture: AudioCapture) -> bool {
        self.active_audio == Some(capture)
            && self.state.view.microphone_open
            && self.audio.capture_is_live()
    }

    /// Also verify that the endpoint belongs to this Control's audio source.
    pub fn can_transmit_audio_from(
        &self,
        capture: AudioCapture,
        owns_capture: impl FnOnce(&A) -> bool,
    ) -> bool {
        self.can_transmit_audio(capture) && owns_capture(&self.audio)
    }

    /// Replace the receive route only for the current, confirmed room.
    pub fn start_playback(&mut self, cursor: Cursor) -> Result<A::Route, Error>
    where
        A: crate::ports::DuplexAudio,
    {
        self.check_context(cursor.context)?;
        self.tick();
        self.check_context(cursor.context)?;
        if cursor != self.state.cursor() {
            return Err(Error::Stale);
        }
        if self.state.view.channel.is_none() {
            return Err(Error::NotReady);
        }
        if self.state.view.deafened {
            return Err(Error::Denied);
        }
        Ok(self.audio.start_playback())
    }

    pub fn tree(&self, cursor: Cursor) -> Result<&[Room], Error> {
        if cursor != self.state.cursor() {
            return Err(Error::Stale);
        }
        Ok(&self.tree)
    }

    /// Names are available only for the current confirmed, named tree.
    pub fn room_name(&self, cursor: Cursor, channel: ChannelId) -> Result<Option<&str>, Error> {
        self.tree(cursor)?;
        Ok(self.names.get(&channel).map(DisplayName::as_str))
    }

    /// Recover terminal outcomes at the current snapshot, including earlier epochs.
    pub fn terminal_receipts(&self, cursor: Cursor) -> Result<&[Receipt], Error> {
        if cursor != self.state.cursor() {
            return Err(Error::Stale);
        }
        Ok(&self.terminal)
    }

    /// The session's single consumer acknowledges an outcome after handling it.
    pub fn acknowledge_receipt(&mut self, identity: ReceiptId) -> Result<(), Error> {
        let index = self
            .terminal
            .iter()
            .position(|receipt| receipt.identity() == identity)
            .ok_or(Error::WrongTarget)?;
        self.terminal.remove(index);
        self.publish();
        Ok(())
    }

    /// Each synchronized list is parent-first. Reject invalid lists atomically.
    pub fn replace_tree(
        &mut self,
        context: Context,
        sequence: u64,
        rooms: &[Room],
    ) -> Result<(), Error> {
        self.check_event(context, sequence)?;
        self.tick();
        self.check_context(context)?;
        if rooms.len() > 4096 {
            return Err(Error::InvalidTree);
        }
        let mut known = std::collections::BTreeSet::new();
        for row in rooms {
            if row.parent.is_some_and(|p| !known.contains(&p)) || !known.insert(row.id) {
                return Err(Error::InvalidTree);
            }
        }
        if rooms != self.tree || !self.names.is_empty() {
            self.tree = rooms.to_vec();
            self.names.clear();
            self.state.tree_revision += 1;
            self.publish();
        }
        Ok(())
    }

    pub fn next_batch(&self, after: Cursor, limit: usize) -> Batch {
        let now = self.state.cursor();
        if after.schema != SCHEMA
            || after.context != now.context
            || limit == 0
            || after.revision > now.revision
            || now.revision - after.revision > self.history.len() as u64
        {
            return Batch::Resync;
        }
        let skip = self.history.len() - (now.revision - after.revision) as usize;
        let changes: Vec<_> = self
            .history
            .iter()
            .skip(skip)
            .take(limit.min(HISTORY))
            .copied()
            .collect();
        let to = Cursor {
            revision: after.revision + changes.len() as u64,
            ..now
        };
        Batch::Delta {
            from: after,
            to,
            changes,
        }
    }

    fn publish(&mut self) {
        self.state.revision += 1;
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(Change {
            view: self.state.view,
            tree_revision: self.state.tree_revision,
        });
    }

    /// Invalidate the cursor for the file result journal, like terminal receipts.
    pub(crate) fn publish_file_results(&mut self) {
        self.publish();
    }

    fn publish_view(&mut self, before: View) {
        let after = self.state.view;
        let Permissions { talk, broadcast } = before.permissions;
        if !talk.same_availability_as(after.permissions.talk)
            || !broadcast.same_availability_as(after.permissions.broadcast)
            || before.mic_allowed != after.mic_allowed
            || before.deafened != after.deafened
            || is_pending(before.movement) != is_pending(after.movement)
            || before.share != after.share
        {
            self.invalidate_capture();
        }
        if self.state.view != before {
            self.publish();
        }
    }

    fn apply(&mut self, event: Event) {
        let room = self.room.apply(self.state.context.epoch.get(), event);
        let view = &mut self.state.view;
        view.channel = room.channel;
        view.microphone_open = room.microphone_open;
        view.share = room.share;
        // Callbacks retire the choice before applying the result to the room.
        if self.pending_choice.is_some() && room.share == Share::Off {
            self.finish_broadcast(BroadcastOutcome::Interrupted);
        }
        if matches!(
            event,
            Event::Ready(_)
                | Event::Disconnected
                | Event::RequestMove(..)
                | Event::ServerMoved(_)
                | Event::Mute
                | Event::StopShare
                | Event::Interrupted
                | Event::BroadcastResult(_, false)
        ) {
            self.invalidate_capture();
        }
        if !room.microphone_open && self.active_audio.is_some() {
            self.stop_audio();
        }
    }

    fn stop_audio(&mut self) {
        self.active_audio = None;
        self.audio.stop_and_purge();
    }

    fn invalidate_capture(&mut self) {
        self.state.view.capture_generation = CaptureGeneration {
            context: self.state.context,
            channel: self.state.view.channel,
            revision: self.state.revision + 1,
        };
    }

    fn check_context(&self, context: Context) -> Result<(), Error> {
        if self.state.view.phase == Phase::Closed {
            return Err(Error::Closed);
        }
        if context != self.state.context {
            return Err(Error::Stale);
        }
        if self.state.view.phase != Phase::Ready {
            return Err(Error::NotReady);
        }
        Ok(())
    }

    fn check_event(&mut self, context: Context, sequence: u64) -> Result<(), Error> {
        self.check_context(context)?;
        if sequence <= self.sequence {
            return Err(Error::Duplicate);
        }
        // A rejected result must never become valid when a later request is admitted.
        self.sequence = sequence;
        Ok(())
    }

    /// An Ok result admits a command. Only a matching event confirms a write or startup.
    pub fn submit(&mut self, command: Command) -> Result<(), Error> {
        self.submit_with(command, |transport, _| transport.enqueue(command))
    }

    pub(crate) fn submit_chat(
        &mut self,
        payloads: &Payloads,
        payload: Payload,
    ) -> (Result<(), Error>, bool) {
        let command = payload.command();
        let mut taken = false;
        let mut retire_request = false;
        let result = self.submit_with(command, |transport, _| {
            let handoff = payloads.stage(payload)?;
            let result = transport.enqueue(command);
            taken = handoff.finish();
            retire_request = taken || result.is_ok();
            if result.is_ok() && !taken {
                transport.cancel(command.context, command.id);
                return Err(Error::Unverified);
            }
            result
        });
        // An adapter that took text or reported acceptance can still emit a
        // delayed ACK. Keep that request ID unavailable to every write kind.
        if retire_request {
            self.last_id = self.last_id.max(command.id.get());
        }
        (result, taken)
    }

    pub(crate) fn submit_transfer(
        &mut self,
        approved: ApprovedTransfer,
        offer_cursor: Cursor,
    ) -> Result<(), Error> {
        self.submit_with(approved.command(), |transport, cursor| {
            // Every timeout publishes a revision after its cancellation callback.
            // Reject consent invalidated even by the final admission tick.
            if cursor != offer_cursor {
                return Err(Error::Stale);
            }
            transport.enqueue_transfer(approved)
        })
    }

    fn submit_with(
        &mut self,
        command: Command,
        enqueue: impl FnOnce(&mut T, Cursor) -> Result<(), Error>,
    ) -> Result<(), Error> {
        use Intent::*;
        if command.schema != SCHEMA {
            return Err(Error::Schema);
        }
        self.check_context(command.context)?;
        let id = command.id;
        let safety = matches!(command.intent, Mute | Release | StopShare | Deafen(true));
        if !safety {
            if id.get() <= self.last_id {
                return Err(Error::Duplicate);
            }
            let view = self.state.view;
            if matches!(command.intent, Move(channel) if Some(channel) != view.channel)
                && !is_pending(view.movement)
            {
                // Silence the device before due work can call transport.
                self.stop_audio();
            }
            self.tick();
            self.check_context(command.context)?;
        }
        let before = self.state.view;
        if let Press(generation) | ChooseSource(generation) = command.intent {
            if generation != before.capture_generation {
                return Err(Error::Stale);
            }
        }
        let pending = Receipt {
            command,
            outcome: Outcome::Pending,
        };
        match command.intent {
            Move(channel) => {
                if Some(channel) == before.channel {
                    return Err(Error::WrongTarget);
                }
                if is_pending(before.movement) {
                    return Err(Error::Busy);
                }
                self.apply(Event::Interrupted);
                self.enqueue_write(enqueue, before)?;
                // A pending move revokes room playback before cancellation
                // callbacks or the caller can render the old route again.
                self.audio.stop_playback();
                self.cancel_channel_writes();
                self.move_deadline = Some(self.ack_deadline());
                self.move_acknowledged = false;
                self.state.view.movement = Some(pending);
                self.apply(Event::RequestMove(id, channel));
            }
            Send { target, .. } => {
                if let Target::Channel(channel) = target {
                    self.check_channel(channel)?;
                }
                if is_pending(before.message) {
                    return Err(Error::Busy);
                }
                self.enqueue_write(enqueue, before)?;
                self.message_deadline = Some(self.ack_deadline());
                self.state.view.message = Some(pending);
            }
            Transfer { channel, .. } | NegotiateTransfer { channel, .. } => {
                self.check_channel(channel)?;
                if let Some((first, _)) = self.transfers.front() {
                    if matches!(first.command.intent, Transfer { .. })
                        || matches!(command.intent, Transfer { .. })
                    {
                        return Err(Error::Busy);
                    }
                }
                self.enqueue_write(enqueue, before)?;
                self.transfers.push_back((pending, self.ack_deadline()));
                self.state.view.transfer = Some(pending);
            }
            Abort(request) => {
                let write = self.pending_transfer(request).ok_or(Error::WrongTarget)?;
                self.cancel_write(write, Outcome::Aborted);
            }
            Press(_) => {
                if is_pending(before.movement) || before.deafened {
                    return Err(Error::NotReady);
                }
                if !before.mic_allowed {
                    return Err(Error::MicDenied);
                }
                before.permissions.talk.require()?;
                if !before.microphone_open {
                    let capture = AudioCapture::allocate(command.context)?;
                    if let Err(error) = self.audio.start(capture) {
                        self.stop_audio();
                        self.apply(Event::Mute);
                        self.publish_view(before);
                        return Err(error);
                    }
                    self.active_audio = Some(capture);
                    self.apply(Event::OpenMicrophone);
                }
            }
            Mute | Release => self.apply(Event::Mute),
            Deafen(on) => {
                self.state.view.deafened = on;
                if on {
                    self.audio.stop_playback();
                    self.apply(Event::Mute);
                }
            }
            ChooseSource(_) => {
                if is_pending(before.movement) || before.share != Share::Off {
                    return Err(Error::Busy);
                }
                before.permissions.broadcast.require()?;
                self.require_receipt_space()?;
                self.apply(Event::ChooseSource(id));
                debug_assert_eq!(self.state.view.share, Share::Choosing(id));
                self.pending_choice = Some(command);
            }
            StopShare => self.apply(Event::StopShare),
        }
        self.last_id = self.last_id.max(id.get());
        self.publish_view(before);
        Ok(())
    }

    fn require_receipt_space(&self) -> Result<(), Error> {
        let view = self.state.view;
        let pending = [view.movement, view.message]
            .into_iter()
            .filter(|receipt| is_pending(*receipt))
            .count()
            + self.transfers.len()
            + usize::from(self.pending_choice.is_some());
        if self.terminal.len() + pending >= RECEIPT_CAPACITY {
            return Err(Error::Busy);
        }
        Ok(())
    }

    fn enqueue_write(
        &mut self,
        enqueue: impl FnOnce(&mut T, Cursor) -> Result<(), Error>,
        before: View,
    ) -> Result<(), Error> {
        self.require_receipt_space()
            .and_then(|()| enqueue(&mut self.transport, self.state.cursor()))
            .inspect_err(|error| {
                if *error == Error::Closed {
                    self.end(Phase::Reconnecting);
                }
                // A rejected move may already have interrupted capture.
                self.publish_view(before);
            })
    }

    fn finish_broadcast(&mut self, outcome: BroadcastOutcome) {
        let command = self
            .pending_choice
            .take()
            .expect("a broadcast outcome needs an admitted source choice");
        let receipt = Receipt {
            command,
            outcome: Outcome::Broadcast(outcome),
        };
        debug_assert!(self.terminal.len() < RECEIPT_CAPACITY);
        self.terminal.push(receipt);
        self.state.view.broadcast_result = Some(BroadcastReceipt {
            identity: receipt.identity(),
            outcome,
        });
    }

    fn ack_deadline(&self) -> u64 {
        self.clock.now_ms().saturating_add(ACK_TIMEOUT_MS)
    }

    fn check_channel(&self, channel: Id) -> Result<(), Error> {
        if self.state.view.channel != Some(channel) {
            return Err(Error::WrongTarget);
        }
        if is_pending(self.state.view.movement) {
            return Err(Error::NotReady);
        }
        Ok(())
    }

    fn cancel_channel_writes(&mut self) {
        if self.state.view.message.is_some_and(|receipt| {
            matches!(
                receipt.command.intent,
                Intent::Send {
                    target: Target::Channel(_),
                    ..
                }
            )
        }) {
            self.cancel_write(Write::Message, Outcome::Uncertain);
        }
        self.cancel_transfers();
    }

    fn pending_transfer(&self, request: RequestId) -> Option<Write> {
        self.transfers
            .iter()
            .position(|(receipt, _)| receipt.command.id == request)
            .map(Write::Transfer)
    }

    pub(crate) fn transfer_outcome(&self, id: ReceiptId) -> Option<Outcome> {
        if id.context == self.state.context && self.pending_transfer(id.request).is_some() {
            return Some(Outcome::Pending);
        }
        self.terminal
            .iter()
            .find(|r| r.identity() == id)
            .map(|r| r.outcome)
    }

    fn cancel_transfers(&mut self) {
        while !self.transfers.is_empty() {
            self.cancel_write(Write::Transfer(0), Outcome::Aborted);
        }
    }

    /// Local invalidation needs neither a new command ID nor transport admission.
    pub(crate) fn invalidate_transfer(&mut self, id: ReceiptId) {
        if id.context == self.state.context {
            if let Some(write) = self.pending_transfer(id.request) {
                self.cancel_write(write, Outcome::Aborted);
                self.publish();
            }
        }
    }

    fn cancel_write(&mut self, write: Write, outcome: Outcome) {
        let receipt = match write {
            Write::Move => self.state.view.movement,
            Write::Message => self.state.view.message,
            Write::Transfer(index) => Some(self.transfers[index].0),
        };
        if let Some(receipt) = receipt.filter(|r| r.outcome == Outcome::Pending) {
            self.transport
                .cancel(receipt.command.context, receipt.command.id);
            self.finish_write(write, outcome);
        }
    }

    fn finish_write(&mut self, write: Write, outcome: Outcome) {
        let view = &mut self.state.view;
        let slot = match write {
            Write::Move => {
                self.move_deadline = None;
                &mut view.movement
            }
            Write::Message => {
                self.message_deadline = None;
                &mut view.message
            }
            Write::Transfer(index) => {
                let (receipt, _) = self.transfers.remove(index).expect("pending negotiation");
                view.transfer = Some(receipt);
                &mut view.transfer
            }
        };
        let receipt = slot
            .as_mut()
            .expect("a terminal outcome needs an admitted write");
        debug_assert_eq!(receipt.outcome, Outcome::Pending);
        debug_assert!(self.terminal.len() < RECEIPT_CAPACITY);
        receipt.outcome = outcome;
        self.terminal.push(*receipt);
    }

    fn pending_move(&self) -> Option<(RequestId, ChannelId)> {
        let receipt = self
            .state
            .view
            .movement
            .filter(|receipt| receipt.outcome == Outcome::Pending)?;
        let Intent::Move(channel) = receipt.command.intent else {
            unreachable!("the movement slot holds a move");
        };
        Some((receipt.command.id, channel))
    }

    fn place(&mut self, channel: ChannelId) {
        if self.state.view.channel == Some(channel) {
            return;
        }
        self.state.view.permissions = Permissions::default();
        self.apply(Event::ServerMoved(channel));
        self.cancel_channel_writes();

        if let Some((_, target)) = self.pending_move() {
            if target == channel {
                if self.move_acknowledged {
                    self.finish_write(Write::Move, Outcome::Accepted);
                }
            } else if self.move_acknowledged {
                self.finish_write(Write::Move, Outcome::Uncertain);
            } else {
                self.cancel_write(Write::Move, Outcome::Uncertain);
            }
        }
    }

    fn acknowledge_move(&mut self, id: RequestId, target: ChannelId) -> Result<(), Error> {
        if self.move_acknowledged {
            return Err(Error::Duplicate);
        }
        self.transport.complete(self.state.context, id);
        self.move_acknowledged = true;
        if self.state.view.channel == Some(target) {
            self.finish_write(Write::Move, Outcome::Accepted);
        }
        Ok(())
    }

    fn deny_move(&mut self, id: RequestId, target: ChannelId, reason: Option<MoveDenial>) {
        if !self.move_acknowledged {
            self.transport.complete(self.state.context, id);
        }
        if self.move_acknowledged || self.state.view.channel == Some(target) {
            self.end(Phase::Reconnecting);
        } else {
            self.finish_write(
                Write::Move,
                reason.map_or(Outcome::Denied, Outcome::MoveDenied),
            );
            self.apply(Event::MoveResult(id, false));
        }
    }

    /// Sequence is the adapter's ordered event ID within the current epoch.
    /// An unmatched paired move result returns `WrongTarget` after applying placement.
    pub fn update(&mut self, context: Context, sequence: u64, update: Update) -> Result<(), Error> {
        self.check_event(context, sequence)?;
        let view = self.state.view;
        // Playback must already be silent when due work or room retirement
        // calls a synchronous transport port. Reject stale events above.
        let retire_room = match update {
            Update::Placement(channel) => view.channel != Some(channel),
            Update::MoveConfirmed(id, channel) => {
                view.channel != Some(channel)
                    || self
                        .pending_move()
                        .is_some_and(|(pending, target)| pending == id && target != channel)
            }
            Update::Ack(id, false) | Update::MoveDenied(id, _) => {
                self.pending_move().is_some_and(|(pending, target)| {
                    pending == id && (self.move_acknowledged || view.channel == Some(target))
                })
            }
            Update::Interrupted | Update::Lost => true,
            _ => false,
        };
        if retire_room {
            self.audio.stop_playback();
        }
        let closes_mic = retire_room
            || match update {
                Update::Permissions(channel, permissions) => {
                    view.channel == Some(channel) && !permissions.talk.is_available()
                }
                Update::MicPermission(false) => true,
                _ => false,
            };
        if closes_mic && self.active_audio.is_some() {
            // Deadline retirement can call transport before this update changes the view.
            self.stop_audio();
        }
        self.tick();
        self.check_context(context)?;
        let before = self.state.view;
        match update {
            Update::Placement(channel) => self.place(channel),
            Update::Permissions(channel, permissions) => {
                if before.channel != Some(channel) {
                    return Err(Error::WrongTarget);
                }
                self.state.view.permissions = permissions;
                if before.permissions.talk.is_available() && !permissions.talk.is_available() {
                    self.apply(Event::Mute);
                }
                self.apply(Event::ShareAvailable(permissions.broadcast.is_available()));
            }
            Update::MicPermission(allowed) => {
                self.state.view.mic_allowed = allowed;
                if before.mic_allowed && !allowed {
                    self.apply(Event::Mute);
                }
            }
            Update::Ack(id, accepted) => {
                let result = if accepted {
                    Outcome::Accepted
                } else {
                    Outcome::Denied
                };
                if let Some((_, target)) = self.pending_move().filter(|(pending, _)| *pending == id)
                {
                    if accepted {
                        self.acknowledge_move(id, target)?;
                    } else {
                        self.deny_move(id, target, None);
                    }
                } else if matches_pending(before.message, id) {
                    self.finish_write(Write::Message, result);
                    self.transport.complete(context, id);
                } else if let Some(write) = self.pending_transfer(id) {
                    self.finish_write(write, result);
                    self.transport.complete(context, id);
                } else {
                    return Err(Error::WrongTarget);
                }
            }
            Update::MoveDenied(id, reason) => {
                let Some((_, target)) = self.pending_move().filter(|(pending, _)| *pending == id)
                else {
                    return Err(Error::WrongTarget);
                };
                self.deny_move(id, target, Some(reason));
            }
            Update::MoveConfirmed(id, channel) => {
                let Some((_, target)) = self.pending_move().filter(|(pending, _)| *pending == id)
                else {
                    self.place(channel);
                    self.publish_view(before);
                    return Err(Error::WrongTarget);
                };
                if target != channel {
                    self.end(Phase::Reconnecting);
                } else {
                    if !self.move_acknowledged {
                        self.acknowledge_move(id, channel)?;
                    }
                    self.place(channel);
                }
            }
            Update::BroadcastResult(id, _) | Update::BroadcastCompleted(id, _) => {
                if before.share != Share::Choosing(id) {
                    return Err(Error::WrongTarget);
                }
                let outcome = match update {
                    Update::BroadcastCompleted(_, outcome) => outcome,
                    Update::BroadcastResult(_, true) => BroadcastOutcome::Started,
                    _ => BroadcastOutcome::Unconfirmed,
                };
                self.finish_broadcast(outcome);
                self.apply(Event::BroadcastResult(
                    id,
                    outcome == BroadcastOutcome::Started,
                ));
            }
            Update::Interrupted => self.apply(Event::Interrupted),
            Update::Lost => self.end(Phase::Reconnecting),
        }
        self.publish_view(before);
        Ok(())
    }

    /// One synchronous safety path for focus loss, lock and local revocation.
    /// It never depends on network ordering or queue admission.
    pub fn interrupt(&mut self) {
        if self.state.view.phase != Phase::Closed {
            self.audio.stop_playback();
            self.apply(Event::Interrupted);
            self.publish();
        }
    }

    pub fn tick(&mut self) {
        let now = self.clock.now_ms();
        // A due data cancellation may itself block before move teardown.
        if self.move_deadline.is_some_and(|time| now >= time) {
            self.audio.stop_playback();
        }
        // At the same deadline, retire data writes before move teardown.
        while let Some((_, write)) = [
            (self.message_deadline, Write::Message),
            (
                self.transfers.front().map(|(_, deadline)| *deadline),
                Write::Transfer(0),
            ),
            (self.move_deadline, Write::Move),
        ]
        .into_iter()
        .filter(|(deadline, _)| deadline.is_some_and(|time| now >= time))
        .min_by_key(|(deadline, _)| *deadline)
        {
            if matches!(write, Write::Move) {
                // Location is unknown. Resynchronize before accepting room-bound work.
                self.finish_write(Write::Move, Outcome::Uncertain);
                self.end(Phase::Reconnecting);
                self.publish();
                break;
            }
            self.cancel_write(write, Outcome::Uncertain);
            self.publish();
        }
    }

    fn end(&mut self, phase: Phase) {
        self.audio.stop_playback();
        self.apply(Event::Disconnected);
        self.cancel_transfers();
        self.cancel_write(Write::Message, Outcome::Uncertain);
        if is_pending(self.state.view.movement) {
            self.finish_write(Write::Move, Outcome::Uncertain);
        }
        self.move_acknowledged = false;
        if self.state.view.phase == Phase::Ready {
            self.transport.disconnect(self.state.context);
        }
        // Disconnect itself can uncover a denial behind the event that
        // triggered resynchronization (for example, a move timeout).
        self.state.view.phase = if phase == Phase::Reconnecting
            && self.transport.terminal_failure(self.state.context)
        {
            Phase::Closed
        } else {
            phase
        };
        if self.state.view.phase == Phase::Closed {
            self.transport.cancel_reconnect(self.state.context);
        }
        self.state.view.permissions = Permissions::default();
        self.state.view.mic_allowed = false;
        self.tree.clear();
        self.names.clear();
        self.state.tree_revision = 0;
        // Keep same-epoch deltas available through shutdown. Reconnect clears them.
    }

    /// Admit a synchronized transport context at an epoch newer than every prior attempt.
    /// Only publish the new epoch after the transport accepts its callback scope.
    pub fn reconnect(
        &mut self,
        context: Context,
        channel: ChannelId,
        keys: &impl KeyPort,
    ) -> Result<(), Error> {
        let old = self.state.context;
        if self.state.view.phase == Phase::Closed {
            return Err(Error::Closed);
        }
        if self.state.view.phase != Phase::Reconnecting {
            return Err(Error::NotReady);
        }
        if context.server != old.server
            || context.identity != old.identity
            || context.epoch <= self.highest_attempted_epoch
        {
            return Err(Error::Stale);
        }
        let mut request = KeyRequest::new(context);
        let (issued, initial) = self
            .transport
            .check_attempt(Some(old), &mut request, channel)
            .and_then(|()| {
                self.highest_attempted_epoch = context.epoch;
                request.admit(Some(old), channel, keys, &mut self.transport)
            })
            .map_err(|error| {
                // A denial belongs to the candidate, but ends the previous
                // owner's retry loop without publishing the rejected scope.
                if self.transport.terminal_failure(context) {
                    self.close();
                    Error::Closed
                } else {
                    error
                }
            })?;
        self.state.context = issued;
        self.sequence = initial.sequence;
        self.state.tree_revision = u64::from(!initial.rooms.is_empty());
        self.tree = initial.rooms;
        self.names = initial.names;
        self.last_id = 0;
        self.history.clear();
        self.state.view.phase = Phase::Ready;
        self.apply(Event::Ready(channel));
        self.publish();
        Ok(())
    }

    pub fn close(&mut self) {
        if self.state.view.phase != Phase::Closed {
            self.audio.stop_playback();
            self.stop_audio();
            self.tick();
            self.end(Phase::Closed);
            self.publish();
        }
    }
}
impl<T: Transport, A: AudioSource, C: Clock> Drop for Control<T, A, C> {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(any(test, feature = "fixtures"))]
impl Control<MockTransport, MockAudio, FakeClock> {
    pub fn advance(&mut self, millis: u64) {
        self.clock.advance(millis);
        self.tick();
    }

    pub fn mock_transport(&self) -> &MockTransport {
        &self.transport
    }

    pub fn mock_audio(&mut self) -> &mut MockAudio {
        &mut self.audio
    }

    pub fn take_mock_sample(&mut self, capture: AudioCapture) -> Option<i16> {
        if self.can_transmit_audio(capture) {
            self.audio.take(capture)
        } else {
            None
        }
    }
}

fn is_pending(receipt: Option<Receipt>) -> bool {
    receipt.is_some_and(|r| r.outcome == Outcome::Pending)
}
fn matches_pending(receipt: Option<Receipt>, id: RequestId) -> bool {
    is_pending(receipt) && receipt.is_some_and(|r| r.command.id == id)
}
