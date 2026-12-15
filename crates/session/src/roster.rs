//! Server-confirmed membership for one admitted Control context.
//! The session owner serializes Control inputs and roster observations.

use crate::control::{self, Batch, Capability, Context, Control, Cursor, Phase, Room, HISTORY};
use crate::ports::{AudioSource, Clock, Transport};
use crate::ChannelId;
use std::collections::BTreeMap;
use std::fmt;
use std::num::{NonZeroU16, NonZeroU64};
pub mod actions;
pub mod decoder;

pub const MAX_MEMBERS: usize = 4096;
pub const MAX_NAME_BYTES: usize = 256;

/// Opaque handle to a stable peer identity within this roster's context.
/// The adapter supplies this from the peer UID, never from a reusable client slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemberId(pub NonZeroU64);

#[derive(Clone, PartialEq, Eq)]
pub struct DisplayName(Box<str>);

impl DisplayName {
    pub fn new(name: &str) -> Result<Self, Error> {
        if name.len() > MAX_NAME_BYTES
            || name.trim().is_empty()
            || name.chars().any(char::is_control)
        {
            return Err(Error::InvalidName);
        }
        Ok(Self(name.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DisplayName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DisplayName(<redacted>)")
    }
}

/// Server-reported status for one member in one room. The local user's
/// effective talk capability comes from Control permissions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TalkPower {
    #[default]
    Unknown,
    Idle,
    Requested,
    Granted,
    Revoked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub id: MemberId,
    pub channel: ChannelId,
    pub name: DisplayName,
    pub talk_power: TalkPower,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    Joined(Member),
    Left {
        member: MemberId,
        channel: ChannelId,
    },
    Moved {
        member: MemberId,
        from: ChannelId,
        to: ChannelId,
    },
    TalkPower {
        member: MemberId,
        channel: ChannelId,
        state: TalkPower,
    },
}

/// Capture the current Control cursor when serializing an authoritative
/// observation, after any related Control updates. Keep it on delayed work.
/// The roster's sequence advances once per observation within this context.
/// A newer observation rejected for an older cursor invalidates membership.
/// A full snapshot can establish a new baseline at any newer sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub cursor: Cursor,
    pub sequence: NonZeroU64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Stale,
    Duplicate,
    Closed,
    NotReady,
    Resync,
    InvalidName,
    InvalidMember,
    Capacity,
}

#[derive(Debug)]
pub struct Membership<'a> {
    pub sequence: u64,
    pub local: MemberId,
    /// Members reported by the server. Room counts bound these rows, which
    /// may show only a subset of occupants.
    pub members: &'a BTreeMap<MemberId, Member>,
}

#[derive(Debug)]
pub struct Snapshot<'a> {
    pub cursor: Cursor,
    pub channel: ChannelId,
    pub talk: Capability,
    /// Control's parent-first hierarchy. None means the tree is unsynchronized
    /// or does not yet agree with the current placement.
    pub rooms: Option<&'a [Room]>,
    pub membership: Option<Membership<'a>>,
}

/// One authenticated slot binding from the current completed enter view.
pub struct SlotIdentity<'a> {
    pub member: &'a Member,
    server_uid: &'a str,
}

impl<'a> SlotIdentity<'a> {
    /// The original server UID, with wire escapes decoded once.
    pub fn server_uid(&self) -> &'a str {
        self.server_uid
    }
}

struct SlotBinding {
    member: MemberId,
    server_uid: Box<str>,
}

struct SlotBindings {
    stamp: Stamp,
    by_slot: BTreeMap<NonZeroU16, SlotBinding>,
}

struct Members {
    cursor: Cursor,
    tree_revision: u64,
    local: MemberId,
    rows: BTreeMap<MemberId, Member>,
    slots: Option<SlotBindings>,
}

struct Current<'a> {
    control: control::Snapshot,
    channel: ChannelId,
    rooms: Option<&'a [Room]>,
}

/// A projection bound to Control's exact admitted context. Create a fresh
/// roster after Control admits a reconnect or replacement.
pub struct Roster {
    context: Context,
    sequence: u64,
    members: Option<Members>,
}

impl Roster {
    pub fn new<T: Transport, A: AudioSource, C: Clock>(control: &Control<T, A, C>) -> Self {
        Self {
            context: control.snapshot().context,
            sequence: 0,
            members: None,
        }
    }

    /// Read the projection against live Control. Healthy reads advance the
    /// cursor so unrelated Control changes do not accumulate in the history window.
    pub fn snapshot<'a, T: Transport, A: AudioSource, C: Clock>(
        &'a mut self,
        control: &'a Control<T, A, C>,
    ) -> Result<Snapshot<'a>, Error> {
        let current = self.current(control)?;
        let cursor = current.control.cursor();
        let membership = self.members.as_mut().and_then(|members| {
            if members.placements_since(control, &current) != Ok(0) {
                return None;
            }
            members.cursor = cursor;
            Some(Membership {
                sequence: self.sequence,
                local: members.local,
                members: &members.rows,
            })
        });
        Ok(Snapshot {
            cursor,
            channel: current.channel,
            talk: current.control.view.permissions.talk,
            rooms: current.rooms,
            membership,
        })
    }

    /// Resolve a slot using the exact stamp of the completed enter view that
    /// accompanied the incoming event. Preserve that stamp through any delay.
    /// The result borrows only the roster, so the caller can still use Control.
    /// A subsequent roster observation must establish its own slot evidence.
    pub fn resolve_slot<T: Transport, A: AudioSource, C: Clock>(
        &self,
        control: &Control<T, A, C>,
        stamp: Stamp,
        slot: NonZeroU16,
    ) -> Option<SlotIdentity<'_>> {
        let members = self.members.as_ref()?;
        let slots = members
            .slots
            .as_ref()
            .filter(|slots| slots.stamp == stamp)?;
        let binding = slots.by_slot.get(&slot)?;
        let current = self.current(control).ok()?;
        if members.placements_since(control, &current) != Ok(0) {
            return None;
        }
        Some(SlotIdentity {
            member: members.rows.get(&binding.member)?,
            server_uid: &binding.server_uid,
        })
    }

    /// Install a complete baseline of the server observations visible to the
    /// adapter, including the local member at Control's confirmed placement.
    /// A malformed newer observation makes membership unknown until resync.
    pub fn replace<T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &Control<T, A, C>,
        stamp: Stamp,
        local: MemberId,
        members: &[Member],
    ) -> Result<(), Error> {
        let current = self.begin_replace(control, stamp)?;
        self.install(current, stamp, local, members, None)
    }

    fn begin_replace<'a, T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &'a Control<T, A, C>,
        stamp: Stamp,
    ) -> Result<Current<'a>, Error> {
        let current = self.receive(control, stamp)?;
        self.members = None;
        Ok(current)
    }

    fn install(
        &mut self,
        current: Current<'_>,
        stamp: Stamp,
        local: MemberId,
        members: &[Member],
        slots: Option<SlotBindings>,
    ) -> Result<(), Error> {
        if members.len() > MAX_MEMBERS {
            return Err(Error::Capacity);
        }
        let mut remaining_by_room: BTreeMap<_, _> = current
            .rooms
            .ok_or(Error::Resync)?
            .iter()
            .map(|room| (room.id, room.visible))
            .collect();
        let mut rows = BTreeMap::new();
        for member in members {
            let remaining = remaining_by_room
                .get_mut(&member.channel)
                .ok_or(Error::InvalidMember)?;
            if let Some(remaining) = remaining {
                *remaining = remaining.checked_sub(1).ok_or(Error::InvalidMember)?;
            }
            if rows.insert(member.id, member.clone()).is_some() {
                return Err(Error::InvalidMember);
            }
        }
        if rows.get(&local).map(|member| member.channel) != Some(current.channel) {
            return Err(Error::InvalidMember);
        }
        self.members = Some(Members {
            cursor: stamp.cursor,
            tree_revision: current.control.tree_revision,
            local,
            rows,
            slots,
        });
        Ok(())
    }

    /// Apply the next authoritative membership observation. A gap, malformed
    /// delta or changed Control tree requires a newer complete baseline.
    pub fn apply<T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &Control<T, A, C>,
        stamp: Stamp,
        update: Update,
    ) -> Result<(), Error> {
        let expected = self.sequence.checked_add(1);
        let current = self.receive(control, stamp)?;
        let mut members = self.members.take().ok_or(Error::Resync)?;
        if expected != Some(self.sequence) {
            return Err(Error::Resync);
        }
        let local_move = match update {
            Update::Moved { member, to, .. } if member == members.local => {
                if to != current.channel {
                    return Err(Error::InvalidMember);
                }
                true
            }
            _ => false,
        };
        if members.placements_since(control, &current)? != usize::from(local_move) {
            return Err(Error::Resync);
        }
        members.apply(current.rooms.ok_or(Error::Resync)?, update)?;
        // Deltas carry no authenticated slot assignments for the new view.
        members.slots = None;
        members.cursor = stamp.cursor;
        self.members = Some(members);
        Ok(())
    }

    fn current<'a, T: Transport, A: AudioSource, C: Clock>(
        &self,
        control: &'a Control<T, A, C>,
    ) -> Result<Current<'a>, Error> {
        let state = control.snapshot();
        if state.context != self.context {
            return Err(Error::Stale);
        }
        let channel = match state.view.phase {
            Phase::Ready => state.view.channel.ok_or(Error::NotReady)?,
            Phase::Reconnecting => return Err(Error::NotReady),
            Phase::Closed => return Err(Error::Closed),
        };
        let rooms = control.tree(state.cursor()).map_err(|_| Error::Stale)?;
        Ok(Current {
            control: state,
            channel,
            // Placement can arrive before the room count catches up. Keep
            // the confirmed channel, but withhold an inconsistent hierarchy.
            rooms: rooms
                .iter()
                .any(|room| room.id == channel && room.visible != Some(0))
                .then_some(rooms),
        })
    }

    fn receive<'a, T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &'a Control<T, A, C>,
        stamp: Stamp,
    ) -> Result<Current<'a>, Error> {
        let current = self.current(control)?;
        let cursor = current.control.cursor();
        let sequence = stamp.sequence.get();
        if stamp.cursor != cursor {
            if stamp.cursor.context == cursor.context
                && stamp.cursor.schema == cursor.schema
                && stamp.cursor.revision < cursor.revision
                && sequence > self.sequence
            {
                // A newer observation was lost. Advance the watermark so a
                // resync must include it and a delayed retry cannot apply it.
                self.sequence = sequence;
                self.members = None;
            }
            return Err(Error::Stale);
        }
        if sequence <= self.sequence {
            return Err(Error::Duplicate);
        }
        // Consume a rejected in-scope observation so delayed retries cannot
        // become valid against a later baseline.
        self.sequence = sequence;
        Ok(current)
    }
}

impl Members {
    fn placements_since<T: Transport, A: AudioSource, C: Clock>(
        &self,
        control: &Control<T, A, C>,
        current: &Current<'_>,
    ) -> Result<usize, Error> {
        if current.rooms.is_none() || self.tree_revision != current.control.tree_revision {
            return Err(Error::Resync);
        }
        let mut channel = Some(self.rows[&self.local].channel);
        if self.cursor == current.control.cursor() {
            return Ok(0);
        }
        let Batch::Delta { changes, .. } = control.next_batch(self.cursor, HISTORY) else {
            return Err(Error::Resync);
        };
        let mut placements = 0;
        for change in changes {
            if change.view.channel != channel {
                channel = change.view.channel;
                placements += 1;
            }
        }
        Ok(placements)
    }

    fn apply(&mut self, rooms: &[Room], update: Update) -> Result<(), Error> {
        match update {
            Update::Joined(member) => {
                if self.rows.contains_key(&member.id) || !self.can_add_member(rooms, member.channel)
                {
                    return Err(Error::InvalidMember);
                }
                if self.rows.len() == MAX_MEMBERS {
                    return Err(Error::Capacity);
                }
                self.rows.insert(member.id, member);
            }
            Update::Left { member, channel } => {
                if member == self.local {
                    return Err(Error::InvalidMember);
                }
                self.in_room(member, channel)?;
                self.rows.remove(&member);
            }
            Update::Moved { member, from, to } => {
                if from == to || !self.can_add_member(rooms, to) {
                    return Err(Error::InvalidMember);
                }
                let row = self.in_room(member, from)?;
                row.channel = to;
                row.talk_power = TalkPower::Unknown;
            }
            Update::TalkPower {
                member,
                channel,
                state,
            } => self.in_room(member, channel)?.talk_power = state,
        }
        Ok(())
    }

    fn can_add_member(&self, rooms: &[Room], channel: ChannelId) -> bool {
        let Some(room) = rooms.iter().find(|room| room.id == channel) else {
            return false;
        };
        room.visible.is_none_or(|visible| {
            let listed = self
                .rows
                .values()
                .filter(|row| row.channel == channel)
                .count();
            listed < visible as usize
        })
    }

    fn in_room(&mut self, member: MemberId, channel: ChannelId) -> Result<&mut Member, Error> {
        self.rows
            .get_mut(&member)
            .filter(|row| row.channel == channel)
            .ok_or(Error::InvalidMember)
    }
}
