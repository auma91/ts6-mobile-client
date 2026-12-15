//! Connected loopback transport for an independently authenticated setup.

use super::{established, Authentication, Binding, Current, Error, Guard, Port, SetupBinding};
use crate::channel::{ChannelPort, Ingress, Route};
use std::{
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
    route: Box<dyn FnMut() -> Option<Route> + 'a>,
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
            ingress: None,
        })
    }

    /// Install before login. Registration's first route check activates lookup.
    /// Consume independent, original evidence for this exact datagram once.
    /// Never derive it from the current placement or from packet order alone.
    pub fn with_channel(
        mut self,
        route: impl FnMut() -> Option<Route> + 'a,
        lookup: impl FnMut(&[u8]) -> Option<Ingress> + 'a,
    ) -> Self {
        self.channel = Some(Evidence {
            route: Box::new(route),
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
        if let Some(channel) = self.channel.as_mut().filter(|c| c.checked.is_some()) {
            // Recheck the route that Checked used, including send permission.
            // The route callback must not extend the authorization window.
            if (channel.route)() != channel.checked {
                self.guard = None;
                return Err(ErrorKind::PermissionDenied.into());
            }
            self.sample().ok_or(ErrorKind::PermissionDenied)?;
        }
        Ok(binding.peer)
    }
}

impl Port for UdpPort<'_> {
    fn sample(&mut self) -> Option<(Binding, Duration)> {
        self.ingress = None;
        let mut guard = self.guard.take()?;
        guard.check().ok()?;
        let live = guard.expected;
        self.guard = Some(guard);
        Some((live.binding, live.now))
    }

    fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let peer = self.check_io()?;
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

    fn send_to(&mut self, bytes: &[u8], peer: SocketAddr) -> io::Result<usize> {
        self.ingress = None;
        if !peer.ip().is_loopback() || peer.port() == 0 || bytes.len() > LIMIT || bytes.is_empty() {
            return Err(ErrorKind::InvalidInput.into());
        }
        if peer != self.check_io()? {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let sent = self.socket.send(bytes);
        self.check_io()?;
        sent
    }
}

impl ChannelPort for UdpPort<'_> {
    fn route(&mut self) -> Option<Route> {
        self.sample()?;
        let channel = self.channel.as_mut()?;
        let token = self.guard.as_ref()?.expected.token;
        let route = (channel.route)().filter(|route| route.belongs_to(token));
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
