//! One numeric preview through the socket-free Init1 opening. No peer trust.

use std::{
    convert::Infallible,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZeroU16,
    task::Poll,
};
use ts6_peer_proof::ActiveSetup;
use ts6_session::{
    ports::Clock,
    transport::{
        init1::{ClientBuild, Opening},
        resolver::{Answer, DnsError, PlatformDns, Query, Resolver, MAX_ANSWERS},
        Attempt, Failure, SETUP_TIMEOUT_MS,
    },
};

/// Independently configured for this server. The owner supplies the canonical
/// TS3 public key and authorized root. This gate checks configuration only.
pub struct Trust<'a> {
    pub pin: &'a [u8],
    pub authorized_root: &'a [u8; 32],
}

/// Bounded synchronous callbacks on the serialized setup owner.
pub struct Config<'a> {
    pub build: Option<&'a ClientBuild<'a>>,
    pub trust: Option<Trust<'a>>,
    /// Sample current scope and Unix time. Return None on cancellation,
    /// withdrawal of consent or any change to the approved configuration.
    pub active: &'a dyn Fn() -> Option<ActiveSetup>,
    /// Independently verify authenticity and permission to use this exact build.
    pub authorize_build: &'a dyn Fn(&ClientBuild<'_>) -> bool,
    /// Require explicit consent for this attempt and exact numeric preview.
    pub approve: &'a dyn Fn(Attempt, SocketAddr) -> bool,
    /// Draw four fresh OS-random bytes for this opening or return None.
    pub entropy: &'a dyn Fn() -> Option<[u8; 4]>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Cancelled,
    MissingBuild,
    BuildDenied,
    TrustConfiguration,
    ApprovalDenied,
    EntropyUnavailable,
    InvalidTime,
    Transport(Failure),
}

struct NoDns;

impl PlatformDns for NoDns {
    type Handle = Infallible;

    fn start(&mut self, _: &Query) -> Result<Self::Handle, DnsError> {
        Err(DnsError)
    }

    fn poll(&mut self, handle: &mut Self::Handle) -> Poll<(Query, Answer)> {
        match *handle {}
    }

    fn draw(&mut self, _: u32) -> u32 {
        0
    }
}

/// Direct answers carry no IPv6 interface scope. Check every record before
/// selecting any of them, including records after the preferred address.
pub fn valid_answer(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    !ip.is_unspecified()
        && !ip.is_multicast()
        && ip != Ipv4Addr::BROADCAST
        && !matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local())
}

// One port line, at most 16 typed IP lines and a final dot line. Never
// preview a valid prefix if a later record is unsafe or the pipe was cut.
pub const MAX_REPLY: usize = 6 + MAX_ANSWERS * (3 + 45 + 1) + 2;

pub fn parse_port(port: &str) -> Option<NonZeroU16> {
    if port.len() > 5 || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    port.parse().ok()
}

pub fn select_answer(bytes: &[u8]) -> Option<SocketAddr> {
    if bytes.len() > MAX_REPLY {
        return None;
    }
    let reply = std::str::from_utf8(bytes).ok()?;
    let (port, records) = reply.strip_suffix("\n.\n")?.split_once('\n')?;
    let port = parse_port(port)?.get();
    let mut first = None;
    for (index, line) in records.split('\n').enumerate() {
        if index >= MAX_ANSWERS {
            return None;
        }
        let ip = match line.split_once(' ')? {
            ("1", ip) => IpAddr::V4(ip.parse().ok()?),
            ("28", ip) => IpAddr::V6(ip.parse().ok()?),
            _ => return None,
        };
        if !valid_answer(ip) {
            return None;
        }
        first.get_or_insert(ip);
    }
    Some(SocketAddr::new(first?, port))
}

/// Drop to cancel. Never reuse an attempt, including after a failed opening.
pub struct Direct<C> {
    resolver: Resolver<NoDns, C>,
    attempt: Attempt,
    endpoint: SocketAddr,
    clock: C,
    deadline_ms: u64,
}

impl<C: Clock + Clone> Direct<C> {
    /// Supply a literal or the host's selection after checking the complete
    /// direct answer set. All clock clones must share one monotonic source.
    pub fn preview(
        attempt: Attempt,
        endpoint: SocketAddr,
        clock: C,
        timeout_ms: u64,
    ) -> Result<Self, Failure> {
        let deadline_ms = clock
            .now_ms()
            .saturating_add(timeout_ms.min(SETUP_TIMEOUT_MS));
        Self::preview_until(attempt, endpoint, clock, deadline_ms)
    }

    /// Use the caller's original absolute cutoff, including time already
    /// spent on resolution and approval. Never extend the setup window.
    pub fn preview_until(
        attempt: Attempt,
        endpoint: SocketAddr,
        clock: C,
        deadline_ms: u64,
    ) -> Result<Self, Failure> {
        let deadline_ms = deadline_ms.min(clock.now_ms().saturating_add(SETUP_TIMEOUT_MS));
        if endpoint.port() == 0
            || !valid_answer(endpoint.ip())
            || matches!(endpoint, SocketAddr::V6(v6)
                if v6.scope_id() != 0 || v6.flowinfo() != 0)
        {
            return Err(Failure::Endpoint);
        }
        let endpoint = SocketAddr::new(endpoint.ip().to_canonical(), endpoint.port());
        let mut resolver = Resolver::new(
            attempt.server,
            &endpoint.to_string(),
            NoDns,
            clock.clone(),
            SETUP_TIMEOUT_MS,
        )?;
        let mut lookup = resolver.resolve(attempt, deadline_ms)?;
        let Poll::Ready(preview) = resolver.poll_resolution(&mut lookup) else {
            return Err(Failure::Resolution);
        };
        if preview? != (attempt, endpoint) {
            return Err(Failure::Endpoint);
        }
        Ok(Self {
            resolver,
            attempt,
            endpoint,
            clock,
            deadline_ms,
        })
    }

    pub fn endpoint(&self) -> SocketAddr {
        self.endpoint
    }

    /// Consume only the approved numeric preview. No authority to
    /// use a saved identity, issue a proof or submit a login.
    pub fn local_opening(
        mut self,
        revision: std::num::NonZeroU32,
        unix_seconds: u32,
        nonce: [u8; 4],
    ) -> Result<ts6_session::transport::init1::LocalOpening<C>, Failure> {
        let peer = self
            .resolver
            .take_preview(self.attempt.epoch, self.endpoint)?;
        Ok(ts6_session::transport::init1::LocalOpening::new(
            self.clock,
            self.attempt,
            peer,
            self.deadline_ms,
            revision,
            unix_seconds,
            nonce,
        ))
    }

    fn live(&self, config: &Config<'_>) -> Result<u32, Error> {
        check_live(
            config.active,
            self.attempt,
            self.endpoint,
            &self.clock,
            self.deadline_ms,
        )
    }

    /// Consume this preview even on denial. The caller must discard the
    /// returned codec immediately on withdrawal. No socket or send authority.
    pub fn begin(self, config: Config<'_>) -> Result<Opening<C>, Error> {
        self.begin_with(config, None)
    }

    pub(crate) fn begin_with(
        mut self,
        config: Config<'_>,
        clientek_revision: Option<std::num::NonZeroU32>,
    ) -> Result<Opening<C>, Error> {
        self.live(&config)?;
        if let Some(build) = config.build {
            let authorized = (config.authorize_build)(build);
            self.live(&config)?;
            if !authorized || clientek_revision.is_some() {
                return Err(Error::BuildDenied);
            }
        } else if clientek_revision.is_none() {
            return Err(Error::MissingBuild);
        }
        let trust = config.trust.as_ref().ok_or(Error::TrustConfiguration)?;
        let validation = ts6_peer_proof::validate_trust_inputs(trust.pin, trust.authorized_root);
        self.live(&config)?;
        validation.map_err(|_| Error::TrustConfiguration)?;
        let approved = (config.approve)(self.attempt, self.endpoint);
        self.live(&config)?;
        if !approved {
            return Err(Error::ApprovalDenied);
        }
        let nonce = (config.entropy)();
        let now = self.live(&config)?;
        // The codec enforces the executable platform and confines fixtures
        // to loopback while consuming this resolver's original deadline.
        let nonce = nonce.ok_or(Error::EntropyUnavailable)?;
        let epoch = self.attempt.epoch;
        let opening = match config.build {
            Some(build) => self
                .resolver
                .begin_init1(epoch, self.endpoint, build, now, nonce),
            None => self.resolver.begin_clientek(
                epoch,
                self.endpoint,
                clientek_revision.ok_or(Error::MissingBuild)?,
                now,
                nonce,
            ),
        };
        self.live(&config)?;
        opening.map_err(|failure| match failure {
            Failure::InvalidState => Error::BuildDenied,
            other => Error::Transport(other),
        })
    }
}

pub(crate) fn check_live(
    active: &dyn Fn() -> Option<ActiveSetup>,
    attempt: Attempt,
    endpoint: SocketAddr,
    clock: &impl Clock,
    deadline_ms: u64,
) -> Result<u32, Error> {
    let current = active().ok_or(Error::Cancelled)?;
    if current.attempt != attempt {
        return Err(Error::Transport(Failure::Stale));
    }
    if current.endpoint != endpoint {
        return Err(Error::Transport(Failure::Endpoint));
    }
    if clock.now_ms() >= deadline_ms {
        return Err(Error::Transport(Failure::Timeout));
    }
    u32::try_from(current.unix_seconds).map_err(|_| Error::InvalidTime)
}

#[cfg(test)]
mod tests;
