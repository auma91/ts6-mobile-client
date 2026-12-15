//! Decode the channel portion of an authenticated TeamSpeak welcome.
//!
//! One decoder per connection. The backend supplies complete, ordered, decrypted
//! command payloads and the token captured at registration. Peer verification,
//! login, error notifications, transport sequencing and timeouts stay with the
//! backend and driver. This decoder never sends data or grants talk permission.

use super::{Incoming, SetupToken};
use crate::control::Room;
use crate::roster::DisplayName;
use crate::ChannelId;
use std::collections::BTreeMap;
use std::num::NonZeroU16;

pub mod members;
pub mod mute;

#[cfg(test)]
mod tests;

// Local resource budgets, not claims about wire maxima.
const MAX_COMMAND: usize = 64 * 1024;
const MAX_WELCOME: usize = 8 * 1024 * 1024;
const MAX_CHANNELS: usize = 4096; // Control::replace_tree
const MAX_FIELDS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Stale,
    Finished,
    Unexpected,
    Malformed,
    Limit,
    HostRequestedQuit,
    SelfLeft,
    MissingPlacement,
    InvalidTree,
}

/// A decoded initserver tied to the connection that received it.
#[derive(Debug, PartialEq, Eq)]
pub struct Admission {
    pub(super) token: SetupToken,
}

#[derive(Debug)]
pub enum Step {
    Admitted(Admission),
    Collecting,
    Complete(InitialView),
}

impl Step {
    /// Move admission and completion into frames with their original setup token.
    pub fn incoming(self) -> Option<Incoming> {
        match self {
            Self::Admitted(admission) => Some(Incoming::WelcomeAdmitted(admission)),
            Self::Collecting => None,
            Self::Complete(view) => Some(Incoming::Welcome(view)),
        }
    }
}

/// A complete parent-first tree. No password, server metadata or client names
/// are retained. The channel display names use the roster's redacted Debug.
#[derive(Debug, PartialEq, Eq)]
pub struct InitialView {
    pub(super) token: SetupToken,
    pub(super) channel: ChannelId,
    pub(super) rooms: Vec<Room>,
    pub(super) names: BTreeMap<ChannelId, DisplayName>,
    member_origin: Option<members::Origin>,
    mute_slot: Option<std::sync::Arc<mute::OwnSlot>>,
}

pub struct Welcome {
    token: SetupToken,
    pending: Option<Pending>,
    members: Option<members::Collector>,
    mute_origin: Option<std::sync::Arc<mute::OwnSlot>>,
}

impl Welcome {
    pub fn new(token: SetupToken) -> Self {
        Self {
            token,
            pending: Some(Pending {
                remaining: MAX_WELCOME,
                ..Pending::default()
            }),
            members: None,
            mute_origin: None,
        }
    }

    /// A stale callback never affects the new attempt. Every other error is
    /// terminal. Stop setup and release the connection (including a best-effort
    /// quit on HostRequestedQuit). Never publish a partial channel tree.
    pub fn receive(&mut self, source: SetupToken, command: &[u8]) -> Result<Step, Error> {
        if self.token != source {
            return Err(Error::Stale);
        }
        if let Some(members) = &mut self.members {
            members.invalidate();
        }
        self.decode(command)
    }

    /// Read the transport slot on `Step::Admitted` from this setup's decoder.
    /// A failed or completed welcome no longer supplies an assignment.
    pub fn assigned_client_id(&self, source: SetupToken) -> Result<NonZeroU16, Error> {
        if self.token != source {
            return Err(Error::Stale);
        }
        self.pending
            .as_ref()
            .ok_or(Error::Finished)?
            .assigned
            .ok_or(Error::Unexpected)
    }

    fn decode(&mut self, command: &[u8]) -> Result<Step, Error> {
        let mut pending = self.pending.take().ok_or(Error::Finished)?;
        let step = pending.apply(self.token, command)?;
        if let Step::Complete(view) = &step {
            self.mute_origin = view.mute_slot.clone();
        } else {
            self.pending = Some(pending);
        }
        Ok(step)
    }
}

// channel_order is the ID of the previous sibling, not its numeric rank.
type Position = (Option<ChannelId>, Option<ChannelId>);

#[derive(Default)]
struct Pending {
    remaining: usize,
    assigned: Option<NonZeroU16>,
    placement: Option<ChannelId>,
    successors: BTreeMap<Position, Room>,
    names: BTreeMap<ChannelId, DisplayName>,
}

impl Pending {
    fn apply(&mut self, token: SetupToken, bytes: &[u8]) -> Result<Step, Error> {
        if bytes.len() > MAX_COMMAND || bytes.len() > self.remaining {
            return Err(Error::Limit);
        }
        self.remaining -= bytes.len();
        let line = std::str::from_utf8(bytes).map_err(|_| Error::Malformed)?;
        if line.chars().any(char::is_control) {
            return Err(Error::Malformed);
        }
        let (command, body) = line.split_once(' ').unwrap_or((line, ""));
        if self.assigned.is_none() {
            if command != "initserver" || body.contains('|') {
                return Err(Error::Unexpected);
            }
            let row = Fields::parse(body)?;
            let mode = row.number_or_zero("virtualserver_hostmessage_mode")?;
            if mode == 3 {
                return Err(Error::HostRequestedQuit);
            }
            if mode > 3 {
                return Err(Error::Malformed);
            }
            self.assigned = Some(row.client("aclid")?);
            return Ok(Step::Admitted(Admission { token }));
        }
        if command == "channellistfinished" && body.trim().is_empty() {
            return self.finish(token).map(Step::Complete);
        }
        for record in body.split('|') {
            let row = Fields::parse(record)?;
            match command {
                "channellist" => self.add_room(row)?,
                "notifycliententerview" | "notifyclientmoved" | "notifyclientleftview" => {
                    if Some(row.client("clid")?) != self.assigned {
                        continue;
                    }
                    if command == "notifyclientleftview" {
                        return Err(Error::SelfLeft);
                    }
                    // One self-entry establishes placement. Only a move can
                    // replace it before the server finishes its welcome.
                    if (command == "notifyclientmoved") != self.placement.is_some() {
                        return Err(Error::Unexpected);
                    }
                    if row.number_or_zero("client_type")? != 0 {
                        return Err(Error::Malformed);
                    }
                    self.placement = Some(row.channel("ctid")?);
                }
                _ => return Err(Error::Unexpected),
            }
        }
        Ok(Step::Collecting)
    }

    fn add_room(&mut self, row: Fields<'_>) -> Result<(), Error> {
        if self.names.len() >= MAX_CHANNELS {
            return Err(Error::Limit);
        }
        let id = row.channel("cid")?;
        let parent = ChannelId::new(row.number("cpid")?);
        let previous = ChannelId::new(row.number("channel_order")?);
        let locked = match row.get("channel_flag_password")? {
            "0" => false,
            "1" => true,
            _ => return Err(Error::Malformed),
        };
        let name = decode_name(row.get("channel_name")?)?;
        let room = Room {
            id,
            parent,
            locked,
            visible: None,
        };
        if self.names.insert(id, name).is_some()
            || self.successors.insert((parent, previous), room).is_some()
        {
            return Err(Error::InvalidTree);
        }
        Ok(())
    }

    fn finish(&mut self, token: SetupToken) -> Result<InitialView, Error> {
        let channel = self.placement.ok_or(Error::MissingPlacement)?;
        if !self.names.contains_key(&channel) {
            return Err(Error::MissingPlacement);
        }

        // Iterative pre-order. Remove each edge once. Unreachable edges mean a
        // missing parent, an invalid predecessor or a cycle. Never guess order.
        let mut rooms = Vec::with_capacity(self.names.len());
        let mut stack = vec![(None, None)];
        while let Some(position) = stack.pop() {
            if let Some(room) = self.successors.remove(&position) {
                stack.push((room.parent, Some(room.id)));
                stack.push((Some(room.id), None));
                rooms.push(room);
            }
        }
        if !self.successors.is_empty() {
            return Err(Error::InvalidTree);
        }
        Ok(InitialView {
            token,
            channel,
            rooms,
            names: std::mem::take(&mut self.names),
            member_origin: None,
            mute_slot: Some(std::sync::Arc::new(mute::OwnSlot(
                self.assigned.ok_or(Error::MissingPlacement)?,
            ))),
        })
    }
}

struct Fields<'a>(BTreeMap<&'a str, &'a str>);

impl<'a> Fields<'a> {
    fn parse(record: &'a str) -> Result<Self, Error> {
        let mut fields = BTreeMap::new();
        for part in record.split_ascii_whitespace() {
            if fields.len() >= MAX_FIELDS {
                return Err(Error::Limit);
            }
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            if key.is_empty() || fields.insert(key, value).is_some() {
                return Err(Error::Malformed);
            }
        }
        Ok(Self(fields))
    }

    fn get(&self, key: &str) -> Result<&'a str, Error> {
        self.0.get(key).copied().ok_or(Error::Malformed)
    }

    fn number(&self, key: &str) -> Result<u64, Error> {
        let text = self.get(key)?;
        if !text.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Malformed);
        }
        text.parse().map_err(|_| Error::Malformed)
    }

    fn number_or_zero(&self, key: &str) -> Result<u64, Error> {
        if self.0.contains_key(key) {
            self.number(key)
        } else {
            Ok(0)
        }
    }

    fn channel(&self, key: &str) -> Result<ChannelId, Error> {
        ChannelId::new(self.number(key)?).ok_or(Error::Malformed)
    }

    fn client(&self, key: &str) -> Result<NonZeroU16, Error> {
        let id = u16::try_from(self.number(key)?).map_err(|_| Error::Malformed)?;
        NonZeroU16::new(id).ok_or(Error::Malformed)
    }
}

fn decode_name(raw: &str) -> Result<DisplayName, Error> {
    let mut chars = raw.chars();
    let mut name = String::new();
    while let Some(ch) = chars.next() {
        let decoded = if ch == '\\' {
            match chars.next() {
                Some('s') => ' ',
                Some('p') => '|',
                Some(c @ ('/' | '\\')) => c,
                _ => return Err(Error::Malformed),
            }
        } else {
            ch
        };
        name.push(decoded);
        if name.len() > crate::roster::MAX_NAME_BYTES {
            return Err(Error::Limit);
        }
    }
    DisplayName::new(&name).map_err(|_| Error::Malformed)
}
