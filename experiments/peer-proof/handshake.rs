//! Bind offline agreement to the original, issued Init1 response.

use crate::{derive_exchange, Error, ExchangeInputs, ServerReply, SessionMaterial};
use std::net::SocketAddr;
use ts6_session::ports::Clock;
use ts6_session::transport::{init1::Response, Attempt, Failure};

mod clientek;
pub use clientek::{DisposableClientEk, IdentityLevelWork, Ts6Self, UdpClientEk};

/// A fresh sample from the serialized setup owner. Unix seconds are for the
/// license window. The original Init1 clock supplies the monotonic deadline.
pub struct ActiveSetup {
    pub attempt: Attempt,
    pub endpoint: SocketAddr,
    pub unix_seconds: u64,
}

/// Unconfirmed material for one still-active setup. A replay can produce it.
/// Drop on cancellation. Neither this value nor its material is peer evidence.
pub struct CandidateSession<'a> {
    origin: ts6_session::transport::init1::ResponseOrigin,
    material: SessionMaterial,
    client_point: ([u8; 32], [u8; 32]),
    alpha: [u8; 10],
    beta: [u8; 54],
    check: Box<dyn FnMut(Attempt, SocketAddr) -> Result<u64, Error> + 'a>,
}

impl CandidateSession<'_> {
    /// Consume even on failure. Pass the attempt and endpoint receiving the
    /// material. Use a successful result immediately on that same setup.
    pub fn into_material(
        mut self,
        active: Attempt,
        endpoint: SocketAddr,
    ) -> Result<SessionMaterial, Error> {
        self.recheck(active, endpoint)?;
        Ok(self.material)
    }

    /// Inspect synchronously while the candidate owns the live setup sampler.
    /// A change during inspection invalidates the result. Keep the callback
    /// free of side effects since the final check cannot undo them.
    pub fn with_material(
        mut self,
        active: Attempt,
        endpoint: SocketAddr,
        inspect: impl FnOnce(&SessionMaterial),
    ) -> Result<(), Error> {
        self.recheck(active, endpoint)?;
        inspect(&self.material);
        self.recheck(active, endpoint)
    }

    /// Sample the original setup, deadline and license window again before
    /// proof I/O. Discard this candidate permanently on any failure.
    pub fn recheck(&mut self, active: Attempt, endpoint: SocketAddr) -> Result<(), Error> {
        let now = (self.check)(active, endpoint)?;
        self.material.check_window(now)
    }
}

/// Consume an issued response with its original callback attempt, actual
/// source address and port, and one complete deframed `initivexpand2` command.
/// Obtain the pin and authorized root independently of the command.
///
/// Supply a live setup read, including current Unix seconds, on every call to
/// `activation`. Return `None` for cancellation or uncertainty. Do not retag
/// callbacks or reuse attempts. Run derivation and handoff on the serialized
/// setup owner. The checks discard expired results from synchronous work.
pub fn derive_candidate<'a, C: Clock + 'a>(
    response: Response<C>,
    attempt: Attempt,
    source: SocketAddr,
    command: &[u8],
    pin: Option<&[u8]>,
    authorized_root: &[u8; 32],
    mut activation: impl FnMut() -> Option<ActiveSetup> + 'a,
) -> Result<CandidateSession<'a>, Error> {
    check_activation(&mut activation, attempt, source)?;
    let origin = response.origin();
    let expansion = response
        .into_expansion(attempt, source, command)
        .map_err(Error::Init1)?;
    let inputs = expansion.inputs(attempt, source).map_err(Error::Init1)?;
    let material = derive_exchange(
        ExchangeInputs {
            pin,
            authorized_root,
            reply: ServerReply::InitIvExpand2 {
                omega: &inputs.omega,
                license: &inputs.license,
                proof: &inputs.proof,
            },
            alpha: &inputs.alpha,
            beta: &inputs.beta,
        },
        || {
            let now = check_activation(&mut activation, attempt, source).ok()?;
            expansion.inputs(attempt, source).ok()?;
            Some(now)
        },
    )?;
    Ok(CandidateSession {
        origin,
        material,
        client_point: *expansion.client_point(),
        alpha: inputs.alpha,
        beta: inputs.beta,
        check: Box::new(move |active, endpoint| {
            check_scope(attempt, source, active, endpoint)?;
            let now = check_activation(&mut activation, active, endpoint)?;
            expansion.inputs(active, endpoint).map_err(Error::Init1)?;
            Ok(now)
        }),
    })
}

fn check_activation(
    activation: &mut impl FnMut() -> Option<ActiveSetup>,
    attempt: Attempt,
    endpoint: SocketAddr,
) -> Result<u64, Error> {
    let active = activation().ok_or(Error::SetupExpiredOrChanged)?;
    check_scope(attempt, endpoint, active.attempt, active.endpoint)?;
    Ok(active.unix_seconds)
}

fn check_scope(
    attempt: Attempt,
    endpoint: SocketAddr,
    active: Attempt,
    destination: SocketAddr,
) -> Result<(), Error> {
    if attempt != active {
        return Err(Error::Init1(Failure::Stale));
    }
    if endpoint != destination {
        return Err(Error::Init1(Failure::Endpoint));
    }
    Ok(())
}
