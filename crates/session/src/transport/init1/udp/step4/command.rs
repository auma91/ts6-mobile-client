use super::{check_scope, check_time, BoundSocket, Datagram, Issued, LiveResponse, Received};
use crate::transport::init1::udp::MAX_RECEIVES_PER_POLL;
use crate::transport::init1::{Clock, Response, SERVER_HEADER};
use crate::transport::{Attempt, Failure};
use std::net::{SocketAddr, UdpSocket};
use std::task::Poll;

// Local pre-authentication limits. The command cap matches the expansion parser.
const MAX_COMMAND_DATAGRAM: usize = 2 * 1024;
const MAX_DEFRAMED_COMMAND: usize = 16 * 1024;
const INIT1_MAGIC: &[u8] = SERVER_HEADER.split_at(8).0;

#[cfg(test)]
mod tests;

/// A fresh deframer for one attempt. Keep reassembly, allocation and work
/// bounded. Return `Ok(None)` for unrelated traffic or an incomplete command,
/// `Ok(Some(bytes))` only for one complete command, or a terminal error.
/// Output remains untrusted. Deframing runs synchronously on the owner loop.
pub trait InitialCommandDeframer {
    fn receive(&mut self, datagram: &[u8]) -> Result<Option<Vec<u8>>, Failure>;
}

/// Owns the original loopback socket, issued response and deframer. Drop to
/// cancel. Each `Ready` result consumes this state's exchange.
pub struct UdpCommandReceive<C, D> {
    active: Option<CommandReceive<C, UdpSocket, D>>,
}

impl<C: Clock> super::UdpIssuedResponse<C> {
    /// Opt in on this issued response's original socket. Use a fresh deframer
    /// for the initial command framing. This call performs no socket I/O.
    pub fn into_command_receive<D: InitialCommandDeframer>(
        self,
        deframer: D,
    ) -> Result<UdpCommandReceive<C, D>, Failure> {
        let issued = self.active.ok_or(Failure::InvalidState)?;
        Ok(UdpCommandReceive {
            active: Some(CommandReceive::new(issued, deframer)?),
        })
    }
}

impl<C: Clock, D: InitialCommandDeframer> UdpCommandReceive<C, D> {
    /// Check up to eight receives on the owner loop. An exact step-3 duplicate
    /// gets one replay attempt and ends the turn. On a complete command, call
    /// `consume` once, synchronously, with the original response, attempt,
    /// actual source and deframed bytes. Run bounded work in the callback.
    /// After `Pending`, schedule another turn with a callback for that turn.
    pub fn poll<T>(
        &mut self,
        attempt: Attempt,
        endpoint: SocketAddr,
        consume: impl FnOnce(Response<C>, Attempt, SocketAddr, &[u8]) -> Result<T, Failure>,
    ) -> Poll<Result<(UdpCommandHandoff<C>, T), Failure>> {
        CommandReceive::poll(&mut self.active, attempt, endpoint, consume)
            .map_ok(|(held, output)| (UdpCommandHandoff { held: Some(held) }, output))
    }
}

/// Retains the original socket privately after a successful command callback.
/// Call `check_live` on subsequent owner turns and drop to cancel.
pub struct UdpCommandHandoff<C> {
    held: Option<CommandSocket<C, UdpSocket>>,
}

impl<C: Clock> UdpCommandHandoff<C> {
    /// Recheck scope and the original deadline. An error closes the socket.
    pub fn check_live(&mut self, attempt: Attempt, endpoint: SocketAddr) -> Result<(), Failure> {
        CommandSocket::check_live(&mut self.held, attempt, endpoint)
    }
}

struct CommandReceive<C, S, D> {
    issued: Issued<C, S>,
    deframer: D,
}

type CommandPoll<C, S, T> = Poll<Result<(CommandSocket<C, S>, T), Failure>>;

impl<C: Clock, S: Datagram, D: InitialCommandDeframer> CommandReceive<C, S, D> {
    fn new(issued: Issued<C, S>, deframer: D) -> Result<Self, Failure> {
        issued.live.check_time()?;
        Ok(Self { issued, deframer })
    }

    fn poll<T>(
        active: &mut Option<Self>,
        attempt: Attempt,
        endpoint: SocketAddr,
        consume: impl FnOnce(Response<C>, Attempt, SocketAddr, &[u8]) -> Result<T, Failure>,
    ) -> CommandPoll<C, S, T> {
        let mut receiving = active.take().ok_or(Failure::InvalidState)?;
        let original_attempt = receiving.issued.bound.attempt;
        let approved_endpoint = receiving.issued.bound.endpoint;
        check_scope(original_attempt, approved_endpoint, attempt, endpoint)?;
        for _ in 0..MAX_RECEIVES_PER_POLL {
            let (source, datagram) =
                match receiving.issued.bound.receive(&mut receiving.issued.live)? {
                    Received::Datagram(source, bytes) => (source, bytes),
                    Received::Interrupted => continue,
                    Received::Empty | Received::Replay(_) => break,
                };
            if source != approved_endpoint
                || !(1..=MAX_COMMAND_DATAGRAM).contains(&datagram.len())
                || datagram.starts_with(INIT1_MAGIC)
            {
                continue;
            }
            receiving.issued.live.check_time()?;
            let command = receiving.deframer.receive(datagram);
            receiving.issued.live.check_time()?;
            let Some(command) = command? else {
                continue;
            };
            if !(1..=MAX_DEFRAMED_COMMAND).contains(&command.len()) {
                return Poll::Ready(Err(Failure::Protocol));
            }
            let Issued { bound, live } = receiving.issued;
            let LiveResponse {
                response,
                clock,
                deadline_ms,
            } = live;
            let held = CommandSocket {
                bound,
                clock,
                deadline_ms,
            };
            drop(receiving.deframer);
            check_time(&held.clock, held.deadline_ms)?;
            let output = consume(response, original_attempt, source, &command);
            check_time(&held.clock, held.deadline_ms)?;
            return Poll::Ready(Ok((held, output?)));
        }
        *active = Some(receiving);
        Poll::Pending
    }
}

struct CommandSocket<C, S> {
    bound: BoundSocket<S>,
    clock: C,
    deadline_ms: u64,
}

impl<C: Clock, S> CommandSocket<C, S> {
    fn check_live(
        held: &mut Option<Self>,
        attempt: Attempt,
        endpoint: SocketAddr,
    ) -> Result<(), Failure> {
        let live = held.take().ok_or(Failure::InvalidState)?;
        check_scope(live.bound.attempt, live.bound.endpoint, attempt, endpoint)?;
        check_time(&live.clock, live.deadline_ms)?;
        *held = Some(live);
        Ok(())
    }
}
