//! Optional initial membership from the same authenticated welcome as the tree.

use super::{Error as WelcomeError, Fields, Step, Welcome, MAX_COMMAND, MAX_WELCOME};
use crate::control::{Context, Control, Error as ControlError, Phase, Snapshot};
use crate::ports::{AudioSource, Clock, KeyPort};
use crate::roster::decoder::{self, EnterViewBatch, EnterViewCommand};
use crate::roster::{DisplayName, MemberId, Roster, Stamp, MAX_MEMBERS};
use crate::transport::{Backend, Driver, SetupToken, State};
use crate::ChannelId;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::num::{NonZeroU16, NonZeroU64};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

#[cfg(test)]
mod tests;

const ENTER: &[u8] = b"notifycliententerview";

// Classify even a missing or malformed body before validating the row.
// Prefix matches on other command names must still reach setup error handling.
fn command_name(bytes: &[u8]) -> &[u8] {
    bytes
        .split(u8::is_ascii_whitespace)
        .next()
        .unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Stale,
    Incomplete,
    Roster(decoder::Error),
}

// The view and collected entries must originate from the very same decoder,
// even if two decoders were mistakenly created with one SetupToken.
#[derive(Clone, Debug)]
struct Witness(Arc<AtomicBool>);

impl Witness {
    fn valid(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    fn invalidate(&self) {
        self.0.store(false, Ordering::Release);
    }
}

impl PartialEq for Witness {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Witness {}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Origin {
    witness: Witness,
    sequence: NonZeroU64,
}

pub(super) struct Collector {
    witness: Witness,
    local_slot: Option<NonZeroU16>,
    joined: Option<ChannelId>,
    rooms: BTreeSet<ChannelId>,
    contiguous: bool,
    boundary_seen: bool,
    last: u64,
    rows: Option<Rows>,
    completed: Weak<Vec<String>>,
}

struct Rows {
    remaining: usize,
    slots: BTreeSet<NonZeroU16>,
    commands: Vec<String>,
}

impl Collector {
    fn new() -> Self {
        Self {
            witness: Witness(Arc::new(AtomicBool::new(true))),
            local_slot: None,
            joined: None,
            rooms: BTreeSet::new(),
            contiguous: true,
            boundary_seen: false,
            last: 0,
            completed: Weak::new(),
            rows: Some(Rows {
                remaining: MAX_WELCOME,
                slots: BTreeSet::new(),
                commands: Vec::new(),
            }),
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.witness.invalidate();
        self.rows = None;
    }

    fn advance(&mut self, sequence: NonZeroU64) -> bool {
        if sequence.get() <= self.last {
            self.invalidate();
        } else if self.last != 0 && sequence.get() != self.last + 1 {
            // A skipped command can be unrelated. Suppress display without
            // changing the existing independent completion rules.
            self.contiguous = false;
        }
        self.last = sequence.get();
        self.witness.valid()
    }

    fn observe(&mut self, sequence: NonZeroU64, bytes: &[u8]) {
        if !self.advance(sequence) {
            return;
        }
        let invalid = match command_name(bytes) {
            b"notifyclientmoved" | b"notifyclientleftview" => true,
            ENTER => !self
                .rows
                .as_mut()
                .is_some_and(|rows| rows.add(bytes).is_ok()),
            _ => false,
        };
        if invalid {
            self.invalidate();
        }
    }
}

impl Drop for Collector {
    fn drop(&mut self) {
        self.witness.invalidate();
    }
}

impl Rows {
    fn add(&mut self, bytes: &[u8]) -> Result<(), WelcomeError> {
        if bytes.len() > MAX_COMMAND || bytes.len() > self.remaining {
            return Err(WelcomeError::Limit);
        }
        self.remaining -= bytes.len();
        let text = std::str::from_utf8(bytes).map_err(|_| WelcomeError::Malformed)?;
        let (_, body) = text.split_once(' ').ok_or(WelcomeError::Malformed)?;
        if text.chars().any(char::is_control) {
            return Err(WelcomeError::Malformed);
        }
        let mut projected = String::from("notifycliententerview");
        for (index, record) in body.split('|').enumerate() {
            if self.slots.len() >= MAX_MEMBERS {
                return Err(WelcomeError::Limit);
            }
            if !record.split(' ').all(valid_field) {
                return Err(WelcomeError::Malformed);
            }
            let row = Fields::parse(record)?;
            let slot = row.client("clid")?;
            if !self.slots.insert(slot) {
                return Err(WelcomeError::Malformed);
            }
            let kind = row.get("client_type")?;
            let keep = ["clid", "ctid", "client_nickname", "client_type"];
            let uid = match kind {
                "0" => Some("client_unique_identifier"),
                "1" => None,
                _ => return Err(WelcomeError::Malformed),
            };
            projected.push(if index == 0 { ' ' } else { '|' });
            for (index, key) in keep.into_iter().chain(uid).enumerate() {
                if index != 0 {
                    projected.push(' ');
                }
                projected.push_str(key);
                projected.push('=');
                projected.push_str(row.get(key)?);
            }
        }
        self.commands.push(projected);
        Ok(())
    }
}

// Validate discarded fields too so projection cannot repair a malformed row.
fn valid_field(field: &str) -> bool {
    let (key, value) = field.split_once('=').unwrap_or((field, ""));
    let mut key = key.bytes();
    if !key.next().is_some_and(|byte| byte.is_ascii_lowercase())
        || !key.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return false;
    }
    let mut value = value.bytes();
    while let Some(byte) = value.next() {
        if byte == b'\\'
            && !matches!(
                value.next(),
                Some(b's' | b'p' | b'/' | b'\\' | b'a' | b'b' | b'f' | b'n' | b'r' | b't' | b'v')
            )
        {
            return false;
        }
    }
    true
}

// Validate user UIDs without publishing a slot binding. Only these escapes
// decode to non-whitespace, non-control characters in an identifier.
fn entry_uid(raw: &str) -> Result<String, WelcomeError> {
    if raw.is_empty() || raw.chars().any(char::is_whitespace) {
        return Err(WelcomeError::Malformed);
    }
    let mut uid = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        uid.push(match ch {
            '\\' => match chars.next() {
                Some('p') => '|',
                Some(c @ ('/' | '\\')) => c,
                _ => return Err(WelcomeError::Malformed),
            },
            c => c,
        });
    }
    Ok(uid)
}

// An optional entry can lack display fields. Its target still has to be
// unambiguous before we keep the placement already queued for Driver.
fn check_entry_targets(command: &[u8], local: Option<NonZeroU16>) -> Result<(), WelcomeError> {
    if command.len() > MAX_COMMAND {
        return Err(WelcomeError::Limit);
    }
    let local = local.ok_or(WelcomeError::Unexpected)?;
    let body = std::str::from_utf8(&command[ENTER.len()..])
        .map_err(|_| WelcomeError::Malformed)?
        .trim_ascii();
    // A bare notification has no target and only invalidates the optional view.
    if body.is_empty() {
        return Ok(());
    }
    for (index, record) in body.split('|').enumerate() {
        if index >= MAX_MEMBERS {
            return Err(WelcomeError::Limit);
        }
        if Fields::parse(record)?.client("clid")? == local {
            return Err(WelcomeError::Unexpected);
        }
    }
    Ok(())
}

// After tree publication only a fully parsed, exclusively remote batch can
// preserve the placement already queued for Driver.
fn remote_change(bytes: &[u8], local: NonZeroU16) -> Result<(), WelcomeError> {
    if bytes.len() > MAX_COMMAND {
        return Err(WelcomeError::Limit);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| WelcomeError::Malformed)?;
    if text.chars().any(char::is_control) {
        return Err(WelcomeError::Malformed);
    }
    let (name, body) = text.split_once(' ').ok_or(WelcomeError::Malformed)?;
    let name = name.as_bytes();
    let mut slots = BTreeSet::new();
    let mut uids = BTreeSet::new();
    for record in body.split('|') {
        if name == ENTER && slots.len() >= MAX_MEMBERS {
            return Err(WelcomeError::Limit);
        }
        // Enter-view rows permit bare optional keys as empty values.
        if !record
            .split(' ')
            .all(|field| (name == ENTER || field.contains('=')) && valid_field(field))
        {
            return Err(WelcomeError::Malformed);
        }
        let row = Fields::parse(record)?;
        let slot = row.client("clid")?;
        if slot == local {
            return Err(if name == b"notifyclientleftview" {
                WelcomeError::SelfLeft
            } else {
                WelcomeError::Unexpected
            });
        }
        if !slots.insert(slot) {
            return Err(WelcomeError::Malformed);
        }
        match name {
            ENTER => {
                super::decode_name(row.get("client_nickname")?)?;
                match row.get("client_type")? {
                    "0" => {
                        row.channel("ctid")?;
                        let uid = entry_uid(row.get("client_unique_identifier")?)?;
                        if !uids.insert(uid) {
                            return Err(WelcomeError::Malformed);
                        }
                    }
                    // Query slots can have channel zero and no user UID.
                    "1" => {
                        row.number("ctid")?;
                    }
                    _ => return Err(WelcomeError::Malformed),
                }
            }
            b"notifyclientmoved" => {
                row.channel("ctid")?;
            }
            b"notifyclientleftview" => {
                row.number_or_zero("ctid")?;
            }
            _ => return Err(WelcomeError::Unexpected),
        }
        row.number_or_zero("cfid")?;
        row.number_or_zero("reasonid")?;
    }
    Ok(())
}

/// One-use completion attested by the backend on the setup connection.
/// Keep this with its original welcome, sequence and attempt until admission.
pub struct Completed {
    witness: Witness,
    token: SetupToken,
    sequence: NonZeroU64,
    local_slot: NonZeroU16,
    commands: Arc<Vec<String>>,
}

impl Drop for Completed {
    fn drop(&mut self) {
        // A display lookup can temporarily keep the rows alive after their
        // one-use owner is gone, including during a nested observation.
        self.witness.invalidate();
    }
}

/// Display only. These names can be a subset even when only self is visible.
/// Discard the sample on the next input or loss of the original setup.
pub struct ObservedOccupants {
    pub channel: ChannelId,
    pub sequence: NonZeroU64,
    pub occupants: Vec<ObservedOccupant>,
}

impl std::fmt::Debug for ObservedOccupants {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ObservedOccupants(<redacted>)")
    }
}

#[derive(Debug)]
pub struct ObservedOccupant {
    pub name: DisplayName,
    pub is_local: bool,
}

impl Welcome {
    /// Enable initial observations. Publishing a roster additionally requires
    /// an independently attested boundary and this decoder through admission.
    pub fn with_members(token: SetupToken) -> Self {
        Self {
            members: Some(Collector::new()),
            ..Self::new(token)
        }
    }

    /// Sample only on a settled authenticated login with its original token,
    /// latest command sequence and trusted UID lookup for this same connection.
    /// Requires contiguous input from initserver and a confirmed local entry.
    /// After a boundary the one-use completion must still own the rows.
    /// No completeness, slot bindings, speaker identity or permissions follow.
    /// Sampling neither consumes the batch nor supplies a completion boundary.
    pub fn observed_occupants(
        &self,
        source: SetupToken,
        sequence: NonZeroU64,
        local_member: MemberId,
        lookup: impl FnMut(&str) -> Option<MemberId>,
    ) -> Option<ObservedOccupants> {
        let members = self.members.as_ref()?;
        if source != self.token
            || sequence.get() != members.last
            || !members.contiguous
            || !members.witness.valid()
        {
            return None;
        }
        let channel = members.joined?;
        let local_slot = members.local_slot?;
        // A boundary may already have transferred the rows to Completed.
        // Never extend their lifetime beyond the handoff just for display.
        let completed = members.completed.upgrade();
        let commands = members
            .rows
            .as_ref()
            .map(|rows| &rows.commands)
            .or(completed.as_deref())?;
        let payloads: Vec<_> = commands.iter().map(String::as_bytes).collect();
        let mut ids = BTreeSet::new();
        let mut uids = BTreeSet::new();
        let mut occupants = Vec::new();
        decoder::visit_enter_view(
            &payloads,
            local_slot,
            local_member,
            lookup,
            |slot, member, uid| {
                if !members.rooms.contains(&member.channel)
                    || !ids.insert(member.id)
                    || !uids.insert(uid)
                {
                    return Err(decoder::Error::Malformed);
                }
                if member.channel == channel {
                    occupants.push(ObservedOccupant {
                        name: member.name,
                        is_local: slot == local_slot,
                    });
                }
                Ok(())
            },
        )
        .ok()?;
        if !occupants.iter().any(|row| row.is_local) || !members.witness.valid() {
            return None;
        }
        Some(ObservedOccupants {
            channel,
            sequence,
            occupants,
        })
    }

    /// Assign each command its original sequence on the setup connection.
    /// Use this sequence when queueing any resulting `Step::incoming`.
    /// Until the independent boundary, post-tree entries extend the batch.
    /// Remote moves, departures and later entries revoke only the optional view.
    pub fn receive_ordered(
        &mut self,
        source: SetupToken,
        sequence: NonZeroU64,
        command: &[u8],
    ) -> Result<Step, WelcomeError> {
        if source != self.token {
            return Err(WelcomeError::Stale);
        }
        if let Some(members) = &mut self.members {
            if members.joined.is_some() {
                let name = command_name(command);
                if !members.boundary_seen && name == ENTER {
                    check_entry_targets(command, members.local_slot)
                        .inspect_err(|_| members.invalidate())?;
                    members.observe(sequence, command);
                    return Ok(Step::Collecting);
                }
                members.invalidate();
                // A completed member view can go stale while login drains its
                // final receipt. Only a proven remote change preserves placement.
                if matches!(name, ENTER | b"notifyclientmoved" | b"notifyclientleftview") {
                    remote_change(command, members.local_slot.ok_or(WelcomeError::Unexpected)?)?;
                    return Ok(Step::Collecting);
                }
                return Err(WelcomeError::Finished);
            }
        }

        let mut step = self
            .decode(command)
            .inspect_err(|_| self.invalidate_member_view(source))?;
        if let Some(members) = &mut self.members {
            members.observe(sequence, command);
            match &mut step {
                Step::Admitted(_) => {
                    members.local_slot = self.pending.as_ref().and_then(|pending| pending.assigned);
                }
                Step::Complete(view) => {
                    members.joined = Some(view.channel);
                    if members.witness.valid() {
                        members.rooms.extend(view.names.keys().copied());
                        view.member_origin = Some(Origin {
                            witness: members.witness.clone(),
                            sequence,
                        });
                    }
                }
                Step::Collecting => {}
            }
        }
        Ok(step)
    }

    /// Called only by the authenticated backend at an independently known
    /// completed visibility boundary. The sequence belongs to that boundary.
    /// `channellistfinished`, entry counts and arrival timing provide no proof.
    pub fn complete_member_view(
        &mut self,
        source: SetupToken,
        sequence: NonZeroU64,
    ) -> Result<Completed, Error> {
        if source != self.token {
            return Err(Error::Stale);
        }
        let members = self.members.as_mut().ok_or(Error::Incomplete)?;
        members.boundary_seen = true;
        if members.advance(sequence) {
            if let (Some(local_slot), Some(rows)) = (members.local_slot, members.rows.take()) {
                if rows.slots.contains(&local_slot) {
                    let commands = Arc::new(rows.commands);
                    members.completed = Arc::downgrade(&commands);
                    return Ok(Completed {
                        witness: members.witness.clone(),
                        token: source,
                        sequence,
                        local_slot,
                        commands,
                    });
                }
            }
        }
        members.invalidate();
        Err(Error::Incomplete)
    }

    /// Revoke membership evidence at origin before queueing any notification
    /// that invalidates the initial batch, including during context binding.
    /// Use for a gap, interruption, placement or visibility change that the
    /// decoder does not process. Work tagged with another token is ignored.
    pub fn invalidate_member_view(&mut self, source: SetupToken) {
        if source == self.token {
            if let Some(members) = &mut self.members {
                members.invalidate();
            }
        }
    }
}

/// Membership evidence stamped at first admission to an issued Control context.
pub struct Admitted {
    members: Completed,
    stamp: Stamp,
    tree_sequence: NonZeroU64,
}

impl Admitted {
    /// Consume the admitted baseline through the roster's normal decoder.
    /// The original cursor becomes ineligible after any Control revision or
    /// driver frame advances. Never retag a delayed baseline.
    pub fn publish<B: Backend, C: Clock, A: AudioSource, K: Clock>(
        self,
        driver: &RefCell<Driver<B, C>>,
        control: &Control<&RefCell<Driver<B, C>>, A, K>,
        roster: &mut Roster,
        local_member: MemberId,
        lookup: impl FnMut(&str) -> Option<MemberId>,
    ) -> Result<Stamp, Error> {
        let port = driver.try_borrow().map_err(|_| Error::Stale)?;
        let snapshot = control.snapshot();
        if snapshot.cursor() != self.stamp.cursor || !self.current(&port, snapshot) {
            return Err(Error::Stale);
        }
        let committed = roster
            .replace_from_enter_view_if(
                control,
                EnterViewBatch {
                    stamp: self.stamp,
                    local_slot: self.members.local_slot,
                    local_member,
                },
                self.members
                    .commands
                    .iter()
                    .map(|payload| EnterViewCommand {
                        stamp: self.stamp,
                        payload: payload.as_bytes(),
                    }),
                lookup,
                // Control and the driver stay borrowed while the lookup can revoke the witness.
                || self.members.witness.valid(),
            )
            .map_err(Error::Roster)?;
        committed.then_some(self.stamp).ok_or(Error::Stale)
    }

    fn current<B: Backend, C: Clock>(&self, driver: &Driver<B, C>, snapshot: Snapshot) -> bool {
        self.members.witness.valid()
            && driver.setup_token == Some(self.members.token)
            && driver.owner == Some(snapshot.context)
            && driver.sequence == self.tree_sequence.get()
            && snapshot.view.phase == Phase::Ready
            && matches!(&driver.state, State::Ready(writes, _) if writes.prefetched.is_empty())
    }
}

pub struct Ready<'a, B: Backend, C: Clock, A: AudioSource, K: Clock> {
    pub control: Control<&'a RefCell<Driver<B, C>>, A, K>,
    pub members: Option<Admitted>,
}

impl<B: Backend, C: Clock> Driver<B, C> {
    /// Admit the existing welcome through `ready`. Unusable member evidence
    /// leaves normal channel admission and Control permissions unchanged.
    pub fn ready_with_members<'a, A: AudioSource, K: Clock>(
        driver: &'a RefCell<Self>,
        candidate: Context,
        keys: &impl KeyPort,
        audio: A,
        clock: K,
        members: Option<Completed>,
    ) -> Result<Ready<'a, B, C, A, K>, ControlError> {
        let pending = Self::member_handoff(driver, candidate, members)?;
        let control = Self::ready(driver, candidate, keys, audio, clock)?;
        let members = Self::stamp_members(driver, control.snapshot(), pending);
        Ok(Ready { control, members })
    }

    /// Use the same admission path on reconnect and create a new roster for
    /// the newly issued context before publishing the returned baseline.
    pub fn reconnect_with_members<A: AudioSource, K: Clock>(
        driver: &RefCell<Self>,
        candidate: Context,
        keys: &impl KeyPort,
        control: &mut Control<&RefCell<Self>, A, K>,
        members: Option<Completed>,
    ) -> Result<Option<Admitted>, ControlError> {
        let pending = Self::member_handoff(driver, candidate, members)?;
        Self::reconnect(driver, candidate, keys, control)?;
        Ok(Self::stamp_members(driver, control.snapshot(), pending))
    }

    fn member_handoff(
        driver: &RefCell<Self>,
        candidate: Context,
        members: Option<Completed>,
    ) -> Result<Option<(Completed, NonZeroU64)>, ControlError> {
        let Some(members) = members else {
            return Ok(None);
        };
        let port = driver.try_borrow().map_err(|_| ControlError::Busy)?;
        let State::AwaitingControl(_, Some(view), ..) = &port.state else {
            return Ok(None);
        };
        let origin = view.member_origin.as_ref().filter(|origin| {
            port.last == Some(candidate)
                && view.token == members.token
                && origin.witness == members.witness
                && origin.sequence.get() == port.sequence
                && members.sequence != origin.sequence
        });
        Ok(origin.map(|origin| (members, origin.sequence)))
    }

    fn stamp_members(
        driver: &RefCell<Self>,
        snapshot: Snapshot,
        pending: Option<(Completed, NonZeroU64)>,
    ) -> Option<Admitted> {
        let (members, tree_sequence) = pending?;
        let admitted = Admitted {
            stamp: Stamp {
                cursor: snapshot.cursor(),
                sequence: members.sequence,
            },
            members,
            tree_sequence,
        };
        admitted
            .current(&driver.borrow(), snapshot)
            .then_some(admitted)
    }
}
