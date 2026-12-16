//! Single-owner UDP opening on a loopback bind or a host-approved connected socket.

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
    ConnectedUdp, InitialCommandDeframer, UdpCommandHandoff, UdpCommandReceive, UdpIssuedResponse,
    UdpProof, UdpProofHandoff, UdpSetupClock, UdpStep4,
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

    /// Opt in to step 4 on this exchange's original socket. Call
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
            exchange: Some(Exchange::new(opening, socket, Mode::Loopback)),
        })
    }

    /// Adopt a fresh socket after the foreground host explicitly approves the
    /// build and exact resolver preview for this attempt. The host must connect
    /// it once, without prior traffic, and retain no clones or other handles.
    /// Socket history and exclusive ownership cannot be verified by inspection.
    ///
    /// Requires an untouched opening from [Resolver::begin_init1]. Sets the
    /// socket nonblocking without binding, connecting or transmitting. Poll as
    /// for [Self::bind]. This exchange grants no trust or login authority.
    pub fn adopt_connected(
        opening: Opening<C>,
        attempt: Attempt,
        endpoint: SocketAddr,
        socket: UdpSocket,
    ) -> Result<Self, Failure> {
        Ok(Self {
            exchange: Some(Exchange::adopt_connected(
                opening,
                attempt,
                endpoint,
                socket,
                Mode::Connected,
            )?),
        })
    }

    /// Adopt a fresh connected socket under the same route and ownership
    /// requirements as [Self::adopt_connected], using an untouched Windows
    /// revision-only opening from [Resolver::begin_clientek]. Complete its
    /// proof with [UdpProof::poll_disposable] to send and close the socket.
    pub fn adopt_clientek_connected(
        opening: Opening<C>,
        attempt: Attempt,
        endpoint: SocketAddr,
        socket: UdpSocket,
    ) -> Result<Self, Failure> {
        Ok(Self {
            exchange: Some(Exchange::adopt_connected(
                opening,
                attempt,
                endpoint,
                socket,
                Mode::ClientEk,
            )?),
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, Failure> {
        self.exchange
            .as_ref()
            .ok_or(Failure::InvalidState)?
            .bound
            .local_addr()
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

// Only the private loopback bind can select unconnected writes. Never infer
// the mode from peer_addr: a lost connection must not enable send_to.
enum Mode {
    Loopback,
    Connected,
    ClientEk,
}

// Production owns a real socket. Unit tests supply an in-memory port.
trait Datagram {
    fn local_addr(&self) -> io::Result<SocketAddr>;
    fn peer_addr(&self) -> io::Result<SocketAddr>;
    fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()>;
    fn send(&mut self, payload: &[u8]) -> io::Result<usize>;
    fn send_to(&mut self, payload: &[u8], endpoint: SocketAddr) -> io::Result<usize>;
    fn recv_from(&mut self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)>;
}

impl Datagram for UdpSocket {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        UdpSocket::local_addr(self)
    }

    fn peer_addr(&self) -> io::Result<SocketAddr> {
        UdpSocket::peer_addr(self)
    }

    fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        UdpSocket::set_nonblocking(self, nonblocking)
    }

    fn send(&mut self, payload: &[u8]) -> io::Result<usize> {
        UdpSocket::send(self, payload)
    }

    fn send_to(&mut self, payload: &[u8], endpoint: SocketAddr) -> io::Result<usize> {
        UdpSocket::send_to(self, payload, endpoint)
    }

    fn recv_from(&mut self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        UdpSocket::recv_from(self, buffer)
    }
}

struct Exchange<C, S> {
    opening: Opening<C>,
    bound: BoundSocket<S>,
}

struct BoundSocket<S> {
    socket: S,
    mode: Mode,
    buffer: Box<[u8]>,
    attempt: Attempt,
    endpoint: SocketAddr,
}

impl<S: Datagram> BoundSocket<S> {
    fn local_addr(&self) -> Result<SocketAddr, Failure> {
        self.socket.local_addr().map_err(|_| Failure::Lost)
    }

    fn check_peer(&self) -> Result<(), Failure> {
        if !matches!(self.mode, Mode::Loopback)
            && self.socket.peer_addr().map_err(|_| Failure::Endpoint)? != self.endpoint
        {
            return Err(Failure::Endpoint);
        }
        Ok(())
    }

    // Keep peer validation next to the syscall, after any host callbacks.
    // A transient failure leaves retry policy to the current protocol owner.
    fn send(&mut self, payload: &[u8]) -> Result<bool, Failure> {
        self.check_peer()?;
        let sent = match self.mode {
            Mode::Loopback => self.socket.send_to(payload, self.endpoint),
            Mode::Connected | Mode::ClientEk => self.socket.send(payload),
        };
        match sent {
            Ok(len) if len == payload.len() => Ok(true),
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                Ok(false)
            }
            _ => Err(Failure::Lost),
        }
    }
}

struct PuzzleExchange<C, S> {
    bound: BoundSocket<S>,
    puzzle: Puzzle<C>,
}

impl<C: Clock, S: Datagram> Exchange<C, S> {
    fn new(opening: Opening<C>, socket: S, mode: Mode) -> Self {
        Self {
            bound: BoundSocket {
                socket,
                mode,
                buffer: vec![0; UDP_BUFFER_SIZE].into_boxed_slice(),
                attempt: opening.attempt,
                endpoint: opening.endpoint,
            },
            opening,
        }
    }

    fn adopt_connected(
        mut opening: Opening<C>,
        attempt: Attempt,
        endpoint: SocketAddr,
        socket: S,
        mode: Mode,
    ) -> Result<Self, Failure> {
        check_scope(opening.attempt, opening.endpoint, attempt, endpoint)?;
        let build_required = match mode {
            Mode::Connected => true,
            Mode::ClientEk => false,
            Mode::Loopback => return Err(Failure::InvalidState),
        };
        if opening.build_checked != build_required
            || opening.state != State::Hello
            || opening.retry_at != 0
            || opening.received.is_some()
        {
            return Err(Failure::InvalidState);
        }
        opening.now()?;
        let unscoped = |addr| !matches!(addr, SocketAddr::V6(v6) if v6.scope_id() != 0);
        if endpoint.port() == 0 || !unscoped(endpoint) {
            return Err(Failure::Endpoint);
        }
        let mut exchange = Self::new(opening, socket, mode);
        let local = exchange.bound.local_addr()?;
        if local.is_ipv4() != endpoint.is_ipv4() || local.port() == 0 || !unscoped(local) {
            return Err(Failure::Endpoint);
        }
        exchange.bound.check_peer()?;
        exchange
            .bound
            .socket
            .set_nonblocking(true)
            .map_err(|_| Failure::Lost)?;
        exchange.opening.now()?;
        Ok(exchange)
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
            let puzzle = exchange.opening.into_puzzle(challenge)?;
            return Poll::Ready(Ok(PuzzleExchange {
                bound: exchange.bound,
                puzzle,
            }));
        }
        *active = Some(exchange);
        Poll::Pending
    }

    fn poll_challenge(&mut self) -> Result<Option<Challenge>, Failure> {
        let attempt = self.opening.attempt;
        let first_send = matches!(self.opening.state, State::Hello | State::Echo);
        for _ in 0..MAX_RECEIVES_PER_POLL {
            self.opening.now()?;
            self.bound.check_peer()?;
            let received = self.bound.socket.recv_from(&mut self.bound.buffer);
            self.opening.now()?;
            match received {
                Ok((len, source)) if !first_send && len <= MAX_OPENING_DATAGRAM => {
                    let challenge =
                        self.opening
                            .receive(attempt, source, &self.bound.buffer[..len])?;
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
        let Some((_, payload)) = self.opening.outbound()? else {
            return Ok(());
        };
        let sent = self.bound.send(payload);
        self.opening.now()?;
        if !sent? {
            // The codec advances on offer. Restore the state and timer so
            // an unsent first packet must drain the queue again next turn.
            self.opening.state = state;
            self.opening.retry_at = retry_at;
        }
        Ok(())
    }
}
