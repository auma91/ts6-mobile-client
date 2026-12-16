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

/// Exclusive connected Command/ACK transport. No address selection, raw
/// handle access or other packet types. A failed authority check retires it.
pub struct ConnectedUdp(Option<Link<UdpSocket>>);

struct Link<S> {
    held: CommandSocket<UdpSetupClock, S>,
    local: SocketAddr,
    expected: LiveSetup,
    quit_deadline: Option<Duration>,
    io: PacketIo,
}

enum PacketIo {
    Open,
    ExpiryObserved,
    // One Checked::sample brackets route() with two samples. All three
    // calls independently revalidate the proof socket through sample_quit.
    FinalCheck(u8),
}

type Sample = (LiveSetup, Duration);

enum Check {
    Live(Duration),
    Observe,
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
            quit_deadline: None,
            io: PacketIo::Open,
        };
        let before = link.held.clock.elapsed();
        let sample = current().ok_or(Failure::Stale)?;
        link.validate(before, sample, Check::Live(deadline))?;
        Ok(link)
    }

    fn validate(
        &self,
        before: Duration,
        (live, at): Sample,
        check: Check,
    ) -> Result<Duration, Failure> {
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
        let deadline = Duration::from_millis(self.held.deadline_ms);
        let cutoff = match (check, self.quit_deadline) {
            (Check::Live(limit), quit) => limit.min(quit.unwrap_or(deadline)),
            // Only the terminal drain can inspect an already completed operation
            // at expiry. It still needs the original path and fresh authority.
            (Check::Observe, Some(_)) => return Ok(now),
            (Check::Observe, None) => deadline,
        };
        if now >= cutoff || now >= deadline {
            return Err(Failure::Timeout);
        }
        Ok(now)
    }

    fn quit_expired(&self, now: Duration) -> bool {
        self.quit_deadline
            .is_some_and(|quit| now >= quit.min(Duration::from_millis(self.held.deadline_ms)))
    }

    fn take_open(active: &mut Option<Self>) -> io::Result<Self> {
        let link = active.take().ok_or(ErrorKind::PermissionDenied)?;
        match link.io {
            PacketIo::Open => Ok(link),
            _ if link.quit_expired(link.held.clock.elapsed()) => Err(ErrorKind::TimedOut.into()),
            _ => Err(ErrorKind::PermissionDenied.into()),
        }
    }

    fn into_final_check(mut self) -> Option<Self> {
        // Framing rechecks authority before reporting either Io or Expired.
        // Keep only a closing link, without granting another packet operation.
        self.quit_deadline?;
        self.io = PacketIo::FinalCheck(3);
        Some(self)
    }

    fn checked<R>(
        active: &mut Option<Self>,
        cutoff: Duration,
        mut current: impl FnMut() -> io::Result<Sample>,
        operation: impl FnOnce(&mut Self) -> io::Result<R>,
    ) -> io::Result<R> {
        let mut link = Self::take_open(active)?;
        if let Err(error) = link.check(&mut current, Check::Live(cutoff)) {
            // A callback timeout or shorter operation cutoff alone cannot
            // establish expiry. Only the original clock and deadlines count.
            if error.kind() == ErrorKind::TimedOut && link.quit_expired(link.held.clock.elapsed()) {
                *active = link.into_final_check();
            }
            return Err(error);
        }
        let result = operation(&mut link);
        link.check(current, Check::Observe)?;
        if result.is_ok()
            || result
                .as_ref()
                .is_err_and(|e| matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted))
        {
            *active = Some(link);
        } else {
            *active = link.into_final_check();
        }
        result
    }

    fn check(
        &self,
        sample: impl FnOnce() -> io::Result<Sample>,
        check: Check,
    ) -> io::Result<Duration> {
        let before = self.held.clock.elapsed();
        self.validate(before, sample()?, check).map_err(|failure| {
            io::Error::from(match failure {
                Failure::Timeout => ErrorKind::TimedOut,
                _ => ErrorKind::PermissionDenied,
            })
        })
    }

    fn check_live(
        active: &mut Option<Self>,
        current: impl FnOnce() -> io::Result<Sample>,
    ) -> io::Result<()> {
        let link = Self::take_open(active)?;
        link.check(current, Check::Live(Duration::MAX))?;
        *active = Some(link);
        Ok(())
    }

    fn sample_quit(
        active: &mut Option<Self>,
        deadline: Duration,
        current: impl FnOnce() -> io::Result<Sample>,
    ) -> io::Result<Duration> {
        let mut link = active.take().ok_or(ErrorKind::PermissionDenied)?;
        if matches!(link.io, PacketIo::FinalCheck(_)) && link.quit_deadline != Some(deadline) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        link.quit_deadline = Some(link.quit_deadline.unwrap_or(deadline).min(deadline));
        let now = link.check(current, Check::Observe)?;
        if let PacketIo::FinalCheck(remaining) = &mut link.io {
            *remaining -= 1;
            if *remaining == 0 {
                return Ok(now);
            }
        } else if link.quit_expired(now) {
            link.io = PacketIo::ExpiryObserved;
        }
        *active = Some(link);
        Ok(now)
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match (bytes.get(12), bytes.len()) {
            (Some(0x22 | 0x32), 14..=500) | (Some(6), 15) => {}
            _ => return Err(ErrorKind::InvalidInput.into()),
        }
        let n = self.held.bound.socket.send(bytes)?;
        if n != bytes.len() {
            return Err(ErrorKind::WriteZero.into());
        }
        Ok(n)
    }

    fn receive(&mut self) -> io::Result<(usize, SocketAddr)> {
        let bound = &mut self.held.bound;
        let (n, source) = bound.socket.recv_from(&mut bound.buffer)?;
        if source != bound.endpoint {
            return Err(ErrorKind::InvalidData.into());
        }
        if !(11..=500).contains(&n) {
            return Err(ErrorKind::Interrupted.into());
        }
        let kind = bound.buffer[10];
        // Framing authenticates the Command flags and checks ACK length.
        if kind & 0x0f == 2 || kind == 6 {
            Ok((n, source))
        } else {
            Err(ErrorKind::Interrupted.into())
        }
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

    /// Enter or continue the terminal drain. Report the clock even at expiry
    /// so framing can retain a denial. This can only shorten the I/O deadline.
    /// After a hard I/O failure or expiry at the preflight check, only the
    /// final binding, route and binding checks on the original deadline remain.
    pub fn sample_quit(
        &mut self,
        deadline: Duration,
        current: impl FnOnce() -> io::Result<(LiveSetup, Duration)>,
    ) -> io::Result<Duration> {
        Link::sample_quit(&mut self.0, deadline, current)
    }

    /// Recheck the live authorized setup and time before and after the write.
    /// The owner must perform all applicable channel checks in the first call.
    pub fn send_frame(
        &mut self,
        bytes: &[u8],
        cutoff: Duration,
        current: impl FnMut() -> io::Result<(LiveSetup, Duration)>,
    ) -> io::Result<usize> {
        Link::checked(&mut self.0, cutoff, current, |link| link.send(bytes))
    }

    /// Return only a whole frame from the original peer after a second
    /// synchronous approval. The framing owner still authenticates the bytes.
    /// A datagram with an out-of-range length or unrelated type consumes one
    /// turn and returns `Interrupted` after the same checks.
    pub fn receive_frame(
        &mut self,
        cutoff: Duration,
        current: impl FnMut() -> io::Result<(LiveSetup, Duration)>,
    ) -> io::Result<(&[u8], SocketAddr)> {
        let (len, source) = Link::checked(&mut self.0, cutoff, current, Link::receive)?;
        let link = self.0.as_ref().ok_or(ErrorKind::PermissionDenied)?;
        Ok((&link.held.bound.buffer[..len], source))
    }
}
