//! Bounded datagram turns for an independently authenticated session.

use super::{
    acks::{AckEvent, BatchError, CommandEvent, CommandsWithAcks},
    Datagram, FrameError, PacketKind, Plaintext, DATAGRAM_LIMIT, FRAGMENT_LIMIT, SERVER_HEADER_LEN,
    TAG_LEN,
};
use std::{io, net::SocketAddr, num::NonZeroU16, time::Duration};
use zeroize::Zeroizing;

const INTERVAL: Duration = Duration::from_millis(250);
const MAX_WRITES: u8 = 3;

/// Original call scope. Never recycle a session/epoch pair.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    pub session: u64,
    pub epoch: u64,
    pub peer: SocketAddr,
}

/// One exclusive nonblocking datagram path. Sample the current binding and
/// monotonic time afresh, returning None on cancellation or loss of authority.
/// Both I/O methods must honor the supplied exclusive monotonic cutoff.
/// Recheck it after callbacks immediately before the syscall, including
/// for ACKs. It can be earlier than the session or disconnect deadline.
pub trait Port {
    fn sample(&mut self) -> Option<(Binding, Duration)>;
    fn recv_from(&mut self, buf: &mut [u8], cutoff: Duration) -> io::Result<(usize, SocketAddr)>;
    fn send_to(&mut self, bytes: &[u8], peer: SocketAddr, cutoff: Duration) -> io::Result<usize>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Closed,
    Stale,
    Cancelled,
    ClockReversed,
    Expired,
    RetryLimit,
    Unsettled,
    UnsentAck,
    PrematureResponse,
    Io,
    Framing,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Submission {
    Queued,
    Busy,
    InvalidLength,
}

pub enum Step {
    /// Poll on readability or at this absolute time, whichever comes first.
    IdleUntil(Duration),
    /// An ACK must be written first. Suspend reads until this time.
    BlockedUntil(Duration),
    Progress,
    /// Transport only, never an application result.
    Receipt {
        packet_id: u16,
        batch_complete: bool,
    },
    Command(Plaintext),
}

/// Drop to tear down. Every error permanently discards the port and framing owner.
pub struct Established<P>(Option<Active<P>>);

struct Active<P> {
    port: P,
    binding: Binding,
    deadline: Duration,
    now: Duration,
    frames: CommandsWithAcks,
    // Metadata only, in the same order as frames.pending().
    flight: Vec<Flight>,
    wrote_command: bool,
    assignment: Assignment,
    reply: Option<Reply>,
    duplicates_left: usize,
    command_order_uncertain: bool,
}

enum Assignment {
    Awaiting,
    Response,
    Confirmed,
}

struct Flight {
    id: u16,
    last_sent: Option<Duration>,
    writes: Writes,
}

enum Turn {
    Normal,
    Request,
    Closing,
}

struct Reply {
    ack: Datagram,
    command: Option<Plaintext>,
    writes: Writes,
}

#[derive(Default)]
struct Writes {
    attempts: u8,
    due: Duration,
}

impl Writes {
    fn record(&mut self, now: Duration, sent: bool) -> Result<(), Error> {
        self.attempts += 1;
        self.due = now.saturating_add(INTERVAL);
        if !sent && self.attempts == MAX_WRITES {
            return Err(Error::RetryLimit);
        }
        Ok(())
    }
}

impl<P: Port> Established<P> {
    /// Move a fresh owner here exactly once. The deadline covers the entire session.
    pub fn new(
        frames: CommandsWithAcks,
        binding: Binding,
        deadline: Duration,
        port: P,
    ) -> Result<Self, Error> {
        if !frames.pending().is_empty()
            || binding.peer.port() == 0
            || binding.peer.ip().is_unspecified()
        {
            return Err(Error::Stale);
        }
        let mut active = Active {
            port,
            binding,
            deadline,
            now: Duration::ZERO,
            frames,
            flight: Vec::new(),
            wrote_command: false,
            assignment: Assignment::Awaiting,
            reply: None,
            duplicates_left: 2 * FRAGMENT_LIMIT,
            command_order_uncertain: false,
        };
        active.check()?;
        Ok(Self(Some(active)))
    }

    /// Seal once, with no I/O. Busy and InvalidLength do not consume a position.
    pub fn submit(&mut self, binding: Binding, command: &[u8]) -> Result<Submission, Error> {
        self.run(binding, |active| {
            if active.reply.is_some() || !active.flight.is_empty() {
                return Ok(Submission::Busy);
            }
            let packets = match active.frames.seal_command(command) {
                Ok(batch) => batch,
                Err(BatchError::Frame(FrameError::InvalidLength)) => {
                    return Ok(Submission::InvalidLength)
                }
                Err(_) => return Err(Error::Framing),
            };
            active.flight.extend(packets.iter().map(|packet| {
                let bytes = packet.as_bytes();
                Flight {
                    id: u16::from_be_bytes([bytes[TAG_LEN], bytes[TAG_LEN + 1]]),
                    last_sent: None,
                    writes: Writes::default(),
                }
            }));
            Ok(Submission::Queued)
        })
    }

    /// Sample the live owner without consuming a position. A new protocol
    /// phase must not inherit an unfinished request, reply or inbound prefix.
    pub fn at_boundary(&mut self, binding: Binding) -> Result<bool, Error> {
        self.run(binding, |active| {
            Ok(active.flight.is_empty()
                && active.reply.is_none()
                && active.frames.at_command_boundary())
        })
    }

    /// At a settled boundary, install an adapter around the same exclusive
    /// port. Check both sides of the move without reading or writing a packet.
    /// The adapter must retain the original port and clock.
    pub fn wrap_port<Q: Port, T>(
        mut self,
        binding: Binding,
        wrap: impl FnOnce(P) -> Result<(Q, T), Error>,
    ) -> Result<(Established<Q>, T), Error> {
        if !self.at_boundary(binding)? {
            return Err(Error::Unsettled);
        }
        let active = self.0.ok_or(Error::Closed)?;
        let (port, evidence) = wrap(active.port)?;
        let mut next = Active {
            port,
            binding: active.binding,
            deadline: active.deadline,
            now: active.now,
            frames: active.frames,
            flight: active.flight,
            wrote_command: active.wrote_command,
            assignment: active.assignment,
            reply: active.reply,
            duplicates_left: active.duplicates_left,
            command_order_uncertain: active.command_order_uncertain,
        };
        next.check()?;
        Ok((Established(Some(next)), evidence))
    }

    /// An unfinished prefix or held reply must drain before a later event
    /// can certify membership. Outbound ACKs for the request may still arrive.
    pub fn input_pending(&self) -> bool {
        self.0
            .as_ref()
            .is_none_or(|active| active.reply.is_some() || !active.frames.at_command_boundary())
    }

    /// Sticky hint for withdrawing optional membership evidence. An unexpected
    /// command ID is checked before authentication and cannot prove packet loss.
    pub fn command_order_uncertain(&self) -> bool {
        self.0
            .as_ref()
            .is_none_or(|active| active.command_order_uncertain)
    }

    /// For strictly ordered request/response phases only. Reject even the
    /// first authenticated response fragment before a full initial write.
    /// This is local ordering evidence only, never proof of peer acceptance.
    pub fn step_request(&mut self, binding: Binding) -> Result<Step, Error> {
        self.run(binding, |active| {
            let step = active.step(Turn::Request, |_| {})?;
            if active.wrote_command
                && matches!(step, Step::Command(_))
                && matches!(active.assignment, Assignment::Awaiting)
            {
                active.assignment = Assignment::Response;
            }
            Ok(step)
        })
    }

    /// Confirm once, directly after the caller admits a step_request response.
    /// The response ACK has already been written. The request may still await
    /// receipts, but no new command may have been queued in the meantime.
    pub fn confirm_client_id(
        &mut self,
        binding: Binding,
        assigned: NonZeroU16,
    ) -> Result<(), Error> {
        self.run(binding, |active| {
            if !matches!(active.assignment, Assignment::Response)
                || active.flight.iter().any(|f| f.last_sent.is_none())
            {
                return Err(Error::Unsettled);
            }
            if !active.frames.confirm_client_id(assigned) {
                return Err(Error::Stale);
            }
            active.assignment = Assignment::Confirmed;
            Ok(())
        })
    }

    /// Consume this owner after a host-requested quit. A fully written
    /// request may still await ACKs. Never retry, read or wait for a reply.
    pub fn disconnect_once(mut self, binding: Binding, deadline: Duration) -> Result<(), Error> {
        let active = self.0.as_mut().ok_or(Error::Closed)?;
        active.deadline = active.deadline.min(deadline);
        self.run(binding, |active| {
            if !active.wrote_command || active.flight.iter().any(|f| f.last_sent.is_none()) {
                return Err(Error::PrematureResponse);
            }
            if active.reply.is_some() || !active.frames.at_command_boundary() {
                return Err(Error::Framing);
            }
            let quit = active
                .frames
                .seal_disconnect()
                .map_err(|_| Error::Framing)?;
            let cutoff = active.check()?;
            if !send(&mut active.port, active.binding.peer, &quit, cutoff)? {
                return Err(Error::Io);
            }
            Ok(())
        })
    }

    /// At most one receive and one whole-datagram send. No internal waits.
    pub fn step(&mut self, binding: Binding) -> Result<Step, Error> {
        self.run(binding, |active| active.step(Turn::Normal, |_| {}))
    }

    /// Closing only. Permanently shorten the deadline and inspect a newly
    /// authenticated command once before its ACK can block or consume the
    /// remaining budget. Observation is provisional. Discard it on cancellation,
    /// scope loss or clock reversal. Only Step::Command can release success.
    pub fn step_terminal(
        &mut self,
        binding: Binding,
        deadline: Duration,
        observe: impl FnOnce(&Plaintext),
    ) -> Result<Step, Error> {
        let active = self.0.as_mut().ok_or(Error::Closed)?;
        active.deadline = active.deadline.min(deadline);
        self.run(binding, |active| active.step(Turn::Closing, observe))
    }

    fn run<T>(
        &mut self,
        binding: Binding,
        work: impl FnOnce(&mut Active<P>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut active = self.0.take().ok_or(Error::Closed)?;
        if active.binding != binding {
            return Err(Error::Stale);
        }
        let cutoff = active.check()?;
        let result = work(&mut active)?;
        active.check()?;
        // Matching an ACK removes its flight, but its cutoff still governs dispatch.
        if active.now >= cutoff {
            return Err(Error::RetryLimit);
        }
        self.0 = Some(active);
        Ok(result)
    }
}

impl<P: Port> Active<P> {
    fn check(&mut self) -> Result<Duration, Error> {
        let (live, now) = self.port.sample().ok_or(Error::Cancelled)?;
        if live != self.binding {
            return Err(Error::Stale);
        }
        if now < self.now {
            return Err(Error::ClockReversed);
        }
        self.now = now;
        if now >= self.deadline {
            return Err(Error::Expired);
        }
        let cutoff = self.cutoff();
        if now >= cutoff {
            return Err(Error::RetryLimit);
        }
        Ok(cutoff)
    }

    fn final_response(
        &mut self,
        received: io::Result<(usize, SocketAddr)>,
        buf: &[u8; DATAGRAM_LIMIT + 1],
    ) -> Option<Plaintext> {
        let (len, source) = received.ok()?;
        if source != self.binding.peer
            || !(TAG_LEN + SERVER_HEADER_LEN..=DATAGRAM_LIMIT).contains(&len)
            || !self.wrote_command
            || self.flight.iter().any(|f| f.last_sent.is_none())
        {
            return None;
        }
        match self.frames.receive(&buf[..len]) {
            Ok((CommandEvent::Complete(body), _)) => Some(body),
            _ => None,
        }
    }

    fn step(&mut self, turn: Turn, observe: impl FnOnce(&Plaintext)) -> Result<Step, Error> {
        if matches!(self.assignment, Assignment::Response) {
            self.assignment = Assignment::Awaiting;
        }
        if self.reply.is_some() {
            return self.send_reply();
        }
        // Drain queued input one turn at a time before issuing a new packet.
        // One extra byte distinguishes a truncated oversized datagram.
        let mut buf = [0; DATAGRAM_LIMIT + 1];
        let received = self.port.recv_from(&mut buf, self.cutoff());
        if let Err(error) = self.check() {
            // Only closing can retain a denial from a receive that began
            // in budget. Authenticate that one packet without another I/O,
            // revalidate ownership, and always retire this transport.
            if matches!(turn, Turn::Closing) && error == Error::Expired {
                if let Some(body) = self.final_response(received, &buf) {
                    observe(&body);
                    self.check()?;
                }
            }
            return Err(error);
        }
        let (len, source) = match received {
            Ok(pair) => pair,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return self.send_command(),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(Step::Progress),
            Err(_) => return Err(Error::Io),
        };
        if source != self.binding.peer
            || !(TAG_LEN + SERVER_HEADER_LEN..=DATAGRAM_LIMIT).contains(&len)
        {
            return Ok(Step::Progress);
        }
        let packet = &buf[..len];
        let kind = packet[TAG_LEN + SERVER_HEADER_LEN - 1];
        if kind == PacketKind::Ack as u8 {
            return self.receive_ack(packet);
        }
        if (kind & 0x0f) != (PacketKind::Command as u8 & 0x0f) {
            return Ok(Step::Progress);
        }
        let (event, ack) = match self.frames.receive(packet) {
            Ok(pair) => pair,
            Err(error) => {
                if error == FrameError::UnexpectedPacketId {
                    self.command_order_uncertain = true;
                }
                return rejected(error);
            }
        };
        // A matched ACK retires only an already-written fragment. A
        // retransmission of a prior command cannot advance the new phase.
        if !matches!(turn, Turn::Normal)
            && !matches!(event, CommandEvent::Retransmission)
            && self.flight.iter().any(|f| f.last_sent.is_none())
        {
            return Err(Error::PrematureResponse);
        }
        let command = match event {
            CommandEvent::Complete(body) => {
                observe(&body);
                Some(body)
            }
            CommandEvent::Pending => None,
            CommandEvent::Retransmission => {
                self.duplicates_left = self
                    .duplicates_left
                    .checked_sub(1)
                    .ok_or(Error::RetryLimit)?;
                None
            }
        };
        self.reply = Some(Reply {
            ack: Datagram(Zeroizing::new(ack.as_bytes().to_vec())),
            command,
            writes: Writes::default(),
        });
        self.send_reply()
    }

    fn receive_ack(&mut self, packet: &[u8]) -> Result<Step, Error> {
        let id = match self.frames.receive_ack(packet) {
            Ok(AckEvent::Matched(id)) => id,
            Ok(AckEvent::Unmatched) => return Ok(Step::Progress),
            Err(error) => return rejected(error),
        };
        // The framing layer knows sealed targets, not which writes completed.
        // Never continue with a retired but unissued target.
        let index = self
            .flight
            .iter()
            .position(|f| f.id == id)
            .ok_or(Error::Framing)?;
        if self.flight.remove(index).last_sent.is_none() {
            return Err(Error::UnsentAck);
        }
        Ok(Step::Receipt {
            packet_id: id,
            batch_complete: self.flight.is_empty(),
        })
    }

    fn send_reply(&mut self) -> Result<Step, Error> {
        let mut reply = self.reply.take().ok_or(Error::Framing)?;
        let cutoff = self.check()?;
        if self.now >= reply.writes.due {
            let result = send(&mut self.port, self.binding.peer, &reply.ack, cutoff);
            self.check()?;
            let sent = result?;
            reply.writes.record(self.now, sent)?;
            if sent {
                return Ok(reply.command.map_or(Step::Progress, Step::Command));
            }
        }
        let wake = reply.writes.due.min(self.cutoff());
        self.reply = Some(reply);
        Ok(Step::BlockedUntil(wake))
    }

    fn send_command(&mut self) -> Result<Step, Error> {
        // Even a validated prefix can be the start of a placement change.
        // Keep draining input and ACKing fragments, but defer all application
        // writes until the caller can classify the complete inbound command.
        if !self.frames.at_command_boundary() {
            return Ok(Step::IdleUntil(self.cutoff()));
        }
        // First unsent in wire order, then the oldest outstanding transmission.
        let Some((index, packet)) = self
            .flight
            .iter()
            .enumerate()
            .min_by_key(|(_, f)| f.last_sent)
        else {
            return Ok(Step::IdleUntil(self.deadline));
        };
        if self.now < packet.writes.due {
            return Ok(Step::IdleUntil(packet.writes.due.min(self.cutoff())));
        }
        let cutoff = self.cutoff();
        let result = send(
            &mut self.port,
            self.binding.peer,
            &self.frames.pending()[index],
            cutoff,
        );
        self.check()?;
        let sent = result?;
        let packet = &mut self.flight[index];
        packet.writes.record(self.now, sent)?;
        if sent {
            packet.last_sent = Some(self.now);
            self.wrote_command = true;
        }
        Ok(Step::Progress)
    }

    // Even a blocked reply cannot extend another packet's final ACK window.
    fn cutoff(&self) -> Duration {
        self.flight
            .iter()
            .filter(|f| f.writes.attempts == MAX_WRITES)
            .map(|f| f.writes.due)
            .fold(self.deadline, Duration::min)
    }
}

fn send(
    port: &mut impl Port,
    peer: SocketAddr,
    packet: &Datagram,
    cutoff: Duration,
) -> Result<bool, Error> {
    use io::ErrorKind::{Interrupted, WouldBlock};
    let bytes = packet.as_bytes();
    match port.send_to(bytes, peer, cutoff) {
        Ok(n) if n == bytes.len() => Ok(true),
        Err(e) if matches!(e.kind(), WouldBlock | Interrupted) => Ok(false),
        _ => Err(Error::Io),
    }
}

fn rejected(error: FrameError) -> Result<Step, Error> {
    match error {
        FrameError::InvalidLength
        | FrameError::UnsupportedHeader
        | FrameError::UnexpectedPacketId
        | FrameError::AuthenticationFailed => Ok(Step::Progress),
        _ => Err(Error::Framing),
    }
}

#[cfg(test)]
mod tests;
