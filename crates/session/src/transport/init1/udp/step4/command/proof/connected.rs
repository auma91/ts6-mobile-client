//! Opt-in only for a backend that independently authenticated its own
//! connection. A proof receipt cannot issue or select a driver token.
use super::{
    check_scope, check_time, Clock, CommandSocket, Datagram, Failure, Mode, SocketAddr,
    UdpProofHandoff,
};
use crate::control::Context;
use crate::transport::{Backend, Driver, State, VerifiedPeer};
use std::{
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
