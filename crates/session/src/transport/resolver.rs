//! One configured server, one owned lookup at a time. Only the session driver
//! may approve a preview. Resolution never acquires a connection.
//!
//! Delegate Backend::resolve and Backend::poll_resolution to [Resolver] using
//! the driver's clock and unchanged absolute setup deadline. Give
//! Driver::start the configured [Resolver::explicit_port]. In Backend::acquire,
//! check [Resolver::take_preview] before using that exact numeric destination.
//! Keep any additional destination policy and peer verification independent.

use super::{Attempt, Failure, SETUP_TIMEOUT_MS};
use crate::ports::Clock;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::num::{NonZeroU16, NonZeroU64};
use std::sync::{Arc, Weak};
use std::task::Poll;

const DEFAULT_PORT: u16 = 9987;
const SERVICE: &str = "_ts3._udp.";
pub const MAX_ANSWERS: usize = 16;

/// Exact names, without a trailing root dot. Never apply a search suffix.
#[derive(Clone, PartialEq, Eq)]
pub enum Lookup {
    Ts3UdpSrv(String),
    Host(String),
}

/// Tag every completion, including errors, at submission time.
#[derive(Clone, PartialEq, Eq)]
pub struct Query {
    pub attempt: Attempt,
    pub lookup: Lookup,
}

pub struct Srv {
    pub priority: u16,
    pub weight: u16,
    pub port: u16,
    pub target: String,
}

pub enum Answer {
    Srv(Vec<Srv>),
    Addresses(Vec<IpAddr>),
    /// Definitive NXDOMAIN or NODATA only. A dot SRV target denies service.
    Absent,
    Failed,
}

pub struct DnsError;

/// Nonblocking platform DNS only. No alternate providers or implicit lookups.
/// Bound responses to MAX_ANSWERS and DNS name limits during decoding. Report
/// truncation, refusal, malformed data and transient errors as failures.
/// The handle exclusively owns the operation. Drop must synchronously cancel
/// and release all work. A failed start must leave nothing running.
pub trait PlatformDns {
    type Handle;
    fn start(&mut self, query: &Query) -> Result<Self::Handle, DnsError>;
    /// Deliver at most one tagged result. A stale completion does not consume
    /// the outstanding query for this handle.
    fn poll(&mut self, handle: &mut Self::Handle) -> Poll<(Query, Answer)>;
    /// Local uniform draw in 0..upper_exclusive for SRV selection.
    fn draw(&mut self, upper_exclusive: u32) -> u32;
}

enum Destination {
    Literal(IpAddr),
    Name(String),
}

/// A direct server address checked without DNS, connection or key access.
/// Keep endpoint text out of diagnostics. Approval still requires the numeric
/// preview from the resolver for the current connection attempt.
pub struct ServerAddress {
    destination: Destination,
    explicit: Option<NonZeroU16>,
}

impl std::str::FromStr for ServerAddress {
    type Err = Failure;

    fn from_str(input: &str) -> Result<Self, Failure> {
        let (destination, explicit) = parse(input)?;
        Ok(Self {
            destination,
            explicit,
        })
    }
}

impl ServerAddress {
    pub fn explicit_port(&self) -> Option<NonZeroU16> {
        self.explicit
    }

    /// Start a direct lookup using the selected profile, with no duplicate
    /// port override. The backend factory receives the resolver, never the
    /// identity. Its clock clone must share the driver's monotonic clock.
    /// The caller must still approve the numeric preview and verify the peer.
    pub fn start_driver<D, C, B>(
        self,
        candidate: crate::control::Context,
        dns: D,
        clock: C,
        timeout_ms: u64,
        backend: impl FnOnce(Resolver<D, C>) -> B,
    ) -> Result<super::Driver<B, C>, Failure>
    where
        D: PlatformDns,
        C: Clock + Clone,
        B: super::Backend<Resolution = Resolution<D::Handle>>,
    {
        if candidate
            != crate::control::Context::new(candidate.server, candidate.identity, candidate.epoch)
        {
            return Err(Failure::Stale);
        }
        let port = self.explicit_port();
        let resolver =
            Resolver::from_address(candidate.server, self, dns, clock.clone(), timeout_ms);
        let mut driver = super::Driver::new(backend(resolver), clock);
        driver.start(candidate, port)?;
        Ok(driver)
    }
}

pub struct Resolver<D, C> {
    server: NonZeroU64,
    destination: Destination,
    explicit: Option<NonZeroU16>,
    dns: D,
    clock: C,
    timeout_ms: u64,
    last: Option<NonZeroU64>,
    // Identify this resolver's operation without keeping the handle alive.
    active: Weak<()>,
    preview: Option<(SocketAddr, u64)>,
}

enum State<H> {
    Literal(IpAddr),
    Pending(Query, H),
}

/// Drop is cancellation, including during a follow-up lookup.
pub struct Resolution<H> {
    owner: Arc<()>,
    attempt: Attempt,
    setup_deadline_ms: u64,
    deadline: u64,
    state: Option<State<H>>,
    port: u16,
    remaining: Vec<Srv>,
}

impl<D: PlatformDns, C: Clock> Resolver<D, C> {
    pub fn new(
        server: NonZeroU64,
        input: &str,
        dns: D,
        clock: C,
        timeout_ms: u64,
    ) -> Result<Self, Failure> {
        Ok(Self::from_address(
            server,
            input.parse()?,
            dns,
            clock,
            timeout_ms,
        ))
    }

    /// Use the exact address checked by the entry form or bookmark store.
    pub fn from_address(
        server: NonZeroU64,
        address: ServerAddress,
        dns: D,
        clock: C,
        timeout_ms: u64,
    ) -> Self {
        Self {
            server,
            destination: address.destination,
            explicit: address.explicit,
            dns,
            clock,
            timeout_ms: timeout_ms.min(SETUP_TIMEOUT_MS),
            last: None,
            active: Weak::new(),
            preview: None,
        }
    }

    pub fn explicit_port(&self) -> Option<NonZeroU16> {
        self.explicit
    }

    pub(super) fn matches_server(&self, server: NonZeroU64) -> bool {
        self.server == server
    }

    /// The local DNS timeout may shorten the driver's budget, never extend it.
    pub fn resolve(
        &mut self,
        attempt: Attempt,
        setup_deadline_ms: u64,
    ) -> Result<Resolution<D::Handle>, Failure> {
        if attempt.server != self.server || self.last.is_some_and(|epoch| epoch >= attempt.epoch) {
            return Err(Failure::Stale);
        }
        if self.active.upgrade().is_some() {
            return Err(Failure::InvalidState);
        }
        self.last = Some(attempt.epoch);
        self.preview = None;
        let deadline = setup_deadline_ms.min(self.clock.now_ms().saturating_add(self.timeout_ms));
        self.check_time(deadline)?;
        let state = match &self.destination {
            Destination::Literal(ip) => State::Literal(*ip),
            Destination::Name(name) => {
                let lookup = Lookup::Ts3UdpSrv(format!("{SERVICE}{name}"));
                self.start(Query { attempt, lookup }, deadline)?
            }
        };
        let owner = Arc::new(());
        self.active = Arc::downgrade(&owner);
        Ok(Resolution {
            owner,
            attempt,
            setup_deadline_ms,
            deadline,
            state: Some(state),
            port: self.explicit.map_or(DEFAULT_PORT, NonZeroU16::get),
            remaining: Vec::new(),
        })
    }

    fn check_time(&self, deadline: u64) -> Result<(), Failure> {
        if self.clock.now_ms() >= deadline {
            return Err(Failure::Timeout);
        }
        Ok(())
    }

    fn start(&mut self, query: Query, deadline: u64) -> Result<State<D::Handle>, Failure> {
        self.check_time(deadline)?;
        let handle = self.dns.start(&query);
        self.check_time(deadline)?;
        Ok(State::Pending(
            query,
            handle.map_err(|_| Failure::Resolution)?,
        ))
    }

    pub fn poll_resolution(
        &mut self,
        op: &mut Resolution<D::Handle>,
    ) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
        if self.active.as_ptr() != Arc::as_ptr(&op.owner) {
            return Poll::Ready(Err(Failure::Stale));
        }
        let outcome = match self.advance(op) {
            Poll::Pending if self.clock.now_ms() < op.deadline => return Poll::Pending,
            Poll::Pending => Err(Failure::Timeout),
            Poll::Ready(outcome) => outcome,
        };
        op.state = None;
        op.remaining.clear();
        self.active = Weak::new();
        // Releasing the handle and validating the answer also cost time.
        self.check_time(op.deadline)?;
        let (attempt, endpoint) = outcome?;
        self.preview = Some((endpoint, op.setup_deadline_ms));
        Poll::Ready(Ok((attempt, endpoint)))
    }

    fn advance(
        &mut self,
        op: &mut Resolution<D::Handle>,
    ) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
        self.check_time(op.deadline)?;
        let (query, handle) = match op.state.as_mut() {
            None => return Poll::Ready(Err(Failure::InvalidState)),
            Some(State::Literal(ip)) => {
                return Poll::Ready(Ok((op.attempt, SocketAddr::new(*ip, op.port))))
            }
            Some(State::Pending(query, handle)) => (query, handle),
        };
        let reply = self.dns.poll(handle);
        self.check_time(op.deadline)?;
        let Poll::Ready((tag, answer)) = reply else {
            return Poll::Pending;
        };
        if tag.attempt != op.attempt {
            return Poll::Pending;
        }
        if tag != *query {
            return Poll::Ready(Err(Failure::Resolution));
        }
        // Release before opening the next query, including on errors.
        op.state = None;
        match (tag.lookup, answer) {
            (Lookup::Ts3UdpSrv(_), Answer::Absent) => {
                let Destination::Name(host) = &self.destination else {
                    return Poll::Ready(Err(Failure::InvalidState));
                };
                self.host(op, host.clone())?;
            }
            (Lookup::Ts3UdpSrv(_), Answer::Srv(mut records)) => {
                // A dot target explicitly denies service. Validate the
                // entire set, including backups, before any host query.
                if records.len() > MAX_ANSWERS {
                    return Poll::Ready(Err(Failure::Resolution));
                }
                for srv in &mut records {
                    if srv.port == 0 {
                        return Poll::Ready(Err(Failure::Resolution));
                    }
                    let name = hostname(&srv.target).ok_or(Failure::Resolution)?;
                    srv.target.truncate(name.len());
                }
                // RFC 2782 puts zeros first within each priority group.
                records.sort_by_key(|srv| (srv.priority, srv.weight != 0));
                op.remaining = records;
                self.next_target(op)?;
            }
            (Lookup::Host(name), Answer::Absent) => {
                // Address absence applies to every port on this name.
                op.remaining
                    .retain(|srv| !srv.target.eq_ignore_ascii_case(&name));
                self.next_target(op)?;
            }
            (Lookup::Host(_), Answer::Addresses(addresses)) => {
                // Preserve platform address preference. Never dial
                // another candidate behind the approved preview.
                if addresses.len() > MAX_ANSWERS || !addresses.iter().copied().all(valid_ip) {
                    return Poll::Ready(Err(Failure::Resolution));
                }
                let ip = addresses.first().copied().ok_or(Failure::Resolution)?;
                return Poll::Ready(Ok((op.attempt, SocketAddr::new(ip, op.port))));
            }
            _ => return Poll::Ready(Err(Failure::Resolution)),
        }
        Poll::Pending
    }

    fn host(&mut self, op: &mut Resolution<D::Handle>, name: String) -> Result<(), Failure> {
        let query = Query {
            attempt: op.attempt,
            lookup: Lookup::Host(name),
        };
        op.state = Some(self.start(query, op.deadline)?);
        Ok(())
    }

    fn next_target(&mut self, op: &mut Resolution<D::Handle>) -> Result<(), Failure> {
        let records = &mut op.remaining;
        let first = records.first().ok_or(Failure::Resolution)?;
        let count = records.partition_point(|srv| srv.priority == first.priority);
        let group = &records[..count];
        // At most MAX_ANSWERS u16 weights. For an all-zero group choose
        // a uniform first record. Otherwise RFC 2782 draws from 0..=total.
        let total: u32 = group.iter().map(|srv| u32::from(srv.weight)).sum();
        let bound = if total == 0 { count as u32 } else { total + 1 };
        self.check_time(op.deadline)?;
        let draw = self.dns.draw(bound);
        self.check_time(op.deadline)?;
        if draw >= bound {
            return Err(Failure::Resolution);
        }
        let index = if total == 0 {
            draw as usize
        } else {
            let mut cumulative = 0;
            group
                .iter()
                .position(|srv| {
                    cumulative += u32::from(srv.weight);
                    cumulative >= draw
                })
                .ok_or(Failure::Resolution)?
        };
        let srv = records.remove(index);
        op.port = self.explicit.map_or(srv.port, NonZeroU16::get);
        self.host(op, srv.target)
    }

    /// Consume the exact preview once, after independent driver approval.
    /// A second port override at the driver boundary must not retarget it.
    pub fn take_preview(
        &mut self,
        epoch: NonZeroU64,
        endpoint: SocketAddr,
    ) -> Result<SocketAddr, Failure> {
        self.take_route(epoch, endpoint).map(|(addr, _)| addr)
    }

    fn take_route(
        &mut self,
        epoch: NonZeroU64,
        endpoint: SocketAddr,
    ) -> Result<(SocketAddr, u64), Failure> {
        if self.last != Some(epoch) {
            return Err(Failure::Stale);
        }
        let (preview, setup_deadline_ms) = self.preview.ok_or(Failure::Endpoint)?;
        if preview != endpoint {
            return Err(Failure::Endpoint);
        }
        self.preview = None;
        self.check_time(setup_deadline_ms)?;
        Ok((preview, setup_deadline_ms))
    }

    /// Windows disposable clientek only. The foreground application supplies
    /// its own compiled revision after approving the exact numeric preview.
    /// UDP adoption requires `UdpOpening::adopt_clientek_connected` and its
    /// proof closes the socket on completion.
    pub fn begin_clientek(
        &mut self,
        epoch: NonZeroU64,
        endpoint: SocketAddr,
        revision: std::num::NonZeroU32,
        unix_seconds: u32,
        nonce: [u8; 4],
    ) -> Result<super::init1::Opening<C>, Failure>
    where
        C: Clone,
    {
        let (approved, deadline) = self.take_route(epoch, endpoint)?;
        if !cfg!(windows) {
            return Err(Failure::InvalidState);
        }
        Ok(super::init1::Opening::from_revision(
            self.clock.clone(),
            Attempt {
                server: self.server,
                epoch,
            },
            approved,
            deadline,
            revision,
            unix_seconds,
            nonce,
        ))
    }

    /// Begin an Init1 exchange inside Backend::acquire after driver approval.
    /// Consumes the same one-use preview as take_preview. The clock clone must
    /// share the monotonic time source used by the resolver and driver.
    pub fn begin_init1(
        &mut self,
        epoch: NonZeroU64,
        endpoint: SocketAddr,
        build: &super::init1::ClientBuild<'_>,
        unix_seconds: u32,
        nonce: [u8; 4],
    ) -> Result<super::init1::Opening<C>, Failure>
    where
        C: Clone,
    {
        let (approved, deadline) = self.take_route(epoch, endpoint)?;
        super::init1::Opening::new(
            self.clock.clone(),
            Attempt {
                server: self.server,
                epoch,
            },
            approved,
            deadline,
            build,
            unix_seconds,
            nonce,
        )
    }
}

fn valid_ip(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    !ip.is_unspecified() && !ip.is_multicast() && ip != Ipv4Addr::BROADCAST
}

// Only ordinary ASCII host labels. Exclude legacy numeric IPv4 spellings
// (including hex and abbreviated forms) even if a platform accepts them.
fn hostname(name: &str) -> Option<&str> {
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.len() > 253 {
        return None;
    }
    let mut numeric = true;
    for label in name.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return None;
        }
        numeric &= label.bytes().all(|b| b.is_ascii_digit())
            || label
                .strip_prefix("0x")
                .or_else(|| label.strip_prefix("0X"))
                .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    (!numeric).then_some(name)
}

fn parse(input: &str) -> Result<(Destination, Option<NonZeroU16>), Failure> {
    if input.len() > 254 + 6 {
        return Err(Failure::Endpoint);
    }
    let (host, port) = if let Some(rest) = input.strip_prefix('[') {
        let (ip, suffix) = rest.split_once(']').ok_or(Failure::Endpoint)?;
        let port = if suffix.is_empty() {
            None
        } else {
            Some(suffix.strip_prefix(':').ok_or(Failure::Endpoint)?)
        };
        (
            Destination::Literal(IpAddr::V6(
                ip.parse::<Ipv6Addr>().map_err(|_| Failure::Endpoint)?,
            )),
            port,
        )
    } else {
        let (host, port) = input
            .split_once(':')
            .map_or((input, None), |(h, p)| (h, Some(p)));
        let host = match host.parse::<Ipv4Addr>() {
            Ok(ip) => Destination::Literal(ip.into()),
            Err(_) => {
                let name = hostname(host).ok_or(Failure::Endpoint)?;
                if SERVICE.len() + name.len() > 253 {
                    return Err(Failure::Endpoint);
                }
                Destination::Name(name.to_owned())
            }
        };
        (host, port)
    };
    if matches!(host, Destination::Literal(ip) if !valid_ip(ip)) {
        return Err(Failure::Endpoint);
    }
    let port = port
        .map(|text| {
            if text.len() > 5 || !text.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Failure::Endpoint);
            }
            text.parse().map_err(|_| Failure::Endpoint)
        })
        .transpose()?;
    Ok((host, port))
}

#[cfg(test)]
mod tests;
