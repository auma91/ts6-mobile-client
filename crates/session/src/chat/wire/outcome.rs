//! Correlate classic channel text outcomes on the original authenticated setup.

use super::{decode_field, take_channel_text, Error, Payloads, MAX_TEXT_BYTES};
use crate::control::{self, Command, Context, Update, RECEIPT_CAPACITY};
use crate::transport::{Frame, Incoming, SetupToken};
use crate::ChannelId;
use std::collections::BTreeMap;
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::{Arc, Weak};

mod quit;
pub use quit::QuitDrain;

#[cfg(test)]
mod tests;

const MAX_OUTCOME_BYTES: usize = 2 * MAX_TEXT_BYTES + 64;

/// One allocator for every command using `return_code` on this setup.
/// Create it once and keep it with the connection until release, including
/// across callback registration changes. Other commands reserve their codes
/// here and own their own correlation records.
pub struct CommandOutcomes {
    setup: SetupToken,
    context: Option<Context>,
    last_code: u32,
    pending: BTreeMap<NonZeroU32, Pending>,
}

struct Pending {
    command: Command,
    live: Weak<()>,
}

/// Keep this in the backend request handle. Dropping it retires correlation
/// on cancellation, completion or teardown.
#[must_use = "retain this handle for the lifetime of the pending write"]
pub struct ChannelTextRequest {
    _live: Arc<()>,
}

/// A complete command payload from authenticated ingress. Preserve the
/// original registration and transport sequence when passing it to the codec.
pub struct AuthenticatedOutcome<'a> {
    pub setup: SetupToken,
    pub context: Context,
    pub sequence: NonZeroU64,
    pub bytes: &'a [u8],
}

impl CommandOutcomes {
    pub fn new(setup: SetupToken) -> Self {
        Self {
            setup,
            context: None,
            last_code: 0,
            pending: BTreeMap::new(),
        }
    }

    /// Register the context issued by Control for this setup. Repeating the
    /// same binding preserves the allocator and pending commands.
    pub fn bind_context(&mut self, context: Context) -> Result<(), control::Error> {
        if self.context.is_some_and(|bound| bound != context) {
            return Err(control::Error::Stale);
        }
        self.context = Some(context);
        Ok(())
    }

    /// Allocate a positive decimal code once, even if its write is abandoned.
    /// Exhaustion rejects further correlated writes on this setup.
    pub fn reserve_code(&mut self) -> Result<NonZeroU32, control::Error> {
        let code = self
            .last_code
            .checked_add(1)
            .and_then(NonZeroU32::new)
            .ok_or(control::Error::Unsupported)?;
        self.last_code = code.get();
        Ok(code)
    }

    /// Reserve write capacity before calling. Authorize the exact staged
    /// command against live placement, append the code as a separate field
    /// and register it before entering the synchronous writer. A writer
    /// error retires the code and leaves the taken payload uncertain.
    pub fn write_channel_text(
        &mut self,
        payloads: &Payloads,
        command: Command,
        channel: Option<ChannelId>,
        write: impl FnOnce(&[u8]) -> Result<(), control::Error>,
    ) -> Result<ChannelTextRequest, control::Error> {
        let context = self.context.ok_or(control::Error::NotReady)?;
        let (encoded, request) =
            take_channel_text(payloads, command, context, channel, |mut encoded| {
                self.pending
                    .retain(|_, entry| entry.live.strong_count() != 0);
                if self.pending.len() >= RECEIPT_CAPACITY {
                    return Err(control::Error::Busy);
                }
                let code = self.reserve_code()?;
                encoded.push_str(" return_code=");
                encoded.push_str(&code.to_string());
                let live = Arc::new(());
                self.pending.insert(
                    code,
                    Pending {
                        command,
                        live: Arc::downgrade(&live),
                    },
                );
                Ok((encoded, ChannelTextRequest { _live: live }))
            })?;
        write(encoded.as_bytes())?;
        Ok(request)
    }

    /// Process in authenticated wire order. An exact live correlation yields
    /// one Driver frame. Invalid or unmatched input does not resolve a request.
    pub fn receive(&mut self, outcome: AuthenticatedOutcome<'_>) -> Result<Option<Frame>, Error> {
        if outcome.setup != self.setup || self.context != Some(outcome.context) {
            return Ok(None);
        }
        let (code, accepted) = decode_outcome(outcome.bytes)?;
        let Some(pending) = self.pending.remove(&code) else {
            return Ok(None);
        };
        if pending.live.strong_count() == 0 {
            return Ok(None);
        }
        Ok(Some(Frame {
            context: pending.command.context,
            sequence: outcome.sequence.get(),
            incoming: Incoming::Update(Update::Ack(pending.command.id, accepted)),
        }))
    }
}

fn decode_outcome(bytes: &[u8]) -> Result<(NonZeroU32, bool), Error> {
    if bytes.len() > MAX_OUTCOME_BYTES {
        return Err(Error::Limit);
    }
    let input = std::str::from_utf8(bytes).map_err(|_| Error::Malformed)?;
    let fields = input
        .strip_prefix("error ")
        .ok_or(Error::UnexpectedCommand)?;
    if fields.contains('|') || fields.chars().any(char::is_control) {
        return Err(Error::Malformed);
    }

    let (mut id, mut message, mut code) = (None, None, None);
    for field in fields.split(' ') {
        let (key, value) = field.split_once('=').ok_or(Error::Malformed)?;
        let entry = match key {
            "id" => &mut id,
            "msg" => &mut message,
            "return_code" => &mut code,
            _ => return Err(Error::Malformed),
        };
        if value.is_empty() || entry.replace(value).is_some() {
            return Err(Error::Malformed);
        }
    }
    let (Some(id), Some(message), Some(code)) = (id, message, code) else {
        return Err(Error::Malformed);
    };
    if code.starts_with('0')
        || ![id, code]
            .iter()
            .all(|v| v.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(Error::Malformed);
    }
    let id = id.parse::<u32>().map_err(|_| Error::Malformed)?;
    let code = code.parse::<NonZeroU32>().map_err(|_| Error::Malformed)?;
    decode_field(message, MAX_TEXT_BYTES)?;
    Ok((code, id == 0))
}
