use super::{check_scope, BoundSocket, Datagram, ErrorKind, PuzzleExchange, MAX_RECEIVES_PER_POLL};
use crate::transport::init1::{Clock, DisposableProvider, Puzzle, Response};
use crate::transport::{Attempt, Failure};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::task::Poll;

mod command;
pub use command::{InitialCommandDeframer, UdpCommandHandoff, UdpCommandReceive};

/// Owns the original loopback socket while solving and sending step 4.
/// Drop to cancel. All work runs on the serialized owner loop.
pub struct UdpStep4<C> {
    pending: Option<Step4<C, UdpSocket>>,
}

impl<C> UdpStep4<C> {
    pub(super) fn new(exchange: PuzzleExchange<C, UdpSocket>) -> Self {
        Self {
            pending: Some(Step4::new(exchange)),
        }
    }
}

impl<C: Clock + Clone> UdpStep4<C> {
    /// Advance one puzzle slice and, once solved, attempt at most eight
    /// receives and one send. Supply the still-active attempt and approved
    /// endpoint on every turn. The clock clone must share the same time base.
    /// The provider runs once per response and must supply fresh disposable
    /// public inputs under its existing contract. Ready is terminal.
    pub fn poll(
        &mut self,
        attempt: Attempt,
        endpoint: SocketAddr,
        budget: u32,
        provider: &mut impl DisposableProvider,
    ) -> Poll<Result<UdpIssuedResponse<C>, Failure>> {
        Step4::poll(&mut self.pending, attempt, endpoint, budget, provider).map_ok(|issued| {
            UdpIssuedResponse {
                active: Some(issued),
            }
        })
    }
}

/// Owns the step-4 response and original loopback socket after a full send.
/// The peer and any queued datagrams are still unauthenticated.
pub struct UdpIssuedResponse<C> {
    active: Option<Issued<C, UdpSocket>>,
}

impl<C> UdpIssuedResponse<C> {
    /// The response issued on this socket, independent of address reuse.
    pub fn origin(&self) -> Result<crate::transport::init1::ResponseOrigin, Failure> {
        let issued = self.active.as_ref().ok_or(Failure::InvalidState)?;
        Ok(issued.live.response.origin())
    }

    pub fn local_addr(&self) -> Result<SocketAddr, Failure> {
        self.active
            .as_ref()
            .ok_or(Failure::InvalidState)?
            .bound
            .local_addr()
    }
}

impl<C: Clock> UdpIssuedResponse<C> {
    /// Check up to eight datagrams for an exact step-3 duplicate from the
    /// approved source. Return true after one replay is sent. Other packets
    /// are discarded. An unsent replay is dropped. An error closes the socket.
    pub fn poll_replay(&mut self, attempt: Attempt, endpoint: SocketAddr) -> Result<bool, Failure> {
        Issued::poll_replay(&mut self.active, attempt, endpoint)
    }
}

struct LiveResponse<C> {
    response: Response<C>,
    clock: C,
    deadline_ms: u64,
}

impl<C: Clock> LiveResponse<C> {
    fn check_time(&self) -> Result<(), Failure> {
        check_time(&self.clock, self.deadline_ms)
    }
}

fn check_time(clock: &impl Clock, deadline_ms: u64) -> Result<(), Failure> {
    if clock.now_ms() >= deadline_ms {
        return Err(Failure::Timeout);
    }
    Ok(())
}

enum Progress<C> {
    Puzzle(Box<Puzzle<C>>),
    Sending(LiveResponse<C>, Option<Vec<u8>>),
}

pub(super) struct Step4<C, S> {
    bound: BoundSocket<S>,
    progress: Progress<C>,
}

impl<C, S> Step4<C, S> {
    pub(super) fn new(exchange: PuzzleExchange<C, S>) -> Self {
        Self {
            bound: exchange.bound,
            progress: Progress::Puzzle(Box::new(exchange.puzzle)),
        }
    }
}

impl<C: Clock + Clone, S: Datagram> Step4<C, S> {
    pub(super) fn poll(
        active: &mut Option<Self>,
        attempt: Attempt,
        endpoint: SocketAddr,
        budget: u32,
        provider: &mut impl DisposableProvider,
    ) -> Poll<Result<Issued<C, S>, Failure>> {
        let Self {
            mut bound,
            progress,
        } = active.take().ok_or(Failure::InvalidState)?;
        check_scope(bound.attempt, bound.endpoint, attempt, endpoint)?;
        let (mut live, mut first_packet) = match progress {
            Progress::Puzzle(mut puzzle) => {
                let Poll::Ready(solved) = puzzle.poll(budget) else {
                    *active = Some(Self {
                        bound,
                        progress: Progress::Puzzle(puzzle),
                    });
                    return Poll::Pending;
                };
                let solved = solved?;
                let clock = solved.clock.clone();
                let deadline_ms = solved.challenge.deadline_ms;
                let response = solved.into_response(attempt, endpoint, provider)?;
                (
                    LiveResponse {
                        response,
                        clock,
                        deadline_ms,
                    },
                    None,
                )
            }
            Progress::Sending(live, first_packet) => (live, first_packet),
        };
        if !bound.poll_first_send(&mut live, &mut first_packet)? {
            *active = Some(Self {
                bound,
                progress: Progress::Sending(live, first_packet),
            });
            return Poll::Pending;
        }
        Poll::Ready(Ok(Issued { bound, live }))
    }
}

impl<S: Datagram> BoundSocket<S> {
    fn poll_first_send<C: Clock>(
        &mut self,
        live: &mut LiveResponse<C>,
        first_packet: &mut Option<Vec<u8>>,
    ) -> Result<bool, Failure> {
        for _ in 0..MAX_RECEIVES_PER_POLL {
            live.check_time()?;
            let received = self.socket.recv_from(&mut self.buffer);
            live.check_time()?;
            match received {
                Ok(_) => {} // No datagram queued before the first send can trigger replay.
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    let packet = match first_packet {
                        Some(packet) => packet,
                        None => {
                            let (_, packet) = live.response.first(self.attempt, self.endpoint)?;
                            // Retain the one offered packet across transient failures.
                            first_packet.insert(packet.to_vec())
                        }
                    };
                    live.check_time()?;
                    let sent = self.socket.send_to(packet, self.endpoint);
                    live.check_time()?;
                    return complete_send(sent, packet.len());
                }
                Err(_) => return Err(Failure::Lost),
            }
        }
        Ok(false)
    }
}

pub(super) struct Issued<C, S> {
    bound: BoundSocket<S>,
    live: LiveResponse<C>,
}

enum Received<'a> {
    Interrupted,
    Empty,
    Replay(bool),
    Datagram(SocketAddr, &'a [u8]),
}

impl<C: Clock, S: Datagram> Issued<C, S> {
    pub(super) fn poll_replay(
        active: &mut Option<Self>,
        attempt: Attempt,
        endpoint: SocketAddr,
    ) -> Result<bool, Failure> {
        let mut issued = active.take().ok_or(Failure::InvalidState)?;
        check_scope(
            issued.bound.attempt,
            issued.bound.endpoint,
            attempt,
            endpoint,
        )?;
        let mut sent = false;
        for _ in 0..MAX_RECEIVES_PER_POLL {
            match issued.bound.receive(&mut issued.live)? {
                Received::Replay(replayed) => {
                    sent = replayed;
                    break;
                }
                Received::Empty => break,
                Received::Interrupted | Received::Datagram(..) => {}
            }
        }
        *active = Some(issued);
        Ok(sent)
    }
}

impl<S: Datagram> BoundSocket<S> {
    fn receive<C: Clock>(&mut self, live: &mut LiveResponse<C>) -> Result<Received<'_>, Failure> {
        live.check_time()?;
        let received = self.socket.recv_from(&mut self.buffer);
        live.check_time()?;
        let (len, source) = match received {
            Ok(packet) => packet,
            Err(error) if error.kind() == ErrorKind::Interrupted => {
                return Ok(Received::Interrupted);
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(Received::Empty),
            Err(_) => return Err(Failure::Lost),
        };
        let datagram = self.buffer.get(..len).ok_or(Failure::Lost)?;
        if let Some((endpoint, packet)) = live.response.replay(self.attempt, source, datagram)? {
            let len = packet.len();
            // Matching a duplicate may cross the setup deadline.
            check_time(&live.clock, live.deadline_ms)?;
            let sent = self.socket.send_to(packet, endpoint);
            live.check_time()?;
            return complete_send(sent, len).map(Received::Replay);
        }
        Ok(Received::Datagram(source, datagram))
    }
}

fn complete_send(sent: io::Result<usize>, expected: usize) -> Result<bool, Failure> {
    match sent {
        Ok(len) if len == expected => Ok(true),
        Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
            Ok(false)
        }
        _ => Err(Failure::Lost),
    }
}
