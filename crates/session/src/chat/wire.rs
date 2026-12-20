//! Classic channel text for an authenticated, serialized transport adapter.

use super::{settled_channel, Chat, Incoming, Payloads, Scope, MAX_TEXT_BYTES};
use crate::control::{self, Command, Context, Control, Intent, Target};
use crate::ports::{AudioSource, Clock, Transport};
use crate::roster::{Roster, Stamp, MAX_NAME_BYTES};
use crate::ChannelId;
use std::borrow::Cow;
use std::num::{NonZeroU16, NonZeroU64};

pub mod outcome;

#[cfg(test)]
mod roster_tests;
#[cfg(test)]
mod tests;

const SEND_PREFIX: &str = "sendtextmessage targetmode=2 msg=";
const NOTIFY_PREFIX: &str = "notifytextmessage ";
const MAX_UID_BYTES: usize = 256;
const MAX_NOTIFICATION_BYTES: usize =
    NOTIFY_PREFIX.len() + 96 + 2 * (MAX_NAME_BYTES + MAX_TEXT_BYTES + MAX_UID_BYTES);

const ESCAPES: &[(char, char)] = &[
    (' ', 's'),
    ('|', 'p'),
    ('/', '/'),
    ('\\', '\\'),
    ('\u{7}', 'a'),
    ('\u{8}', 'b'),
    ('\u{c}', 'f'),
    ('\n', 'n'),
    ('\r', 'r'),
    ('\t', 't'),
    ('\u{b}', 'v'),
];

/// A sample of one settled channel from the serialized Control and Chat owner.
/// Refresh after placement or membership changes. A receive-only route is valid.
#[derive(Clone, Copy)]
pub struct ChannelRoute {
    context: Context,
    channel: ChannelId,
    scope: Scope,
    can_send: bool,
    membership_sequence: Option<NonZeroU64>,
}

impl ChannelRoute {
    pub fn capture<T: Transport, A: AudioSource, C: Clock>(
        chat: &mut Chat,
        control: &Control<T, A, C>,
    ) -> Option<Self> {
        let snapshot = control.snapshot();
        let channel = settled_channel(snapshot.view)?;
        let scope = chat.sync(control).ok()?;
        Some(Self {
            context: snapshot.context,
            channel,
            scope,
            can_send: chat.can_send_channel(scope),
            membership_sequence: chat
                .access
                .as_ref()
                .map(|access| access.membership_sequence),
        })
    }

    pub fn context(self) -> Context {
        self.context
    }

    pub fn channel(self) -> ChannelId {
        self.channel
    }

    pub fn scope(self) -> Scope {
        self.scope
    }

    pub fn can_send(self) -> bool {
        self.can_send
    }

    /// The sequence of the valid Chat membership snapshot at capture time.
    pub fn membership_sequence(self) -> Option<NonZeroU64> {
        self.membership_sequence
    }
}

/// Take the exact, authorized payload once during `Transport::enqueue` and
/// pass an encoded command to a synchronous writer on the same connection.
/// Encoding must succeed before the handoff is taken.
/// Reserve capacity first. Supply live adapter placement, using `None` while
/// a move is pending or placement is unknown. The writer must use the bytes
/// within this call and leave completion to the normal Control receipt path.
pub fn write_channel_text(
    payloads: &Payloads,
    command: Command,
    context: Context,
    channel: Option<ChannelId>,
    write: impl FnOnce(&[u8]) -> Result<(), control::Error>,
) -> Result<(), control::Error> {
    let encoded = take_channel_text(payloads, command, context, channel, Ok)?;
    write(encoded.as_bytes())
}

fn take_channel_text<R>(
    payloads: &Payloads,
    command: Command,
    context: Context,
    channel: Option<ChannelId>,
    prepare: impl FnOnce(String) -> Result<R, control::Error>,
) -> Result<R, control::Error> {
    if command.schema != control::SCHEMA {
        return Err(control::Error::Schema);
    }
    if command.context != context {
        return Err(control::Error::Stale);
    }
    let Intent::Send {
        target: Target::Channel(target),
        ..
    } = command.intent
    else {
        return Err(control::Error::WrongTarget);
    };
    if channel.ok_or(control::Error::NotReady)? != target {
        return Err(control::Error::WrongTarget);
    }
    let (_, prepared) = payloads.take_prepared(command, |payload| {
        prepare(encode_channel_text(payload.text())?)
    })?;
    Ok(prepared)
}

fn encode_channel_text(text: &str) -> Result<String, control::Error> {
    let mut encoded = String::with_capacity(SEND_PREFIX.len() + text.len());
    encoded.push_str(SEND_PREFIX);
    for ch in text.chars() {
        if let Some((_, escaped)) = ESCAPES.iter().find(|(plain, _)| *plain == ch) {
            encoded.push('\\');
            encoded.push(*escaped);
        } else if ch.is_control() {
            return Err(control::Error::Unsupported);
        } else {
            encoded.push(ch);
        }
    }
    Ok(encoded)
}

/// A complete, ordered notification from the authenticated connection.
/// Preserve its original connection, placement and chat sequence if queued.
pub struct AuthenticatedNotification<'a> {
    pub context: Context,
    pub scope: Scope,
    pub sequence: NonZeroU64,
    pub bytes: &'a [u8],
}

/// A channel notification paired with the roster evidence at authenticated ingress.
pub struct RosterChannelNotification<'a> {
    notification: AuthenticatedNotification<'a>,
    stamp: Option<Stamp>,
}

impl<'a> RosterChannelNotification<'a> {
    /// Pair the incoming notification with the original stamp of the completed
    /// enter view covering it. Use `None` if no such view is authoritative.
    /// Queue this value as a unit and preserve the stamp through delivery.
    pub fn at_ingress(notification: AuthenticatedNotification<'a>, stamp: Option<Stamp>) -> Self {
        Self {
            notification,
            stamp,
        }
    }
}

/// Identity established by the adapter for a slot at the original event.
pub struct SlotIdentity<'a> {
    pub chat_uid: NonZeroU64,
    /// The exact server UID from the authoritative slot assignment, if known.
    pub wire_uid: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Chat(super::Error),
    UnexpectedCommand,
    WrongMode,
    Malformed,
    Limit,
    UnmappedSender,
}

/// Route a single notification through the chat projection. The trusted
/// lookup resolves the transient slot to the stable chat UID in effect at
/// the original scope and sequence. Return `None` for ambiguous or missing
/// evidence, including a slot reused since the notification was received.
/// If the notification claims an invoker UID, it must exactly match the
/// authoritative `wire_uid` returned for that slot.
/// An in-scope notification consumes its sequence even if decoding or sender
/// validation fails. A gap clears membership before a lookup can run.
pub fn receive_channel_text<'slots, T: Transport, A: AudioSource, C: Clock>(
    chat: &mut Chat,
    control: &Control<T, A, C>,
    notification: AuthenticatedNotification<'_>,
    resolve: impl FnOnce(Scope, NonZeroU64, NonZeroU16) -> Option<SlotIdentity<'slots>>,
) -> Result<(), Error> {
    let (channel, decoded) = begin_channel_text(chat, control, &notification)?;
    let sender = resolve(notification.scope, notification.sequence, decoded.slot)
        .ok_or(Error::UnmappedSender)?;
    project_channel_text(chat, &notification, channel, decoded, sender)
}

/// Route channel text using the authenticated enter-view binding captured at
/// ingress. The adapter supplies Chat membership and permissions separately.
pub fn receive_roster_channel_text<T: Transport, A: AudioSource, C: Clock>(
    chat: &mut Chat,
    control: &Control<T, A, C>,
    roster: &mut Roster,
    event: RosterChannelNotification<'_>,
) -> Result<(), Error> {
    let RosterChannelNotification {
        notification,
        stamp,
    } = event;
    if stamp.is_some_and(|stamp| {
        stamp.cursor.context != notification.context
            || stamp.cursor.schema != notification.scope.boundary.schema
    }) {
        return Err(Error::Chat(control::Error::Stale.into()));
    }
    let (channel, decoded) = begin_channel_text(chat, control, &notification)?;
    let stamp = stamp.ok_or(Error::UnmappedSender)?;
    let view = roster
        .snapshot(control)
        .map_err(|_| Error::UnmappedSender)?;
    let membership = view.membership.ok_or(Error::UnmappedSender)?;
    if view.channel != channel || chat.local != Some(membership.local.0) {
        return Err(Error::Chat(super::Error::InvalidMembership));
    }
    let sender = roster
        .resolve_slot(control, stamp, decoded.slot)
        .filter(|sender| sender.member.channel == channel)
        .ok_or(Error::UnmappedSender)?;
    project_channel_text(
        chat,
        &notification,
        channel,
        decoded,
        SlotIdentity {
            chat_uid: sender.member.id.0,
            wire_uid: Some(sender.server_uid()),
        },
    )
}

fn begin_channel_text<'a, T: Transport, A: AudioSource, C: Clock>(
    chat: &mut Chat,
    control: &Control<T, A, C>,
    notification: &AuthenticatedNotification<'a>,
) -> Result<(ChannelId, DecodedNotification<'a>), Error> {
    if notification.context != notification.scope.boundary.context {
        return Err(Error::Chat(control::Error::Stale.into()));
    }
    let channel = chat
        .begin_receive(control, notification.scope, notification.sequence)
        .map_err(Error::Chat)?;
    Ok((channel, decode_notification(notification.bytes)?))
}

fn project_channel_text(
    chat: &mut Chat,
    notification: &AuthenticatedNotification<'_>,
    channel: ChannelId,
    decoded: DecodedNotification<'_>,
    sender: SlotIdentity<'_>,
) -> Result<(), Error> {
    if decoded
        .claimed_uid
        .as_deref()
        .is_some_and(|claim| sender.wire_uid != Some(claim))
    {
        return Err(Error::UnmappedSender);
    }
    chat.project_incoming(
        notification.scope,
        channel,
        notification.sequence,
        Incoming {
            sender: sender.chat_uid,
            recipient: Target::Channel(channel),
            text: &decoded.message,
            echo: None,
        },
    )
    .map_err(Error::Chat)
}

struct DecodedNotification<'a> {
    slot: NonZeroU16,
    message: Cow<'a, str>,
    claimed_uid: Option<Cow<'a, str>>,
}

fn decode_notification(bytes: &[u8]) -> Result<DecodedNotification<'_>, Error> {
    if bytes.len() > MAX_NOTIFICATION_BYTES {
        return Err(Error::Limit);
    }
    let input = std::str::from_utf8(bytes).map_err(|_| Error::Malformed)?;
    let fields = input
        .strip_prefix(NOTIFY_PREFIX)
        .ok_or(Error::UnexpectedCommand)?;
    if fields.contains('|') || fields.chars().any(char::is_control) {
        return Err(Error::Malformed);
    }

    let (mut mode, mut message, mut invoker, mut name) = (None, None, None, None);
    let mut uid = None;
    let mut timestamp = None;
    for field in fields.split(' ') {
        let (key, value) = field.split_once('=').ok_or(Error::Malformed)?;
        let entry = match key {
            "targetmode" => &mut mode,
            "msg" => &mut message,
            "invokerid" => &mut invoker,
            "invokername" => &mut name,
            "invokeruid" => &mut uid,
            "timestamp" => &mut timestamp,
            _ => return Err(Error::Malformed),
        };
        if entry.replace(value).is_some() {
            return Err(Error::Malformed);
        }
    }
    let (Some(mode), Some(message), Some(invoker), Some(name)) = (mode, message, invoker, name)
    else {
        return Err(Error::Malformed);
    };
    if mode != "2" {
        return Err(Error::WrongMode);
    }
    if message.is_empty()
        || invoker.starts_with('0')
        || !invoker.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(Error::Malformed);
    }
    let slot = invoker
        .parse::<NonZeroU16>()
        .map_err(|_| Error::Malformed)?;
    if timestamp.is_some_and(|value| {
        !value.bytes().all(|b| b.is_ascii_digit()) || value.parse::<u64>().is_err()
    }) {
        return Err(Error::Malformed);
    }
    decode_field(name, MAX_NAME_BYTES)?;
    let message = decode_field(message, MAX_TEXT_BYTES)?;
    let claimed_uid = uid
        .map(|value| decode_field(value, MAX_UID_BYTES))
        .transpose()?;
    if claimed_uid.as_deref().is_some_and(|value| {
        value.is_empty()
            || value
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
    }) {
        return Err(Error::Malformed);
    }
    Ok(DecodedNotification {
        slot,
        message,
        claimed_uid,
    })
}

fn decode_field(value: &str, limit: usize) -> Result<Cow<'_, str>, Error> {
    let decoded = if value.contains('\\') {
        let mut decoded = String::with_capacity(value.len());
        let mut chars = value.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                let next = chars.next().ok_or(Error::Malformed)?;
                let (plain, _) = ESCAPES
                    .iter()
                    .find(|(_, escaped)| *escaped == next)
                    .ok_or(Error::Malformed)?;
                decoded.push(*plain);
            } else {
                decoded.push(ch);
            }
        }
        Cow::Owned(decoded)
    } else {
        Cow::Borrowed(value)
    };
    if decoded.len() > limit {
        return Err(Error::Limit);
    }
    Ok(decoded)
}
