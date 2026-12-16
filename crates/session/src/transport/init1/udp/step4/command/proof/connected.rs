//! Opt-in only for a backend that independently authenticated its own
//! connection. A proof receipt cannot issue or select a driver token.
use super::{
    check_scope, check_time, Clock, CommandSocket, Datagram, Failure, Mode, SocketAddr,
    UdpProofHandoff, UdpSocket,
};
use crate::control::Context;
use crate::transport::{
    client_init::{LiveSetup, SetupBinding},
    Authentication, Backend, Driver, SetupToken, State, VerifiedPeer,
};
use std::{
    io::{self, ErrorKind},
    rc::Rc,
    time::{Duration, Instant},
};

#[cfg(test)]
mod tests;

/// Start once before resolution. Give clones of this one clock to the
/// driver and resolver. The connection keeps the same origin through login.
#[derive(Clone)]
pub struct UdpSetupClock(Rc<Instant>);

impl UdpSetupClock {
    pub fn start() -> Self {
        Self(Rc::new(Instant::now()))
    }

    pub fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }
}

impl Clock for UdpSetupClock {
    fn now_ms(&self) -> u64 {
        self.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
    }
}

impl UdpProofHandoff<UdpSetupClock> {
    /// Use in place of Driver::take_verified_peer for this path. The backend
    /// keeps the handoff in its connection's first slot before returning
    /// independent peer evidence from poll_peer. T is its other private state.
    /// Only the driver-owned slot can receive the freshly issued token.
    pub fn take_verified_peer<B, T>(
        driver: &mut Driver<B, UdpSetupClock>,
        context: Context,
    ) -> Result<VerifiedPeer, Failure>
    where
        B: Backend<Connection = (Option<Self>, T)>,
    {
        let peer = driver.take_verified_peer(context)?;
        let State::Verified((slot, _), _) = &mut driver.state else {
            return Err(Failure::InvalidState);
        };
        let mut handoff = slot.take().ok_or(Failure::InvalidState)?;
        let held = handoff.held.as_ref().ok_or(Failure::InvalidState)?;
        if handoff.verified.is_some() || !peer.matches(driver.setup_token.ok_or(Failure::Stale)?) {
            return Err(Failure::Stale);
        }
        check_driver(held, handoff.local, &driver.clock, driver.deadline, &peer)?;
        handoff.verified = Some(peer.token);
        *slot = Some(handoff);
        Ok(peer)
    }

    /// Call inside `Backend::authenticate` after the independent identity exchange
    /// on this connection. Borrow the one-use binding for later login encoding.
    /// Supply the original local address and deadline. Sample the authenticated
    /// owner and its original clock during the callback. An error closes the socket.
    pub fn into_connected(
        self,
        local: SocketAddr,
        setup: &SetupBinding,
        auth: &Authentication,
        deadline: Duration,
        current: impl FnOnce() -> Option<(LiveSetup, Duration)>,
    ) -> Result<ConnectedUdp, Failure> {
        if self.local != Some(local) {
            return Err(Failure::Endpoint);
        }
        let held = self.held.ok_or(Failure::InvalidState)?;
        let link = Link::new(held, local, self.verified, setup, auth, deadline, current)?;
        Ok(ConnectedUdp(Some(link)))
    }
}

fn check_path<S: Datagram>(
    held: &CommandSocket<UdpSetupClock, S>,
    local: SocketAddr,
) -> Result<(), Failure> {
    if !matches!(held.bound.mode, Mode::Connected)
        || local.port() == 0
        || held.bound.local_addr()? != local
    {
        return Err(Failure::Endpoint);
    }
    held.bound.check_peer()
}

fn check_driver<S: Datagram>(
    held: &CommandSocket<UdpSetupClock, S>,
    local: Option<SocketAddr>,
    clock: &UdpSetupClock,
    deadline: u64,
    peer: &VerifiedPeer,
) -> Result<(), Failure> {
    check_scope(
        held.bound.attempt,
        held.bound.endpoint,
        peer.context().into(),
        peer.endpoint,
    )?;
    if !Rc::ptr_eq(&clock.0, &held.clock.0) || held.deadline_ms != deadline {
        return Err(Failure::Stale);
    }
    check_path(held, local.ok_or(Failure::Endpoint)?)?;
    check_time(clock, deadline)
}

/// Owns the original connected socket under the authenticated setup authority.
/// A failed authority check closes it.
pub struct ConnectedUdp(Option<Link<UdpSocket>>);

type Sample = (LiveSetup, Duration);

struct Link<S> {
    held: CommandSocket<UdpSetupClock, S>,
    local: SocketAddr,
    expected: LiveSetup,
}

impl<S: Datagram> Link<S> {
    fn new(
        held: CommandSocket<UdpSetupClock, S>,
        local: SocketAddr,
        verified: Option<SetupToken>,
        setup: &SetupBinding,
        auth: &Authentication,
        deadline: Duration,
        current: impl FnOnce() -> Option<Sample>,
    ) -> Result<Self, Failure> {
        if verified != Some(auth.token())
            || !setup.matches(auth.token())
            || setup.context() != auth.context()
            || !setup.matches_endpoint(held.bound.endpoint)
            || held.bound.attempt != auth.context().into()
            || deadline != Duration::from_millis(held.deadline_ms)
        {
            return Err(Failure::Stale);
        }
        let expected = LiveSetup {
            context: auth.context(),
            token: auth.token(),
            fingerprint: setup.fingerprint(),
            endpoint: held.bound.endpoint,
        };
        let link = Self {
            held,
            local,
            expected,
        };
        let before = link.held.clock.elapsed();
        let sample = current().ok_or(Failure::Stale)?;
        link.validate(before, sample)?;
        Ok(link)
    }

    fn validate(&self, before: Duration, (live, at): Sample) -> Result<(), Failure> {
        let expected = self.expected;
        if live.context != expected.context
            || live.token != expected.token
            || live.fingerprint != expected.fingerprint
            || live.endpoint != expected.endpoint
        {
            return Err(Failure::Stale);
        }
        check_path(&self.held, self.local)?;
        let now = self.held.clock.elapsed();
        if at < before || at > now {
            return Err(Failure::Stale);
        }
        if now >= Duration::from_millis(self.held.deadline_ms) {
            return Err(Failure::Timeout);
        }
        Ok(())
    }

    fn check_live(
        active: &mut Option<Self>,
        current: impl FnOnce() -> io::Result<Sample>,
    ) -> io::Result<()> {
        let link = active.take().ok_or(ErrorKind::PermissionDenied)?;
        let before = link.held.clock.elapsed();
        link.validate(before, current()?).map_err(|failure| {
            io::Error::from(match failure {
                Failure::Timeout => ErrorKind::TimedOut,
                _ => ErrorKind::PermissionDenied,
            })
        })?;
        *active = Some(link);
        Ok(())
    }
}

impl ConnectedUdp {
    /// Recheck live authority and the original path without sending or receiving.
    /// Read the owner and its original clock during the callback. Return an error
    /// on withdrawal or uncertainty. Any error retires this connection.
    pub fn check_live(
        &mut self,
        current: impl FnOnce() -> io::Result<(LiveSetup, Duration)>,
    ) -> io::Result<()> {
        Link::check_live(&mut self.0, current)
    }
}
