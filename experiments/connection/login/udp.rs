//! Connected loopback transport for an independently authenticated setup.

use super::{established, Authentication, Binding, Current, Error, Guard, Port, SetupBinding};
use crate::channel::{is_command, ChannelGuard, ChannelPort, Ingress, Route};
use std::{
    cell::Cell,
    io::{self, ErrorKind},
    net::{SocketAddr, UdpSocket},
    time::Duration,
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
    socket: UdpSocket,
    local: SocketAddr,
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
            socket,
            local,
            guard: Some(guard),
            channel: None,
            owner: None,
            ingress: None,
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
        self.channel = Some(Evidence {
            route,
            lookup: Box::new(lookup),
            checked: None,
        });
        self
    }

    fn check_io(&mut self) -> io::Result<SocketAddr> {
        let guard = self.guard.as_ref().ok_or(ErrorKind::PermissionDenied)?;
        if self.socket.local_addr().ok() != Some(self.local)
            || self.socket.peer_addr().ok() != Some(guard.expected.binding.peer)
        {
            self.guard = None;
            return Err(ErrorKind::PermissionDenied.into());
        }
        let (binding, _) = self.sample().ok_or(ErrorKind::PermissionDenied)?;
        Ok(binding.peer)
    }

    fn before_io(&mut self, cutoff: Duration) -> io::Result<(SocketAddr, Duration)> {
        let peer = self.check_io()?;
        // A wrapper that fails to forward registration must not silently
        // fall back to the pre-channel write policy.
        if self.channel.as_ref().is_some_and(|c| c.checked.is_some()) && self.owner.is_none() {
            self.guard = None;
            return Err(ErrorKind::PermissionDenied.into());
        }
        let guard = self.guard.as_ref().ok_or(ErrorKind::PermissionDenied)?;
        let closing = self.owner.as_ref().and_then(ChannelGuard::quit_deadline);
        if guard.expected.now >= guard.deadline.min(cutoff)
            || closing.is_some_and(|deadline| guard.expected.now >= deadline)
        {
            return Err(ErrorKind::TimedOut.into());
        }
        Ok((peer, guard.expected.now))
    }
}

impl Port for UdpPort<'_> {
    fn sample(&mut self) -> Option<(Binding, Duration)> {
        self.ingress = None;
        let mut guard = self.guard.take()?;
        // A closing turn can still authenticate a denial on the last read.
        // Report its actual time to Established, even after a completed ACK.
        // before_io independently prevents any new operation at the cutoff.
        if self
            .owner
            .as_ref()
            .and_then(ChannelGuard::quit_deadline)
            .is_some()
        {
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
        Some((live.binding, live.now))
    }

    fn recv_from(&mut self, buf: &mut [u8], cutoff: Duration) -> io::Result<(usize, SocketAddr)> {
        let (peer, _) = self.before_io(cutoff)?;
        let mut packet = [0; LIMIT + 1];
        let received = self.socket.recv_from(&mut packet);
        self.check_io()?;
        let (len, source) = received?;
        if source != peer || len > LIMIT || len > buf.len() {
            return Err(ErrorKind::InvalidData.into());
        }
        if let Some(channel) = self.channel.as_mut().filter(|c| c.checked.is_some()) {
            let origin = (channel.lookup)(&packet[..len]).ok_or(ErrorKind::InvalidData)?;
            self.check_io()?;
            self.ingress = Some(origin);
        }
        buf[..len].copy_from_slice(&packet[..len]);
        Ok((len, source))
    }

    fn send_to(&mut self, bytes: &[u8], peer: SocketAddr, cutoff: Duration) -> io::Result<usize> {
        self.ingress = None;
        if !peer.ip().is_loopback() || peer.port() == 0 || bytes.len() > LIMIT || bytes.is_empty() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let (approved, now) = self.before_io(cutoff)?;
        if peer != approved {
            return Err(ErrorKind::PermissionDenied.into());
        }
        if let Some(owner) = &self.owner {
            let command = is_command(bytes)?;
            let channel = self.channel.as_mut().ok_or(ErrorKind::PermissionDenied)?;
            let checked = channel.checked.ok_or(ErrorKind::PermissionDenied)?;
            owner.check(checked, now, command)?;
        }
        let sent = self.socket.send(bytes);
        self.check_io()?;
        sent
    }
}

impl ChannelPort for UdpPort<'_> {
    fn install_guard(&mut self, guard: ChannelGuard) {
        self.owner = Some(guard);
    }

    fn route(&mut self) -> Option<Route> {
        self.sample()?;
        let channel = self.channel.as_mut()?;
        let token = self.guard.as_ref()?.expected.token;
        let route = channel.route.get().filter(|route| route.belongs_to(token));
        if route.is_none() {
            self.guard = None;
        }
        channel.checked = route;
        route
    }

    fn ingress(&mut self) -> Option<Ingress> {
        let origin = self.ingress.take()?;
        self.check_io().ok()?;
        Some(origin)
    }
}
