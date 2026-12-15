use super::{
    check_scope, check_time, complete_send, BoundSocket, Datagram, Issued, LiveResponse, Received,
};
use crate::transport::init1::udp::MAX_RECEIVES_PER_POLL;
use crate::transport::init1::{Clock, Response, SERVER_HEADER};
use crate::transport::{Attempt, Failure};
use std::net::{SocketAddr, UdpSocket};
use std::task::Poll;

// Local pre-authentication limits. The command cap matches the expansion parser.
const MAX_COMMAND_DATAGRAM: usize = 2 * 1024;
const MAX_DEFRAMED_COMMAND: usize = 16 * 1024;
const INIT1_MAGIC: &[u8] = SERVER_HEADER.split_at(8).0;
const ACK_DATAGRAM_LEN: usize = 15;
const C2S_TYPE_OFFSET: usize = 12;
const ACK_TYPE: u8 = 6;

#[cfg(test)]
mod tests;

/// A fresh deframer for one attempt. Keep reassembly, allocation and work
/// bounded. Return `Ok(None)` for unrelated traffic or an incomplete command,
/// `Ok(Some(bytes))` only for one complete command, or a terminal error.
/// Output remains untrusted. Deframing runs synchronously on the owner loop.
pub trait InitialCommandDeframer {
    fn receive(&mut self, datagram: &[u8]) -> Result<Option<Vec<u8>>, Failure>;

    /// Take the optional encrypted C2S ACK queued by the preceding `receive`.
    /// The driver calls this once for each successful result, including
    /// `Ok(None)`. Queue an ACK only for an accepted command fragment or its
    /// exact retransmit. The deframer owns acceptance and ACK construction.
    fn take_ack(&mut self) -> Option<[u8; 15]> {
        None
    }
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
    /// Check up to eight receives and attempt at most one send on the owner
    /// loop. A replay or ACK send ends socket I/O for the turn. Retry an unsent
    /// ACK before receiving again. Once a complete command's required ACK is
    /// sent, call `consume` once, synchronously, with the original response,
    /// attempt, actual source and deframed bytes. Run bounded work in the callback.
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
    pending_ack: Option<PendingAck>,
}

struct PendingAck {
    packet: [u8; ACK_DATAGRAM_LEN],
    source: SocketAddr,
    command: Option<Vec<u8>>,
}

type CommandPoll<C, S, T> = Poll<Result<(CommandSocket<C, S>, T), Failure>>;

impl<C: Clock, S: Datagram, D: InitialCommandDeframer> CommandReceive<C, S, D> {
    fn new(issued: Issued<C, S>, deframer: D) -> Result<Self, Failure> {
        issued.live.check_time()?;
        Ok(Self {
            issued,
            deframer,
            pending_ack: None,
        })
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
        let Some((source, command)) = receiving.poll_command()? else {
            *active = Some(receiving);
            return Poll::Pending;
        };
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
        Poll::Ready(Ok((held, output?)))
    }

    fn poll_command(&mut self) -> Result<Option<(SocketAddr, Vec<u8>)>, Failure> {
        if let Some(pending) = self.pending_ack.take() {
            return self.send_ack(pending);
        }
        let approved_endpoint = self.issued.bound.endpoint;
        for _ in 0..MAX_RECEIVES_PER_POLL {
            let (source, datagram) = match self.issued.bound.receive(&mut self.issued.live)? {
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
            self.issued.live.check_time()?;
            let deframed = self
                .deframer
                .receive(datagram)
                .map(|command| (command, self.deframer.take_ack()));
            self.issued.live.check_time()?;
            let (command, ack) = deframed?;
            if command
                .as_ref()
                .is_some_and(|bytes| !(1..=MAX_DEFRAMED_COMMAND).contains(&bytes.len()))
            {
                return Err(Failure::Protocol);
            }
            if let Some(packet) = ack {
                // The fixed length covers the tag, two big-endian IDs, type
                // and two encrypted bytes. Only the unflagged ACK type is allowed.
                if packet[C2S_TYPE_OFFSET] != ACK_TYPE {
                    return Err(Failure::Protocol);
                }
                return self.send_ack(PendingAck {
                    packet,
                    source,
                    command,
                });
            }
            if let Some(command) = command {
                return Ok(Some((source, command)));
            }
        }
        Ok(None)
    }

    fn send_ack(&mut self, pending: PendingAck) -> Result<Option<(SocketAddr, Vec<u8>)>, Failure> {
        let Issued { bound, live } = &mut self.issued;
        // The source was matched before deframing; the bound endpoint cannot
        // change, and every retry poll rechecks the attempt and endpoint.
        live.check_time()?;
        let sent = bound.socket.send_to(&pending.packet, bound.endpoint);
        live.check_time()?;
        if !complete_send(sent, pending.packet.len())? {
            self.pending_ack = Some(pending);
            return Ok(None);
        }
        Ok(pending.command.map(|command| (pending.source, command)))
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
