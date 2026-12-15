//! One bounded best-effort quit after admission. See docs/channel-text-wire.md.

use super::{decode_outcome, AuthenticatedOutcome, CommandOutcomes, Context, SetupToken};
use crate::{ports::Clock, transport::Failure};
use std::{num::NonZeroU32, task::Poll};

/// Hold only on the closing connection. Drop to cancel. A successful
/// response confirms command acceptance, not removal of the remote slot.
#[must_use]
pub struct QuitDrain {
    setup: SetupToken,
    context: Context,
    sequence: u64,
    code: NonZeroU32,
    deadline_ms: u64,
    finished: bool,
}

impl CommandOutcomes {
    /// Call once from Backend::quit for an admitted connection. First retire
    /// all other queued output. Supply the current registration, last seen
    /// authenticated sequence, driver's clock and unchanged absolute deadline.
    /// If closing before Control is bound, bind the setup context for quit.
    /// The bounded writer must use that same connection and deadline. Never
    /// reissue after an ambiguous write. An error requires immediate teardown.
    pub fn begin_quit(
        mut self,
        setup: SetupToken,
        context: Context,
        sequence: u64,
        clock: &impl Clock,
        deadline_ms: u64,
        write: impl FnOnce(&[u8]) -> Result<(), Failure>,
    ) -> Result<QuitDrain, Failure> {
        if self.setup != setup || self.context != Some(context) {
            return Err(Failure::Stale);
        }
        let code = self.reserve_code().map_err(|_| Failure::InvalidState)?;
        drop(self);
        let command = format!("clientdisconnect reasonid=8 reasonmsg=Shutdown return_code={code}");
        if clock.now_ms() >= deadline_ms {
            return Err(Failure::Timeout);
        }
        write(command.as_bytes())?;
        if clock.now_ms() >= deadline_ms {
            return Err(Failure::Timeout);
        }
        Ok(QuitDrain {
            setup,
            context,
            sequence,
            code,
            deadline_ms,
            finished: false,
        })
    }
}

impl QuitDrain {
    /// Poll in authenticated ingress order with the original clock. Keep
    /// transport errors and terminal session events on the backend failure
    /// path. Never feed an ACK datagram or a locally generated echo here.
    pub fn poll(
        &mut self,
        clock: &impl Clock,
        response: Option<AuthenticatedOutcome<'_>>,
    ) -> Poll<Result<(), Failure>> {
        if self.finished {
            return Poll::Ready(Err(Failure::InvalidState));
        }
        // The driver starts polling before expiry. Inspect only the one
        // already received reply, with no further I/O. A terminal denial
        // observed during that poll survives expiry, a late success cannot.
        let matched = response.and_then(|reply| {
            if reply.setup != self.setup
                || reply.context != self.context
                || reply.sequence.get() <= self.sequence
            {
                return None;
            }
            self.sequence = reply.sequence.get();
            let (code, accepted) = decode_outcome(reply.bytes).ok()?;
            (code == self.code).then_some(accepted)
        });
        let result = match matched {
            Some(false) => Err(Failure::Protocol),
            _ if clock.now_ms() >= self.deadline_ms => Err(Failure::Timeout),
            Some(true) => Ok(()),
            None => return Poll::Pending,
        };
        self.finished = true;
        Poll::Ready(result)
    }
}
