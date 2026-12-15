//! Version two of the offline control boundary. All calls are serialized by one owner.
//! The transport and device ports run outside a real-time callback.
use crate::ports::{AudioSource, Clock, KeyPort, Transport};
use crate::{ChannelId, Event, RequestId, Session, Share};
use std::collections::VecDeque;
use std::num::NonZeroU64 as Id;

#[cfg(test)]
mod tests;

#[cfg(any(test, feature = "fixtures"))]
use crate::ports::mock::{FakeClock, MockAudio, MockTransport};

pub const SCHEMA: u32 = 2;
pub const HISTORY: usize = 64;
pub const ACK_TIMEOUT_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Context {
    pub server: Id,
    pub identity: Id,
    pub epoch: Id,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Server,
    Channel(ChannelId),
    Peer(Id), // An opaque reference to a stable UID, never a client slot.
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Move(ChannelId),
    Send { target: Target, draft: Id },
    Transfer { channel: ChannelId, file: Id },
    Abort(RequestId),
    Press,
    Release,
    Mute,
    Deafen(bool),
    ChooseSource,
    StopShare,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Capability {
    #[default]
    Unknown,
    Available,
    Denied,
    Unsupported,
}
impl Capability {
    fn require(self) -> Result<(), Error> {
        match self {
            Self::Unknown => Err(Error::Unverified),
            Self::Denied => Err(Error::Denied),
            Self::Unsupported => Err(Error::Unsupported),
            Self::Available => Ok(()),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Update {
    Placement(ChannelId),
    Permissions(ChannelId, Permissions),
    MicPermission(bool),
    Ack(RequestId, bool),
    /// True only after both picker consent and negotiated media startup.
    BroadcastResult(RequestId, bool),
    Interrupted,
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    Accepted,
    Denied,
    Uncertain,
    Aborted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub command: Command,
    pub outcome: Outcome,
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
    pub movement: Option<Receipt>,
    pub message: Option<Receipt>,
    pub transfer: Option<Receipt>,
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

pub struct Control<T: Transport, A: AudioSource, C: Clock> {
    state: Snapshot,
    room: Session,
    history: VecDeque<Change>,
    tree: Vec<Room>,
    last_id: u64,
    sequence: u64,
    deadline: Option<u64>,
    move_deadline: Option<u64>,
    transport: T,
    audio: A,
    clock: C,
}

impl<T: Transport, A: AudioSource, C: Clock> Control<T, A, C> {
    /// Begin at the adapter's synchronization barrier with a confirmed placement.
    pub fn ready(
        context: Context,
        channel: ChannelId,
        keys: &impl KeyPort,
        transport: T,
        mut audio: A,
        clock: C,
    ) -> Result<Self, Error> {
        audio.stop_and_purge();
        keys.unlock(context.server, context.identity)?;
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
            movement: None,
            message: None,
            transfer: None,
        };
        Ok(Self {
            state: Snapshot {
                schema: SCHEMA,
                context,
                revision: 1,
                view,
                tree_revision: 0,
            },
            room,
            history: VecDeque::with_capacity(HISTORY),
            tree: Vec::new(),
            last_id: 0,
            sequence: 0,
            deadline: None,
            move_deadline: None,
            transport,
            audio,
            clock,
        })
    }

    pub fn snapshot(&self) -> Snapshot {
        self.state
    }

    pub fn tree(&self, cursor: Cursor) -> Result<&[Room], Error> {
        if cursor != self.state.cursor() {
            return Err(Error::Stale);
        }
        Ok(&self.tree)
    }

    /// Each synchronized list is parent-first. Reject invalid lists atomically.
    pub fn replace_tree(
        &mut self,
        context: Context,
        sequence: u64,
        rooms: &[Room],
    ) -> Result<(), Error> {
        self.check_event(context, sequence)?;
        if rooms.len() > 4096 {
            return Err(Error::InvalidTree);
        }
        let mut known = std::collections::BTreeSet::new();
        for row in rooms {
            if row.parent.is_some_and(|p| !known.contains(&p)) || !known.insert(row.id) {
                return Err(Error::InvalidTree);
            }
        }
        if rooms != self.tree {
            self.tree = rooms.to_vec();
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

    fn apply(&mut self, event: Event) {
        let room = self.room.apply(self.state.context.epoch.get(), event);
        let view = &mut self.state.view;
        view.channel = room.channel;
        view.microphone_open = room.microphone_open;
        view.share = room.share;
        if !room.microphone_open {
            self.audio.stop_and_purge();
        }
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

    /// An Ok result admits a command. Only a matching event confirms a write.
    pub fn submit(&mut self, command: Command) -> Result<(), Error> {
        use Intent::*;
        if command.schema != SCHEMA {
            return Err(Error::Schema);
        }
        self.check_context(command.context)?;
        let id = command.id;
        let before = self.state.view;
        let safety = matches!(command.intent, Mute | Release | StopShare | Deafen(true));
        if id.get() <= self.last_id && !safety {
            return Err(Error::Duplicate);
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
                self.transport.enqueue(command)?;
                self.cancel_channel_writes();
                self.move_deadline = Some(self.clock.now_ms().saturating_add(ACK_TIMEOUT_MS));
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
                self.transport.enqueue(command)?;
                self.deadline = Some(self.clock.now_ms().saturating_add(ACK_TIMEOUT_MS));
                self.state.view.message = Some(pending);
            }
            Transfer { channel, .. } => {
                self.check_channel(channel)?;
                if is_pending(before.transfer) {
                    return Err(Error::Busy);
                }
                self.transport.enqueue(command)?;
                self.state.view.transfer = Some(pending);
            }
            Abort(request) => {
                if !matches_pending(before.transfer, request) {
                    return Err(Error::WrongTarget);
                }
                self.abort_transfer();
            }
            Press => {
                if is_pending(before.movement) || before.deafened {
                    return Err(Error::NotReady);
                }
                if !before.mic_allowed {
                    return Err(Error::MicDenied);
                }
                before.permissions.talk.require()?;
                if !before.microphone_open {
                    self.audio.start(command.context)?;
                    self.apply(Event::OpenMicrophone);
                }
            }
            Mute | Release => self.apply(Event::Mute),
            Deafen(on) => {
                self.state.view.deafened = on;
                if on {
                    self.apply(Event::Mute);
                }
            }
            ChooseSource => {
                if is_pending(before.movement) || before.share != Share::Off {
                    return Err(Error::Busy);
                }
                before.permissions.broadcast.require()?;
                self.apply(Event::ChooseSource(id));
            }
            StopShare => self.apply(Event::StopShare),
        }
        self.last_id = self.last_id.max(id.get());
        if self.state.view != before {
            self.publish();
        }
        Ok(())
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
            self.lose_ack();
        }
        self.abort_transfer();
    }

    fn abort_transfer(&mut self) {
        let transfer = &mut self.state.view.transfer;
        if let Some(receipt) = transfer.as_mut().filter(|r| r.outcome == Outcome::Pending) {
            self.transport
                .cancel(receipt.command.context, receipt.command.id);
            receipt.outcome = Outcome::Aborted;
        }
    }

    /// Sequence is the adapter's ordered event ID within the current epoch.
    pub fn update(&mut self, context: Context, sequence: u64, update: Update) -> Result<(), Error> {
        self.check_event(context, sequence)?;
        let before = self.state.view;
        match update {
            Update::Placement(channel) => {
                if before.channel != Some(channel) {
                    self.cancel_channel_writes();
                    self.move_deadline = None;
                    if is_pending(before.movement) {
                        let movement = self.state.view.movement.as_mut().unwrap();
                        self.transport.cancel(context, movement.command.id);
                        movement.outcome = Outcome::Uncertain;
                    }
                    self.state.view.permissions = Permissions::default();
                    self.apply(Event::ServerMoved(channel));
                }
            }
            Update::Permissions(channel, permissions) => {
                if before.channel != Some(channel) {
                    return Err(Error::WrongTarget);
                }
                self.state.view.permissions = permissions;
                if permissions.talk != Capability::Available {
                    self.apply(Event::Mute);
                }
                self.apply(Event::ShareAvailable(
                    permissions.broadcast == Capability::Available,
                ));
            }
            Update::MicPermission(allowed) => {
                self.state.view.mic_allowed = allowed;
                if !allowed {
                    self.apply(Event::Mute);
                }
            }
            Update::Ack(id, accepted) => {
                let result = if accepted {
                    Outcome::Accepted
                } else {
                    Outcome::Denied
                };
                if matches_pending(before.movement, id) {
                    self.move_deadline = None;
                    self.state.view.movement.as_mut().unwrap().outcome = result;
                    self.apply(Event::MoveResult(id, accepted));
                    if accepted {
                        self.state.view.permissions = Permissions::default();
                    }
                } else if matches_pending(before.message, id) {
                    self.state.view.message.as_mut().unwrap().outcome = result;
                    self.deadline = None;
                } else if matches_pending(before.transfer, id) {
                    self.state.view.transfer.as_mut().unwrap().outcome = result;
                } else {
                    return Err(Error::WrongTarget);
                }
                self.transport.complete(context, id);
            }
            Update::BroadcastResult(id, accepted) => {
                if before.share != Share::Choosing(id) {
                    return Err(Error::WrongTarget);
                }
                self.apply(Event::BroadcastResult(id, accepted));
            }
            Update::Interrupted => self.apply(Event::Interrupted),
            Update::Lost => self.end(Phase::Reconnecting),
        }
        if self.state.view != before {
            self.publish();
        }
        Ok(())
    }

    /// One synchronous safety path for focus loss, lock and local revocation.
    /// It never depends on network ordering or queue admission.
    pub fn interrupt(&mut self) {
        let before = self.state.view;
        self.apply(Event::Interrupted);
        if self.state.view != before {
            self.publish();
        }
    }

    pub fn tick(&mut self) {
        if self
            .move_deadline
            .is_some_and(|time| self.clock.now_ms() >= time)
        {
            // Location is unknown. Resynchronize before accepting room-bound work.
            self.end(Phase::Reconnecting);
            self.publish();
        } else if self
            .deadline
            .is_some_and(|time| self.clock.now_ms() >= time)
        {
            self.lose_ack();
            self.publish();
        }
    }

    fn lose_ack(&mut self) {
        if let Some(receipt) = self
            .state
            .view
            .message
            .as_mut()
            .filter(|r| r.outcome == Outcome::Pending)
        {
            self.transport
                .cancel(receipt.command.context, receipt.command.id);
            receipt.outcome = Outcome::Uncertain;
        }
        self.deadline = None;
    }

    fn end(&mut self, phase: Phase) {
        self.move_deadline = None;
        self.apply(Event::Disconnected);
        self.abort_transfer();
        self.lose_ack();
        if is_pending(self.state.view.movement) {
            self.state.view.movement.as_mut().unwrap().outcome = Outcome::Uncertain;
        }
        if self.state.view.phase == Phase::Ready {
            self.transport.disconnect(self.state.context);
        }
        self.state.view.phase = phase;
        self.state.view.permissions = Permissions::default();
        self.state.view.mic_allowed = false;
        self.tree.clear();
        self.state.tree_revision = 0;
        self.history.clear();
    }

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
            || context.epoch <= old.epoch
        {
            return Err(Error::Stale);
        }
        keys.unlock(context.server, context.identity)?;
        self.state.context = context;
        self.sequence = 0;
        self.last_id = 0;
        self.history.clear();
        self.state.view.phase = Phase::Ready;
        self.apply(Event::Ready(channel));
        self.publish();
        Ok(())
    }

    pub fn close(&mut self) {
        if self.state.view.phase != Phase::Closed {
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
}

fn is_pending(receipt: Option<Receipt>) -> bool {
    receipt.is_some_and(|r| r.outcome == Outcome::Pending)
}
fn matches_pending(receipt: Option<Receipt>, id: RequestId) -> bool {
    is_pending(receipt) && receipt.is_some_and(|r| r.command.id == id)
}
