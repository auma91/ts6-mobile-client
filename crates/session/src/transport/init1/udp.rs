//! Single-owner, loopback-only UDP driver for the pre-identity opening.

use super::{
    Challenge, ClientBuild, Clock, Opening, Puzzle, SolvedChallenge, State, CHALLENGE_LEN,
    SERVER_HEADER,
};
use crate::transport::resolver::{PlatformDns, Resolver};
use crate::transport::{Attempt, Failure};
use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::task::Poll;

mod step4;
pub use step4::{
    InitialCommandDeframer, UdpCommandHandoff, UdpCommandReceive, UdpIssuedResponse, UdpStep4,
};

const MAX_RECEIVES_PER_POLL: usize = 8;
const MAX_OPENING_DATAGRAM: usize = SERVER_HEADER.len() + 1 + CHALLENGE_LEN;
// Accommodate any ordinary UDP datagram before checking the opening size.
// This also avoids Windows' message-size error on an ordinary oversized packet.
const UDP_BUFFER_SIZE: usize = 65_536;

#[cfg(test)]
mod tests;

/// Explicit owner authorization for one local exchange using this build.
/// The caller is responsible for authorizing the exact descriptor and route.
pub struct LoopbackAuthorization<'a> {
    build: &'a ClientBuild<'a>,
}

impl<'a> LoopbackAuthorization<'a> {
    pub fn for_build(build: &'a ClientBuild<'a>) -> Self {
        Self { build }
    }

    /// Call after destination approval, using the active attempt and the exact
    /// preview address. Consumes the one-use resolver preview without socket I/O.
    pub fn begin<D: PlatformDns, C: Clock + Clone>(
        self,
        resolver: &mut Resolver<D, C>,
        attempt: Attempt,
        endpoint: SocketAddr,
        unix_seconds: u32,
        nonce: [u8; 4],
    ) -> Result<AuthorizedOpening<C>, Failure> {
        if !resolver.matches_server(attempt.server) {
            return Err(Failure::Stale);
        }
        loopback_bind(endpoint)?;
        // The codec retains only the revision. Use the authorized descriptor
        // itself when creating the opening from the exact epoch and preview.
        let opening =
            resolver.begin_init1(attempt.epoch, endpoint, self.build, unix_seconds, nonce)?;
        Ok(AuthorizedOpening { opening })
    }
}

/// A freshly approved opening built with explicit same-build authorization.
pub struct AuthorizedOpening<C> {
    opening: Opening<C>,
}

/// Owns one nonblocking socket and the exchange. Drop to cancel immediately.
pub struct UdpOpening<C> {
    exchange: Option<Exchange<C, UdpSocket>>,
}

/// Holds the original socket open alongside its unauthenticated puzzle.
/// The owner can poll the puzzle while retaining the original local port.
pub struct PuzzleHandoff<C> {
    exchange: PuzzleExchange<C, UdpSocket>,
}

impl<C> PuzzleHandoff<C> {
    pub fn local_addr(&self) -> Result<SocketAddr, Failure> {
        self.exchange.bound.local_addr()
    }

    /// Opt in to step 4 on this exchange's original loopback socket. Call
    /// before `poll_puzzle` returns Ready. The driver accepts no external solution.
    pub fn into_step4(self) -> UdpStep4<C> {
        UdpStep4::new(self.exchange)
    }
}

impl<C: Clock> PuzzleHandoff<C> {
    /// Advance the existing cooperative puzzle without sending any datagrams.
    pub fn poll_puzzle(&mut self, budget: u32) -> Poll<Result<SolvedChallenge<C>, Failure>> {
        self.exchange.puzzle.poll(budget)
    }
}

impl<C: Clock> UdpOpening<C> {
    /// Bind one ephemeral loopback socket in the approved address family.
    /// The owner polls the receive queue before the first send of each step.
    pub fn bind(authorized: AuthorizedOpening<C>) -> Result<Self, Failure> {
        let mut opening = authorized.opening;
        let local = loopback_bind(opening.endpoint)?;
        opening.now()?;
        let socket = UdpSocket::bind(local).map_err(|_| Failure::Lost)?;
        socket.set_nonblocking(true).map_err(|_| Failure::Lost)?;
        opening.now()?;
        Ok(Self {
            exchange: Some(Exchange::new(opening, socket)),
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, Failure> {
        self.exchange
            .as_ref()
            .ok_or(Failure::InvalidState)?
            .socket
            .local_addr()
            .map_err(|_| Failure::Lost)
    }

    /// Attempt at most one send and eight receives. Schedule another owner
    /// turn after Pending. Ready is terminal, including scope and I/O errors.
    pub fn poll(
        &mut self,
        attempt: Attempt,
        endpoint: SocketAddr,
    ) -> Poll<Result<PuzzleHandoff<C>, Failure>> {
        Exchange::poll(&mut self.exchange, attempt, endpoint)
            .map_ok(|exchange| PuzzleHandoff { exchange })
    }
}

fn loopback_bind(endpoint: SocketAddr) -> Result<SocketAddr, Failure> {
    if !endpoint.ip().is_loopback() || endpoint.port() == 0 {
        return Err(Failure::Endpoint);
    }
    let local = match endpoint.ip() {
        IpAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
    };
    Ok(SocketAddr::new(local, 0))
}

fn check_scope(
    approved_attempt: Attempt,
    approved_endpoint: SocketAddr,
    attempt: Attempt,
    endpoint: SocketAddr,
) -> Result<(), Failure> {
    if attempt != approved_attempt {
        return Err(Failure::Stale);
    }
    if endpoint != approved_endpoint {
        return Err(Failure::Endpoint);
    }
    Ok(())
}

// Keep the port private so the only production path owns a real socket and
// always uses the loopback bind above. Unit tests supply an in-memory port.
trait Datagram {
    fn send_to(&mut self, payload: &[u8], endpoint: SocketAddr) -> io::Result<usize>;
    fn recv_from(&mut self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)>;
}

impl Datagram for UdpSocket {
    fn send_to(&mut self, payload: &[u8], endpoint: SocketAddr) -> io::Result<usize> {
        UdpSocket::send_to(self, payload, endpoint)
    }

    fn recv_from(&mut self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        UdpSocket::recv_from(self, buffer)
    }
}

struct Exchange<C, S> {
    opening: Opening<C>,
    socket: S,
    buffer: Box<[u8]>,
}

struct BoundSocket<S> {
    socket: S,
    buffer: Box<[u8]>,
    attempt: Attempt,
    endpoint: SocketAddr,
}

impl BoundSocket<UdpSocket> {
    fn local_addr(&self) -> Result<SocketAddr, Failure> {
        self.socket.local_addr().map_err(|_| Failure::Lost)
    }
}

struct PuzzleExchange<C, S> {
    bound: BoundSocket<S>,
    puzzle: Puzzle<C>,
}

impl<C: Clock, S: Datagram> Exchange<C, S> {
    fn new(opening: Opening<C>, socket: S) -> Self {
        Self {
            opening,
            socket,
            buffer: vec![0; UDP_BUFFER_SIZE].into_boxed_slice(),
        }
    }

    fn poll(
        active: &mut Option<Self>,
        attempt: Attempt,
        endpoint: SocketAddr,
    ) -> Poll<Result<PuzzleExchange<C, S>, Failure>> {
        let Some(mut exchange) = active.take() else {
            return Poll::Ready(Err(Failure::InvalidState));
        };
        check_scope(
            exchange.opening.attempt,
            exchange.opening.endpoint,
            attempt,
            endpoint,
        )?;
        if let Some(challenge) = exchange.poll_challenge()? {
            let bound = BoundSocket {
                socket: exchange.socket,
                buffer: exchange.buffer,
                attempt: exchange.opening.attempt,
                endpoint: exchange.opening.endpoint,
            };
            let puzzle = exchange.opening.into_puzzle(challenge)?;
            return Poll::Ready(Ok(PuzzleExchange { bound, puzzle }));
        }
        *active = Some(exchange);
        Poll::Pending
    }

    fn poll_challenge(&mut self) -> Result<Option<Challenge>, Failure> {
        let attempt = self.opening.attempt;
        let first_send = matches!(self.opening.state, State::Hello | State::Echo);
        for _ in 0..MAX_RECEIVES_PER_POLL {
            self.opening.now()?;
            let received = self.socket.recv_from(&mut self.buffer);
            self.opening.now()?;
            match received {
                Ok((len, source)) if !first_send && len <= MAX_OPENING_DATAGRAM => {
                    let challenge = self.opening.receive(attempt, source, &self.buffer[..len])?;
                    if challenge.is_some() || self.opening.state == State::Echo {
                        return Ok(challenge);
                    }
                }
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    self.send()?;
                    return Ok(None);
                }
                Err(_) => return Err(Failure::Lost),
            }
        }
        // A first send needs an empty-queue observation on this turn. For an
        // already sent step, process replies first and keep retries bounded.
        if !first_send {
            self.send()?;
        }
        Ok(None)
    }

    fn send(&mut self) -> Result<(), Failure> {
        let state = self.opening.state;
        let retry_at = self.opening.retry_at;
        let Some((endpoint, payload)) = self.opening.outbound()? else {
            return Ok(());
        };
        let len = payload.len();
        let sent = self.socket.send_to(payload, endpoint);
        self.opening.now()?;
        match sent {
            Ok(sent) if sent == len => Ok(()),
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                // The codec advances on offer. Restore the state and timer so
                // an unsent first packet must drain the queue again next turn.
                self.opening.state = state;
                self.opening.retry_at = retry_at;
                Ok(())
            }
            _ => Err(Failure::Lost),
        }
    }
}
