//! Connected transport for an independently authenticated setup.

use super::{established, Authentication, Binding, Current, Error, Guard, Port, SetupBinding};
use crate::channel::{is_command, ChannelGuard, ChannelPort, Ingress, Route};
use std::{
    cell::Cell,
    io::{self, ErrorKind},
    net::{SocketAddr, UdpSocket},
    time::Duration,
};
use ts6_session::transport::{
    client_init::LiveSetup,
    init1::udp::{ConnectedUdp, UdpProofHandoff, UdpSetupClock},
    Failure,
};

// The established framing limit includes the tag and header. One extra byte
// detects truncation on platforms which don't return a message-size error.
const LIMIT: usize = 500;

type Lookup<'a> = dyn FnMut(&[u8]) -> Option<Ingress> + 'a;
type Sample<'a> = Box<dyn FnMut() -> Option<Current> + 'a>;

struct Evidence<'a> {
    route: &'a Cell<Option<Route>>,
    lookup: Box<Lookup<'a>>,
    checked: Option<Route>,
}

/// Move directly into Established. No socket clones, concurrent readers,
/// opening traffic or setup reuse. Drop on teardown, including between turns.
pub struct UdpPort<'a> {
    socket: Socket,
    checks: Checks<'a>,
}

enum Socket {
    Loopback(UdpSocket, SocketAddr),
    Proof(Box<ConnectedUdp>),
}

pub(super) struct Checks<'a> {
    guard: Option<Guard<Sample<'a>>>,
    channel: Option<Evidence<'a>>,
    owner: Option<ChannelGuard>,
    ingress: Option<Ingress>,
}

impl<'a> UdpPort<'a> {
    /// Supply the original local endpoint, verified setup and absolute cutoff.
    /// Read the live authenticated connection on every call, including consent
    /// for this traffic. Return None on cancellation, loss or uncertainty.
    pub fn new(
        socket: UdpSocket,
        local: SocketAddr,
        setup: &SetupBinding,
        auth: &Authentication,
        binding: Binding,
        deadline: Duration,
        current: impl FnMut() -> Option<Current> + 'a,
    ) -> Result<Self, Error> {
        if [local, binding.peer]
            .iter()
            .any(|addr| !addr.ip().is_loopback() || addr.port() == 0)
        {
            return Err(Error::Stale);
        }
        let current: Sample<'a> = Box::new(current);
        let guard = Guard::new(setup, auth, binding, deadline, current)?;
        if socket.local_addr().ok() != Some(local) || socket.peer_addr().ok() != Some(binding.peer)
        {
            return Err(Error::Stale);
        }
        socket
            .set_nonblocking(true)
            .map_err(|_| Error::Transport(established::Error::Io))?;
        Ok(Self {
            socket: Socket::Loopback(socket, local),
            checks: Checks::new(guard),
        })
    }

    /// Only inside Backend::authenticate after completing identity exchange on
    /// this driver's verified connection. Supply the original local address,
    /// absolute driver deadline and fresh Current with UdpSetupClock::elapsed().
    pub fn from_proof(
        handoff: UdpProofHandoff<UdpSetupClock>,
        local: SocketAddr,
        setup: &SetupBinding,
        auth: &Authentication,
        binding: Binding,
        deadline: Duration,
        current: impl FnMut() -> Option<Current> + 'a,
    ) -> Result<Self, Error> {
        let current: Sample<'a> = Box::new(current);
        let mut guard = Guard::new(setup, auth, binding, deadline, current)?;
        let mut denied = None;
        let socket = handoff
            .into_connected(local, setup, auth, deadline, || {
                if let Err(error) = guard.check() {
                    denied = Some(error);
                    return None;
                }
                Some(live(guard.expected))
            })
            .map_err(|failure| {
                denied.unwrap_or(match failure {
                    Failure::Timeout => Error::Expired,
                    Failure::Lost => Error::Transport(established::Error::Io),
                    _ => Error::Stale,
                })
            })?;
        Ok(Self {
            socket: Socket::Proof(Box::new(socket)),
            checks: Checks::new(guard),
        })
    }

    /// Publish the route on this serialized owner. Reading it must not run
    /// another callback after the final clock and authorization sample.
    /// Install before login. Registration's first route check activates lookup.
    /// Consume independent, original evidence for this exact datagram once.
    /// Never derive it from the current placement or from packet order alone.
    pub fn with_channel(
        mut self,
        route: &'a Cell<Option<Route>>,
        lookup: impl FnMut(&[u8]) -> Option<Ingress> + 'a,
    ) -> Self {
        self.checks.channel = Some(Evidence {
            route,
            lookup: Box::new(lookup),
            checked: None,
        });
        self
    }

    fn check_io(&mut self) -> io::Result<Current> {
        match &mut self.socket {
            Socket::Loopback(socket, local) => self.checks.loopback(socket, *local),
            Socket::Proof(socket) => {
                let closing = self.checks.quit_deadline();
                let sample = || {
                    self.checks
                        .sample()
                        .map(live)
                        .ok_or(ErrorKind::PermissionDenied.into())
                };
                let observed = if let Some(deadline) = closing {
                    Some(socket.sample_quit(deadline, sample)?)
                } else {
                    socket.check_live(sample)?;
                    None
                };
                let guard = self
                    .checks
                    .guard
                    .as_mut()
                    .ok_or(ErrorKind::PermissionDenied)?;
                // The original clock can cross expiry during the path check.
                if let Some(now) = observed {
                    guard.expected.now = now;
                }
                Ok(guard.expected)
            }
        }
    }
}

fn live(current: Current) -> (LiveSetup, Duration) {
    (
        LiveSetup {
            context: current.context,
            token: current.token,
            fingerprint: current.fingerprint,
            endpoint: current.binding.peer,
        },
        current.now,
    )
}

impl<'a> Checks<'a> {
    pub(super) fn new(guard: Guard<Sample<'a>>) -> Self {
        Self {
            guard: Some(guard),
            channel: None,
            owner: None,
            ingress: None,
        }
    }

    fn loopback(&mut self, socket: &UdpSocket, local: SocketAddr) -> io::Result<Current> {
        let guard = self.guard.as_ref().ok_or(ErrorKind::PermissionDenied)?;
        if socket.local_addr().ok() != Some(local)
            || socket.peer_addr().ok() != Some(guard.expected.binding.peer)
        {
            self.guard = None;
            return Err(ErrorKind::PermissionDenied.into());
        }
        self.sample().ok_or(ErrorKind::PermissionDenied.into())
    }

    fn quit_deadline(&self) -> Option<Duration> {
        self.owner.as_ref().and_then(ChannelGuard::quit_deadline)
    }

    fn before_io(&mut self, cutoff: Duration, send: Option<(&[u8], SocketAddr)>) -> io::Result<()> {
        // A wrapper that fails to forward registration must not silently
        // fall back to the pre-channel write policy.
        if self.channel.as_ref().is_some_and(|c| c.checked.is_some()) && self.owner.is_none() {
            self.guard = None;
            return Err(ErrorKind::PermissionDenied.into());
        }
        let guard = self.guard.as_ref().ok_or(ErrorKind::PermissionDenied)?;
        let closing = self.quit_deadline();
        if guard.expected.now >= guard.deadline.min(cutoff)
            || closing.is_some_and(|deadline| guard.expected.now >= deadline)
        {
            return Err(ErrorKind::TimedOut.into());
        }
        if let Some((bytes, peer)) = send {
            if peer != guard.expected.binding.peer {
                return Err(ErrorKind::PermissionDenied.into());
            }
            if let Some(owner) = &self.owner {
                let checked = self
                    .channel
                    .as_ref()
                    .and_then(|c| c.checked)
                    .ok_or(ErrorKind::PermissionDenied)?;
                owner.check(checked, guard.expected.now, is_command(bytes)?)?;
            }
        }
        Ok(())
    }

    // The connected owner invokes this immediately before and after I/O.
    // A completed operation still needs a fresh authority and route sample.
    pub(super) fn approval<'b>(
        &'b mut self,
        cutoff: Duration,
        send: Option<(&'b [u8], SocketAddr)>,
    ) -> impl FnMut() -> io::Result<(LiveSetup, Duration)> + 'b + use<'a, 'b> {
        let mut first = true;
        move || {
            let current = self.sample().ok_or(ErrorKind::PermissionDenied)?;
            if std::mem::take(&mut first) {
                self.before_io(cutoff, send)?;
            }
            Ok(live(current))
        }
    }

    fn sample(&mut self) -> Option<Current> {
        self.ingress = None;
        let mut guard = self.guard.take()?;
        // A closing turn can still authenticate a denial on the last read.
        // Report its actual time to Established, even after a completed ACK.
        // before_io independently prevents any new operation at the cutoff.
        if self.quit_deadline().is_some() {
            guard.refresh().ok()?;
        } else {
            guard.check().ok()?;
        }
        // No callback after the authority sample. A transition to receive-only
        // retains placement for reads, receipts and graceful disconnect.
        if let Some(channel) = self.channel.as_mut() {
            if let Some(previous) = channel.checked {
                let route = channel.route.get()?;
                if !previous.same_placement(route) {
                    return None;
                }
                channel.checked = Some(route);
            }
        }
        let live = guard.expected;
        self.guard = Some(guard);
        Some(live)
    }
}

impl Port for UdpPort<'_> {
    fn sample(&mut self) -> Option<(Binding, Duration)> {
        let current = self.check_io().ok()?;
        Some((current.binding, current.now))
    }

    fn recv_from(&mut self, buf: &mut [u8], cutoff: Duration) -> io::Result<(usize, SocketAddr)> {
        let mut packet = [0; LIMIT + 1];
        let (len, source) = match &mut self.socket {
            Socket::Loopback(socket, local) => {
                let peer = self.checks.loopback(socket, *local)?.binding.peer;
                self.checks.before_io(cutoff, None)?;
                let received = socket.recv_from(&mut packet);
                self.checks.loopback(socket, *local)?;
                let (len, source) = received?;
                if source != peer {
                    return Err(ErrorKind::InvalidData.into());
                }
                (len, source)
            }
            Socket::Proof(socket) => {
                let (frame, source) =
                    socket.receive_frame(cutoff, self.checks.approval(cutoff, None))?;
                packet[..frame.len()].copy_from_slice(frame);
                (frame.len(), source)
            }
        };
        if len > LIMIT || len > buf.len() {
            return Err(ErrorKind::InvalidData.into());
        }
        if let Some(channel) = self.checks.channel.as_mut().filter(|c| c.checked.is_some()) {
            let origin = (channel.lookup)(&packet[..len]).ok_or(ErrorKind::InvalidData)?;
            self.check_io()?;
            self.checks.ingress = Some(origin);
        }
        buf[..len].copy_from_slice(&packet[..len]);
        Ok((len, source))
    }

    fn send_to(&mut self, bytes: &[u8], peer: SocketAddr, cutoff: Duration) -> io::Result<usize> {
        self.checks.ingress = None;
        if peer.port() == 0 || bytes.len() > LIMIT || bytes.is_empty() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let send = Some((bytes, peer));
        match &mut self.socket {
            Socket::Loopback(socket, local) => {
                if !peer.ip().is_loopback() {
                    return Err(ErrorKind::InvalidInput.into());
                }
                self.checks.loopback(socket, *local)?;
                self.checks.before_io(cutoff, send)?;
                let sent = socket.send(bytes);
                self.checks.loopback(socket, *local)?;
                sent
            }
            Socket::Proof(socket) => {
                socket.send_frame(bytes, cutoff, self.checks.approval(cutoff, send))
            }
        }
    }
}

impl ChannelPort for UdpPort<'_> {
    fn install_guard(&mut self, guard: ChannelGuard) {
        self.checks.owner = Some(guard);
    }

    fn route(&mut self) -> Option<Route> {
        self.sample()?;
        let channel = self.checks.channel.as_mut()?;
        let token = self.checks.guard.as_ref()?.expected.token;
        let route = channel.route.get().filter(|route| route.belongs_to(token));
        if route.is_none() {
            self.checks.guard = None;
        }
        channel.checked = route;
        route
    }

    fn ingress(&mut self) -> Option<Ingress> {
        let origin = self.checks.ingress.take()?;
        self.check_io().ok()?;
        Some(origin)
    }
}
