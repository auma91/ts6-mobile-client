//! Decode authenticated TeamSpeak client-entry notifications at a completed view boundary.

use super::{
    DisplayName, Member, MemberId, Roster, SlotBinding, SlotBindings, Stamp, TalkPower,
    MAX_MEMBERS, MAX_NAME_BYTES,
};
use crate::control::Control;
use crate::ports::{AudioSource, Clock, Transport};
use crate::ChannelId;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU16;

#[cfg(test)]
mod tests;

// Apply local limits to all payloads and rows, including query clients.
const MAX_COMMAND_BYTES: usize = 64 * 1024;
const MAX_BATCH_BYTES: usize = 8 * 1024 * 1024;
const MAX_FIELDS: usize = 512;

/// One authoritative snapshot of visible membership, including the local user.
/// Capture the stamp after related Control updates. Obtain the local slot from
/// the same authenticated connection and the local member from the identity map.
pub struct EnterViewBatch {
    pub stamp: Stamp,
    pub local_slot: NonZeroU16,
    pub local_member: MemberId,
}

/// A complete ordered command payload associated with its original view batch.
/// Keep commands associated with that batch through any delayed delivery.
pub struct EnterViewCommand<'a> {
    pub stamp: Stamp,
    pub payload: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Roster(super::Error),
    UnexpectedCommand,
    Malformed,
    Limit,
    UnmappedIdentity,
    LocalIdentity,
}

impl Roster {
    /// Publish one authoritative visible baseline through the same checks as
    /// [Roster::replace].
    ///
    /// The adapter authenticates, reassembles and orders commands on one
    /// connection. It must establish a completed initial view or subscription
    /// boundary and assemble the current visible membership, including the local
    /// user and any still-visible members from earlier subscriptions. Reconcile
    /// moves and departures before publishing. A partial welcome or a stream of
    /// incremental entries is insufficient. A syntactically valid subset cannot
    /// prove completeness.
    ///
    /// Keep pending setup data tied to its original connection until admission.
    /// Associate only that connection's current entries with the admitted batch
    /// stamp. Discard obsolete entries and preserve batch tags on delayed work.
    /// A command with a different stamp rejects a newer in-scope batch before
    /// any UID lookup and leaves membership unknown.
    ///
    /// Each UTF-8 payload starts with "notifycliententerview " followed by
    /// pipe-separated rows of space-separated key=value fields. A bare key
    /// represents an empty value. User rows require clid, ctid, client_nickname,
    /// client_type=0 and client_unique_identifier. TeamSpeak escapes are decoded
    /// once. Query rows (client_type=1) have no roster entry.
    ///
    /// The trusted lookup consistently resolves decoded UIDs to stable IDs in
    /// this context. An unresolved user rejects the baseline. The roster keeps
    /// user slot bindings and their decoded UIDs only when the baseline installs.
    /// [Roster::resolve_slot] requires the original batch stamp.
    pub fn replace_from_enter_view<'a, T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &Control<T, A, C>,
        batch: EnterViewBatch,
        commands: impl IntoIterator<Item = EnterViewCommand<'a>>,
        lookup: impl FnMut(&str) -> Option<MemberId>,
    ) -> Result<(), Error> {
        self.replace_from_enter_view_if(control, batch, commands, lookup, || true)
            .map(|_| ())
    }

    /// Returns false when the validated baseline loses its authority at commit.
    /// An in-scope replacement has already retired the old rows in that case.
    pub(crate) fn replace_from_enter_view_if<'a, T: Transport, A: AudioSource, C: Clock>(
        &mut self,
        control: &Control<T, A, C>,
        batch: EnterViewBatch,
        commands: impl IntoIterator<Item = EnterViewCommand<'a>>,
        lookup: impl FnMut(&str) -> Option<MemberId>,
        can_commit: impl FnOnce() -> bool,
    ) -> Result<bool, Error> {
        let current = self
            .begin_replace(control, batch.stamp)
            .map_err(Error::Roster)?;
        // Every command must contain at least one row. Read one extra command
        // to detect excessive batches without exhausting the iterator.
        let mut payloads = Vec::new();
        for command in commands.into_iter().take(MAX_MEMBERS + 1) {
            if command.stamp != batch.stamp {
                return Err(Error::Roster(super::Error::Stale));
            }
            payloads.push(command.payload);
        }
        let (members, slots) = decode(&payloads, &batch, lookup)?;
        let mut replacement = Self::new(control);
        replacement
            .install(
                current,
                batch.stamp,
                batch.local_member,
                &members,
                Some(slots),
            )
            .map_err(Error::Roster)?;
        if !can_commit() {
            return Ok(false);
        }
        self.members = replacement.members;
        Ok(true)
    }
}

fn decode(
    payloads: &[&[u8]],
    batch: &EnterViewBatch,
    lookup: impl FnMut(&str) -> Option<MemberId>,
) -> Result<(Vec<Member>, SlotBindings), Error> {
    let mut slots = SlotBindings {
        stamp: batch.stamp,
        by_slot: BTreeMap::new(),
    };
    let mut members = Vec::new();
    visit_enter_view(
        payloads,
        batch.local_slot,
        batch.local_member,
        lookup,
        |slot, member, server_uid| {
            slots.by_slot.insert(
                slot,
                SlotBinding {
                    member: member.id,
                    server_uid,
                },
            );
            members.push(member);
            Ok(())
        },
    )?;
    Ok((members, slots))
}

// Decode the same bounded rows without manufacturing a completion stamp.
// The caller must discard all visited rows on any error.
pub(crate) fn visit_enter_view(
    payloads: &[&[u8]],
    local_slot: NonZeroU16,
    local_member: MemberId,
    mut lookup: impl FnMut(&str) -> Option<MemberId>,
    mut visit: impl FnMut(NonZeroU16, Member, Box<str>) -> Result<(), Error>,
) -> Result<(), Error> {
    if payloads.len() > MAX_MEMBERS {
        return Err(Error::Limit);
    }
    let mut remaining = MAX_BATCH_BYTES;
    for payload in payloads {
        if payload.len() > MAX_COMMAND_BYTES || payload.len() > remaining {
            return Err(Error::Limit);
        }
        remaining -= payload.len();
    }

    let mut seen_slots = BTreeSet::new();
    for payload in payloads {
        let text = std::str::from_utf8(payload).map_err(|_| Error::Malformed)?;
        if text.is_empty() || text.chars().any(char::is_control) {
            return Err(Error::Malformed);
        }
        let (kind, rows) = text.split_once(' ').unwrap_or((text, ""));
        if kind != "notifycliententerview" {
            return Err(Error::UnexpectedCommand);
        }
        for row in rows.split('|') {
            if seen_slots.len() >= MAX_MEMBERS {
                return Err(Error::Limit);
            }
            if let Some((slot, member, server_uid)) =
                decode_row(row, local_slot, local_member, &mut seen_slots, &mut lookup)?
            {
                visit(slot, member, server_uid)?;
            }
        }
    }
    Ok(())
}

fn decode_row(
    row: &str,
    local_slot: NonZeroU16,
    local_member: MemberId,
    seen_slots: &mut BTreeSet<NonZeroU16>,
    lookup: &mut impl FnMut(&str) -> Option<MemberId>,
) -> Result<Option<(NonZeroU16, Member, Box<str>)>, Error> {
    let fields = Fields::parse(row)?;
    let slot = u16::try_from(fields.number("clid")?)
        .ok()
        .and_then(NonZeroU16::new)
        .ok_or(Error::Malformed)?;
    if !seen_slots.insert(slot) {
        return Err(Error::Malformed);
    }
    let channel = fields.number("ctid")?;
    let nickname = fields.get("client_nickname")?;
    match fields.get("client_type")? {
        "0" => {}
        // Query clients can have ctid=0 and no UID. Their slots still count.
        "1" => return Ok(None),
        _ => return Err(Error::Malformed),
    }
    let channel = ChannelId::new(channel).ok_or(Error::Malformed)?;
    if nickname.len() > MAX_NAME_BYTES {
        return Err(Error::Limit);
    }
    let name = DisplayName::new(nickname).map_err(|_| Error::Malformed)?;
    let uid = fields.get("client_unique_identifier")?;
    if uid.is_empty() || uid.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err(Error::Malformed);
    }
    let id = lookup(uid).ok_or(Error::UnmappedIdentity)?;
    if (slot == local_slot) != (id == local_member) {
        return Err(Error::LocalIdentity);
    }
    Ok(Some((
        slot,
        Member {
            id,
            channel,
            name,
            talk_power: TalkPower::Unknown,
        },
        uid.into(),
    )))
}

struct Fields<'a>(BTreeMap<&'a str, Cow<'a, str>>);

impl<'a> Fields<'a> {
    fn parse(row: &'a str) -> Result<Self, Error> {
        let mut fields = BTreeMap::new();
        for (index, field) in row.split(' ').enumerate() {
            if index >= MAX_FIELDS {
                return Err(Error::Limit);
            }
            let (key, value) = field.split_once('=').unwrap_or((field, ""));
            let mut key_bytes = key.bytes();
            if !key_bytes.next().is_some_and(|b| b.is_ascii_lowercase())
                || !key_bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                || fields.insert(key, unescape(value)?).is_some()
            {
                return Err(Error::Malformed);
            }
        }
        Ok(Self(fields))
    }

    fn get(&self, key: &str) -> Result<&str, Error> {
        self.0.get(key).map(Cow::as_ref).ok_or(Error::Malformed)
    }

    fn number(&self, key: &str) -> Result<u64, Error> {
        let value = self.get(key)?;
        if !value.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Malformed);
        }
        value.parse().map_err(|_| Error::Malformed)
    }
}

fn unescape(value: &str) -> Result<Cow<'_, str>, Error> {
    if !value.contains('\\') {
        return Ok(Cow::Borrowed(value));
    }
    let mut chars = value.chars();
    let mut decoded = String::with_capacity(value.len());
    while let Some(ch) = chars.next() {
        decoded.push(if ch == '\\' {
            match chars.next() {
                Some('s') => ' ',
                Some('p') => '|',
                Some(c @ ('/' | '\\')) => c,
                Some('a') => '\u{7}',
                Some('b') => '\u{8}',
                Some('f') => '\u{c}',
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some('v') => '\u{b}',
                _ => return Err(Error::Malformed),
            }
        } else {
            ch
        });
    }
    Ok(Cow::Owned(decoded))
}
