//! The initial self-mute write and observation on one authenticated connection.

use super::{Error as WelcomeError, Fields, MAX_COMMAND};
use crate::control::{Context, Phase, Snapshot};
use crate::ports::Clock;
use crate::transport::{Backend, Driver, Failure, SetupToken, State};
use std::collections::BTreeSet;
use std::num::{NonZeroU16, NonZeroU64};

#[cfg(test)]
mod tests;

const MUTE: &[u8] =
    b"clientupdate client_input_muted=1 client_input_hardware=0 client_output_hardware=0";
const INPUT_MUTED: &str = "client_input_muted";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Stale,
    NotReady,
    MicrophoneOpen,
    Duplicate,
    Sequence,
    Malformed,
    Limit,
    Lost,
    Write(Failure),
}

// This slot stays private to the original admitted welcome.
#[derive(PartialEq, Eq)]
pub(super) struct OwnSlot(pub(super) NonZeroU16);

impl std::fmt::Debug for OwnSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OwnSlot(<redacted>)")
    }
}

/// Keep until the driver's existing ready or reconnect call finishes.
pub struct MuteBinding {
    setup: SetupToken,
    own_slot: std::sync::Arc<OwnSlot>,
    sequence: NonZeroU64,
    candidate: Context,
}

impl MuteBinding {
    /// Take once from the exact tree accepted by the driver. No second
    /// decoder, user-supplied client ID or claimed completion sequence.
    pub fn prepare<B: Backend, C: Clock>(
        driver: &mut Driver<B, C>,
        candidate: Context,
    ) -> Result<Self, Error> {
        let State::AwaitingControl(_, Some(view), ..) = &mut driver.state else {
            return Err(Error::NotReady);
        };
        if driver.last != Some(candidate) || driver.setup_token != Some(view.token) {
            return Err(Error::Stale);
        }
        Ok(Self {
            setup: view.token,
            sequence: NonZeroU64::new(driver.sequence).ok_or(Error::Sequence)?,
            own_slot: view.mute_slot.take().ok_or(Error::Duplicate)?,
            candidate,
        })
    }

    /// Bind only after successful admission and before bound frames advance.
    /// The backend must preserve the same authenticated stream through binding.
    pub fn bind<B: Backend, C: Clock>(
        self,
        driver: &Driver<B, C>,
        context: Context,
    ) -> Result<SelfMute, Error> {
        if !matches!(&driver.state, State::Ready(writes, _) if !writes.admission_advanced && writes.prefetched.is_empty())
        {
            return Err(Error::NotReady);
        }
        let MuteBinding {
            setup,
            own_slot,
            sequence,
            ..
        } = self;
        if driver.owner != Some(context)
            || driver.last != Some(context)
            || context == self.candidate
            || Context::new(context.server, context.identity, context.epoch) != self.candidate
            || driver.setup_token != Some(setup)
            || driver.sequence != sequence.get()
        {
            return Err(Error::Stale);
        }
        Ok(SelfMute {
            setup,
            context,
            own_slot,
            live: Some(Live {
                sequence,
                submitted: false,
                observed: None,
            }),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputMuteObservation {
    pub sequence: NonZeroU64,
    pub muted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub local_mic_closed: bool,
    /// The connection's bounded writer took the command.
    pub submitted: bool,
    /// The last explicit own input flag on the authenticated stream.
    pub observed: Option<InputMuteObservation>,
}

/// Owned by the serialized connection. Retire it before publishing loss or
/// replacing the connection, even if the next connection reuses the slot.
pub struct SelfMute {
    setup: SetupToken,
    context: Context,
    own_slot: std::sync::Arc<OwnSlot>,
    live: Option<Live>,
}

struct Live {
    sequence: NonZeroU64,
    submitted: bool,
    observed: Option<InputMuteObservation>,
}

impl SelfMute {
    /// Equality of setup, slot and sequence cannot distinguish two decoders.
    pub fn belongs_to(&self, welcome: &super::Welcome) -> bool {
        welcome
            .mute_origin
            .as_ref()
            .is_some_and(|origin| std::sync::Arc::ptr_eq(origin, &self.own_slot))
    }

    /// Last contiguous authenticated command. None after invalidation.
    pub fn last_sequence(&self) -> Option<NonZeroU64> {
        self.live.as_ref().map(|live| live.sequence)
    }

    fn check_scope(&self, setup: SetupToken, context: Context) -> Result<(), Error> {
        if setup != self.setup || context != self.context {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// Read with a fresh Control snapshot on the same serialized owner.
    pub fn status(&self, setup: SetupToken, snapshot: Snapshot) -> Result<Status, Error> {
        self.check_scope(setup, snapshot.context)?;
        let live = self.live.as_ref().ok_or(Error::Lost)?;
        if snapshot.view.phase != Phase::Ready {
            return Err(Error::NotReady);
        }
        Ok(Status {
            local_mic_closed: !snapshot.view.microphone_open,
            submitted: live.submitted,
            observed: live.observed,
        })
    }

    /// Submit once, using the same authenticated connection's bounded writer.
    /// The caller closes capture first and keeps the owner serialized through
    /// the write. An uncertain write retires this state instead of replaying.
    pub fn submit(
        &mut self,
        setup: SetupToken,
        snapshot: Snapshot,
        write: impl FnOnce(&[u8]) -> Result<(), Failure>,
    ) -> Result<(), Error> {
        let status = self.status(setup, snapshot)?;
        if !status.local_mic_closed {
            return Err(Error::MicrophoneOpen);
        }
        if status.submitted {
            return Err(Error::Duplicate);
        }
        let mut live = self.live.take().ok_or(Error::Lost)?;
        write(MUTE).map_err(Error::Write)?;
        live.submitted = true;
        self.live = Some(live);
        Ok(())
    }

    /// Feed each complete, ordered authenticated command after the welcome,
    /// including receipts and unrelated commands. Preserve the context and
    /// token captured at ingress. A gap or invalid current input retires the
    /// state. Foreign callbacks cannot consume its sequence or change it.
    pub fn receive(
        &mut self,
        setup: SetupToken,
        context: Context,
        sequence: NonZeroU64,
        bytes: &[u8],
    ) -> Result<(), Error> {
        self.check_scope(setup, context)?;
        let mut live = self.live.take().ok_or(Error::Lost)?;
        if sequence <= live.sequence {
            return Err(Error::Duplicate);
        }
        if live.sequence.get().checked_add(1) != Some(sequence.get()) {
            return Err(Error::Sequence);
        }
        if let Some(muted) = decode(bytes, self.own_slot.0)? {
            live.observed = Some(InputMuteObservation { sequence, muted });
        }
        live.sequence = sequence;
        self.live = Some(live);
        Ok(())
    }

    /// Retire on close, loss, interruption or any unobservable gap in this stream.
    pub fn invalidate(&mut self, setup: SetupToken, context: Context) -> Result<(), Error> {
        self.check_scope(setup, context)?;
        self.live = None;
        Ok(())
    }
}

fn decode(bytes: &[u8], own_slot: NonZeroU16) -> Result<Option<bool>, Error> {
    if bytes.len() > MAX_COMMAND {
        return Err(Error::Limit);
    }
    let line = std::str::from_utf8(bytes).map_err(|_| Error::Malformed)?;
    if line.chars().any(char::is_control) {
        return Err(Error::Malformed);
    }
    let (command, body) = line.split_once(' ').unwrap_or((line, ""));
    if !valid_key(command) {
        return Err(Error::Malformed);
    }
    let update = match command {
        "notifyclientupdated" => true,
        "notifyclientleftview" | "notifycliententerview" => false,
        "initserver" | "channellistfinished" => return Err(Error::Duplicate),
        _ => return Ok(None),
    };
    let mut slots = BTreeSet::new();
    let mut observed = None;
    for record in body.split('|') {
        if !record.split(' ').all(|field| valid_field(field, command)) {
            return Err(Error::Malformed);
        }
        let row = Fields::parse(record).map_err(field_error)?;
        let slot = row.client("clid").map_err(field_error)?;
        if !slots.insert(slot) {
            return Err(Error::Malformed);
        }
        if !update && slot == own_slot {
            return Err(Error::Lost);
        }
        if update {
            let muted = flag(&row, INPUT_MUTED)?;
            flag(&row, "client_input_hardware")?;
            flag(&row, "client_output_hardware")?;
            if slot == own_slot {
                observed = muted;
            }
        }
    }
    Ok(observed)
}

fn flag(row: &Fields<'_>, key: &str) -> Result<Option<bool>, Error> {
    match row.0.get(key).copied() {
        None => Ok(None),
        Some("0") => Ok(Some(false)),
        Some("1") => Ok(Some(true)),
        _ => Err(Error::Malformed),
    }
}

fn field_error(error: WelcomeError) -> Error {
    match error {
        WelcomeError::Limit => Error::Limit,
        _ => Error::Malformed,
    }
}

fn valid_key(key: &str) -> bool {
    let mut key = key.bytes();
    key.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && key.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn valid_field(field: &str, command: &str) -> bool {
    let Some((key, value)) = field.split_once('=') else {
        return command == "notifycliententerview" && valid_key(field);
    };
    if !valid_key(key) {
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
