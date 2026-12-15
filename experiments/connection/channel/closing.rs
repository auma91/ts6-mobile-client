//! One disconnect on the original established connection, followed by receive-only drain.

use super::*;
use std::task::Poll;
use ts6_session::{
    chat::wire::outcome::QuitDrain,
    transport::{Failure, QUIT_TIMEOUT_MS},
};

/// Retain only for Backend::poll_quit. Dropping this owner cancels the drain.
#[must_use]
pub struct Closing<P, C> {
    wire: Option<Established<Checked<P>>>,
    binding: Binding,
    state: Rc<IoState>,
    last_sequence: NonZeroU64,
    clock: C,
    deadline_ms: u64,
    drain: QuitDrain,
    accepted_pending_ack: Option<NonZeroU64>,
}

impl<P: ChannelPort> Channel<P> {
    /// Call from Backend::quit after retiring requests. Supply the driver's
    /// monotonic clock (same origin as Port::sample) and absolute deadline.
    /// Every failure consumes the connection, including an ambiguous write.
    pub fn begin_quit<C: Clock>(
        self,
        clock: C,
        deadline_ms: u64,
    ) -> Result<Closing<P, C>, Failure> {
        let mut wire = self.wire.ok_or(Failure::Lost)?;
        if self.flight || self.blocked || self.state.request_live() || wire.input_pending() {
            return Err(Failure::InvalidState);
        }
        let deadline_ms = deadline_ms.min(clock.now_ms().saturating_add(QUIT_TIMEOUT_MS));
        self.state
            .quit_deadline
            .set(Some(Duration::from_millis(deadline_ms)));
        let drain = self.outcomes.begin_quit(
            self.route.setup,
            self.route.context,
            self.last_sequence.get(),
            &clock,
            deadline_ms,
            |bytes| {
                if wire.submit(self.binding, bytes).map_err(failure)? != Submission::Queued {
                    return Err(Failure::InvalidState);
                }
                self.state.remaining.set(bytes.len());
                // One turn only. Progress alone also covers interrupted or
                // blocked writes, so require the full datagram at the port.
                wire.step_terminal(self.binding, Duration::from_millis(deadline_ms), |_| {})
                    .map_err(failure)?;
                if self.state.remaining.get() != 0 {
                    return Err(Failure::Lost);
                }
                Ok(())
            },
        )?;
        Ok(Closing {
            wire: Some(wire),
            binding: self.binding,
            state: self.state,
            last_sequence: self.last_sequence,
            clock,
            deadline_ms,
            drain,
            accepted_pending_ack: None,
        })
    }
}

impl<P: ChannelPort, C: Clock> Closing<P, C> {
    /// One nonblocking turn. Only a fresh authenticated command result can
    /// confirm acceptance. Neither acceptance nor a receipt proves removal.
    pub fn poll_quit(&mut self) -> Poll<Result<(), Failure>> {
        let Some(mut wire) = self.wire.take() else {
            return Poll::Ready(Err(Failure::InvalidState));
        };
        if self.clock.now_ms() >= self.deadline_ms {
            return Poll::Ready(Err(Failure::Timeout));
        }
        // Correlate once, including when Established holds the command for
        // a blocked ACK. No other input can intervene while that ACK is held.
        let mut denied = false;
        let deadline = Duration::from_millis(self.deadline_ms);
        let step = wire.step_terminal(self.binding, deadline, |body| {
            let Some(origin) = self.state.ingress.get() else {
                return;
            };
            if origin.sequence <= self.last_sequence || !body.as_bytes().starts_with(b"error ") {
                return;
            }
            let response = AuthenticatedOutcome {
                setup: origin.route.setup,
                context: origin.route.context,
                sequence: origin.sequence,
                bytes: body.as_bytes(),
            };
            match self.drain.poll(&self.clock, Some(response)) {
                Poll::Ready(Err(Failure::Protocol)) => denied = true,
                Poll::Ready(Ok(())) => self.accepted_pending_ack = Some(origin.sequence),
                _ => {}
            }
        });
        // Established validates the binding, placement and clock before
        // reporting expiry or an ACK write error. Cancellation always wins.
        if denied
            && matches!(
                step,
                Ok(_) | Err(established::Error::Expired | established::Error::Io)
            )
        {
            return Poll::Ready(Err(Failure::Protocol));
        }
        let step = step.map_err(failure)?;
        if self.clock.now_ms() >= self.deadline_ms {
            return Poll::Ready(Err(Failure::Timeout));
        }
        if let established::Step::Command(body) = step {
            let origin = self
                .state
                .completed(&mut self.last_sequence)
                .map_err(failure)?;
            match body.as_bytes().split(|&b| b == b' ').next() {
                Some(b"error") if self.accepted_pending_ack == Some(origin.sequence) => {
                    return Poll::Ready(Ok(()));
                }
                Some(b"error" | b"notifytextmessage") => {}
                _ => return Poll::Ready(Err(Failure::Protocol)),
            }
        }
        self.wire = Some(wire);
        Poll::Pending
    }
}

fn failure(error: established::Error) -> Failure {
    match error {
        established::Error::Expired => Failure::Timeout,
        established::Error::Stale => Failure::Stale,
        established::Error::Framing | established::Error::UnsentAck => Failure::Protocol,
        _ => Failure::Lost,
    }
}
