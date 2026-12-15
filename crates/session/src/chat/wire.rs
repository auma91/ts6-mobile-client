//! Classic channel text for an authenticated, serialized transport adapter.

use super::{Chat, Incoming, Payloads, Scope, MAX_TEXT_BYTES};
use crate::control::{self, Command, Context, Control, Intent, Target};
use crate::ports::{AudioSource, Clock, Transport};
use crate::roster::MAX_NAME_BYTES;
use crate::ChannelId;
use std::borrow::Cow;
use std::num::{NonZeroU16, NonZeroU64};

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
    let (_, encoded) =
        payloads.take_prepared(command, |payload| encode_channel_text(payload.text()))?;
    write(encoded.as_bytes())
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
    let AuthenticatedNotification {
        context,
        scope,
        sequence,
        bytes,
    } = notification;
    if context != scope.boundary.context {
        return Err(Error::Chat(control::Error::Stale.into()));
    }
    let channel = chat
        .begin_receive(control, scope, sequence)
        .map_err(Error::Chat)?;
    let decoded = decode_notification(bytes)?;
    let sender = resolve(scope, sequence, decoded.slot).ok_or(Error::UnmappedSender)?;
    if decoded
        .claimed_uid
        .as_deref()
        .is_some_and(|claim| sender.wire_uid != Some(claim))
    {
        return Err(Error::UnmappedSender);
    }
    chat.project_incoming(
        scope,
        channel,
        sequence,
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
