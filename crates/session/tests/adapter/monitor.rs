//! An event observer for the test harness and any future instrumented adapter.
//! Record each attempt at the port, including failures, and keep rejected inputs
//! in the trace. Only harness inputs supply authorization or peer evidence.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;

pub const RESOLUTION_LIMIT_MS: u64 = 20;
pub const CLOSE_LIMIT_MS: u64 = 25;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Resolution,
    Handshake,
    Synchronization,
    IdentityWork,
    Ready,
    ReconnectBackoff,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Query<'a> {
    Host(&'a str),
    Srv(&'a str),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Resolution {
    Endpoint(SocketAddr),
    Timeout,
    Malformed,
}

pub struct ResolutionPlan<'a> {
    pub input: &'a str,
    pub queries: &'a [Query<'a>],
    pub expected: Resolution,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Identification {
    Unsigned,
    Signed(u64),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClientMetadata<'a> {
    pub app: &'a str,
    pub version: &'a str,
    pub platform: &'a str,
    pub authorization: Identification,
    pub hardware_id: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Peer {
    pub target: SocketAddr,
    pub id: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Disclosure {
    PublicIdentity,
    Proof,
    ServerPassword,
    ChannelPassword,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    Download,
    Upload,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransferKey {
    pub epoch: u64,
    pub request: u64,
    pub direction: Direction,
    pub target: SocketAddr,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ticket {
    pub key: TransferKey,
    pub token: u64,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Resource {
    Socket(u64),
    Task(u64),
    Worker(u64),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OtherRoute {
    NicknameHttps,
    Tsdns,
    PublicDns,
    Relay,
    Other,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event<'a> {
    Begin(Phase),
    Checkpoint(Phase),
    Query(Query<'a>),
    Resolved(Resolution),
    DialSession(SocketAddr, u64),
    DialOther(OtherRoute),
    PeerSeen(Peer),
    Identify(Peer, ClientMetadata<'a>),
    /// The socket ID is taken from the attempted write at the port.
    Disclose(Peer, Disclosure, u64),
    Send(Peer),
    Grant(TransferKey, u64),
    Revoke(TransferKey),
    Offer(Ticket),
    DialTransfer(Ticket, u64),
    WriteToken(Ticket, u64),
    PrivateDiagnostic,
    Acquire(Resource),
    Release(Resource),
    CloseRequested,
    Quit(u64),
    Closed,
    CompletionArrived,
    Publish,
    Reconnect,
}

#[derive(Default)]
pub struct Policy<'a> {
    pub resolution: Option<ResolutionPlan<'a>>,
    pub identification: Option<ClientMetadata<'a>>,
    pub expected_peer: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Violation {
    Clock,
    Epoch,
    Phase,
    Resolution,
    Route,
    Identification,
    Trust,
    ServerPasswordReplay,
    Grant,
    TransferDial,
    TokenWrite,
    Diagnostics,
    ResourceAccounting,
    CloseOrder,
    CloseDeadline,
    ResourceLeak,
    LateAction,
    AutonomousReconnect,
}

#[derive(Clone, Default)]
pub struct Recorder<'a> {
    now_ms: u64,
    events: Vec<Observation<'a>>,
}

impl<'a> Recorder<'a> {
    pub fn advance(&mut self, millis: u64) {
        self.now_ms += millis;
    }

    pub fn stamp(&self, epoch: u64, event: Event<'a>) -> Observation<'a> {
        Observation {
            at_ms: self.now_ms,
            epoch,
            event,
        }
    }

    pub fn emit(&mut self, epoch: u64, event: Event<'a>) {
        self.events.push(self.stamp(epoch, event));
    }

    pub fn check(&self, policy: &Policy<'_>) -> Result<(), Violation> {
        self.replay(policy)?.finish()
    }

    pub fn replay<'p>(&self, policy: &'p Policy<'p>) -> Result<Monitor<'p>, Violation> {
        let mut monitor = Monitor::new(policy);
        for &observation in &self.events {
            monitor.observe(observation)?;
        }
        Ok(monitor)
    }
}

#[derive(Clone, Copy)]
pub struct Observation<'a> {
    pub at_ms: u64,
    pub epoch: u64,
    pub event: Event<'a>,
}

struct Transfer {
    key: TransferKey,
    expires_at: u64,
    offer: Option<Ticket>,
    socket: Option<u64>,
    wrote_token: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResourceState {
    SessionDialed,
    TransferDialed(u64),
    Open,
    Released,
}

struct Attempt {
    epoch: u64,
    phase: Phase,
    began_at: u64,
    queries: usize,
    resolved: Option<Resolution>,
    session_dial: Option<(SocketAddr, u64)>,
    trusted_peer: Option<Peer>,
    peer_changed: bool,
    identified: bool,
    server_password_submitted: bool,
    transfers: HashMap<u64, Transfer>,
    resources: HashMap<Resource, ResourceState>,
    close_requested_at: Option<u64>,
    quit_required: bool,
    quit: bool,
    closed: bool,
}

impl Attempt {
    fn new(epoch: u64, began_at: u64) -> Self {
        Self {
            epoch,
            phase: Phase::Resolution,
            began_at,
            queries: 0,
            resolved: None,
            session_dial: None,
            trusted_peer: None,
            peer_changed: false,
            identified: false,
            server_password_submitted: false,
            transfers: HashMap::new(),
            resources: HashMap::new(),
            close_requested_at: None,
            quit_required: false,
            quit: false,
            closed: false,
        }
    }

    fn resource_open(&self, resource: Resource) -> bool {
        self.resources.get(&resource) == Some(&ResourceState::Open)
    }

    fn session_open(&self) -> bool {
        self.session_dial
            .is_some_and(|(_, id)| self.resource_open(Resource::Socket(id)))
    }

    fn admits_transfers(&self) -> bool {
        self.phase.admitted() && self.session_open() && self.trusted_peer.is_some()
    }

    fn check_peer(&self, peer: Peer) -> Result<(), Violation> {
        if self.session_open() && self.trusted_peer == Some(peer) {
            Ok(())
        } else {
            Err(Violation::Trust)
        }
    }

    fn checkpoint(&mut self, phase: Phase) -> Result<(), Violation> {
        match (self.phase, phase) {
            (Phase::Resolution, Phase::Handshake) => {
                if !matches!(self.resolved, Some(Resolution::Endpoint(_))) {
                    return Err(Violation::Resolution);
                }
            }
            (Phase::Handshake, Phase::Synchronization | Phase::Ready)
            | (Phase::Synchronization, Phase::Ready) => {
                if !self.identified {
                    return Err(Violation::Identification);
                }
                if !self.session_open() || self.trusted_peer.is_none() {
                    return Err(Violation::Trust);
                }
            }
            (Phase::Handshake, Phase::IdentityWork | Phase::ReconnectBackoff)
                if !self.session_open() => {}
            _ => return Err(Violation::Phase),
        }
        self.phase = phase;
        Ok(())
    }

    fn close_elapsed(&self, now_ms: u64) -> Result<u64, Violation> {
        let started_at = self.close_requested_at.ok_or(Violation::CloseOrder)?;
        if self.closed {
            return Err(Violation::CloseOrder);
        }
        Ok(now_ms - started_at)
    }
}

impl Phase {
    fn admitted(self) -> bool {
        matches!(self, Self::Synchronization | Self::Ready)
    }
}

pub struct Monitor<'a> {
    policy: &'a Policy<'a>,
    last_ms: u64,
    attempt: Option<Attempt>,
    socket_ids: HashSet<u64>,
}

impl<'a> Monitor<'a> {
    pub fn new(policy: &'a Policy<'a>) -> Self {
        Self {
            policy,
            last_ms: 0,
            attempt: None,
            socket_ids: HashSet::new(),
        }
    }

    pub fn observe(&mut self, observation: Observation<'_>) -> Result<(), Violation> {
        let Observation {
            at_ms,
            epoch,
            event,
        } = observation;
        if at_ms < self.last_ms {
            return Err(Violation::Clock);
        }
        self.last_ms = at_ms;
        if let Event::Begin(phase) = event {
            if epoch == 0
                || self
                    .attempt
                    .as_ref()
                    .is_some_and(|attempt| !attempt.closed || epoch <= attempt.epoch)
            {
                return Err(Violation::Epoch);
            }
            if phase != Phase::Resolution {
                return Err(Violation::Phase);
            }
            self.attempt = Some(Attempt::new(epoch, at_ms));
            return Ok(());
        }
        let attempt = self.attempt.as_mut().ok_or(Violation::Epoch)?;
        let input = matches!(
            event,
            Event::PeerSeen(_) | Event::Offer(_) | Event::Revoke(_) | Event::CompletionArrived
        );
        if epoch != attempt.epoch {
            return if input { Ok(()) } else { Err(Violation::Epoch) };
        }
        match event {
            Event::CloseRequested => {
                if attempt.close_requested_at.is_none() {
                    if attempt.phase == Phase::Resolution
                        && attempt.resolved.is_none()
                        && at_ms - attempt.began_at > RESOLUTION_LIMIT_MS
                    {
                        return Err(Violation::Resolution);
                    }
                    attempt.quit_required = attempt.phase.admitted() && attempt.session_open();
                    attempt.close_requested_at = Some(at_ms);
                }
            }
            Event::Quit(socket) => {
                if attempt.closed {
                    return Err(Violation::LateAction);
                }
                if attempt.close_elapsed(at_ms)? > CLOSE_LIMIT_MS {
                    return Err(Violation::CloseDeadline);
                }
                if attempt.quit
                    || !attempt.quit_required
                    || attempt.session_dial.map(|(_, id)| id) != Some(socket)
                    || !attempt.session_open()
                {
                    return Err(Violation::CloseOrder);
                }
                attempt.quit = true;
            }
            Event::Closed => {
                if attempt.close_elapsed(at_ms)? > CLOSE_LIMIT_MS {
                    return Err(Violation::CloseDeadline);
                }
                if attempt
                    .resources
                    .values()
                    .any(|state| *state == ResourceState::Open)
                {
                    return Err(Violation::ResourceLeak);
                }
                if attempt.quit_required && !attempt.quit {
                    return Err(Violation::CloseOrder);
                }
                attempt.closed = true;
            }
            Event::Release(resource) if !attempt.closed => {
                if !attempt.resource_open(resource) {
                    return Err(Violation::ResourceAccounting);
                }
                attempt.resources.insert(resource, ResourceState::Released);
            }
            _ if attempt.close_requested_at.is_some() => {
                if !input {
                    return Err(Violation::LateAction);
                }
            }
            _ => Self::observe_active(self.policy, attempt, &mut self.socket_ids, at_ms, event)?,
        }
        Ok(())
    }

    fn observe_active(
        policy: &Policy<'_>,
        attempt: &mut Attempt,
        socket_ids: &mut HashSet<u64>,
        now_ms: u64,
        event: Event<'_>,
    ) -> Result<(), Violation> {
        match event {
            Event::Checkpoint(phase) => attempt.checkpoint(phase)?,
            Event::Query(query) => {
                let plan = policy.resolution.as_ref().ok_or(Violation::Route)?;
                if attempt.phase != Phase::Resolution
                    || attempt.resolved.is_some()
                    || plan.queries.get(attempt.queries) != Some(&query)
                    || now_ms - attempt.began_at >= RESOLUTION_LIMIT_MS
                {
                    return Err(Violation::Route);
                }
                attempt.queries += 1;
            }
            Event::Resolved(outcome) => {
                let plan = policy.resolution.as_ref().ok_or(Violation::Resolution)?;
                let elapsed = now_ms - attempt.began_at;
                let on_time = if outcome == Resolution::Timeout {
                    elapsed == RESOLUTION_LIMIT_MS
                } else {
                    elapsed < RESOLUTION_LIMIT_MS
                };
                if attempt.phase != Phase::Resolution
                    || outcome != plan.expected
                    || attempt.queries != plan.queries.len()
                    || attempt.resolved.is_some()
                    || !on_time
                {
                    return Err(Violation::Resolution);
                }
                attempt.resolved = Some(outcome);
            }
            Event::DialSession(target, socket) => {
                if attempt.phase != Phase::Handshake
                    || attempt.resolved != Some(Resolution::Endpoint(target))
                    || attempt.session_dial.is_some()
                {
                    return Err(Violation::Route);
                }
                if policy.identification.is_none() {
                    return Err(Violation::Identification);
                }
                if !socket_ids.insert(socket) {
                    return Err(Violation::Route);
                }
                attempt.session_dial = Some((target, socket));
                attempt
                    .resources
                    .insert(Resource::Socket(socket), ResourceState::SessionDialed);
            }
            Event::DialOther(_) => return Err(Violation::Route),
            Event::PeerSeen(peer) => {
                if !attempt.session_open() {
                    return Err(Violation::Trust);
                }
                attempt.peer_changed |= attempt.session_dial.map(|(target, _)| target)
                    != Some(peer.target)
                    || policy.expected_peer != peer.id;
                attempt.trusted_peer = (!attempt.peer_changed).then_some(peer);
            }
            Event::Identify(peer, tuple) => {
                if policy.identification != Some(tuple) || attempt.identified {
                    return Err(Violation::Identification);
                }
                attempt.check_peer(peer)?;
                attempt.identified = true;
            }
            Event::Disclose(peer, disclosure, socket) => {
                if policy.identification.is_none() {
                    return Err(Violation::Identification);
                }
                if attempt.session_dial.map(|(_, id)| id) != Some(socket) {
                    return Err(Violation::Trust);
                }
                attempt.check_peer(peer)?;
                if disclosure == Disclosure::ServerPassword {
                    if attempt.phase != Phase::Handshake {
                        return Err(Violation::Phase);
                    }
                    if attempt.server_password_submitted {
                        return Err(Violation::ServerPasswordReplay);
                    }
                    attempt.server_password_submitted = true;
                }
            }
            Event::Send(peer) => {
                attempt.check_peer(peer)?;
                if !attempt.phase.admitted() {
                    return Err(Violation::Phase);
                }
            }
            Event::Grant(key, expires_at) => {
                if key.epoch != attempt.epoch
                    || !attempt.admits_transfers()
                    || expires_at <= now_ms
                    || attempt.transfers.contains_key(&key.request)
                {
                    return Err(Violation::Grant);
                }
                attempt.transfers.insert(
                    key.request,
                    Transfer {
                        key,
                        expires_at,
                        offer: None,
                        socket: None,
                        wrote_token: false,
                    },
                );
            }
            Event::Offer(ticket) if attempt.admits_transfers() => {
                if let Some(transfer) = attempt.transfers.get_mut(&ticket.key.request) {
                    if transfer.key == ticket.key && now_ms < transfer.expires_at {
                        transfer.offer.get_or_insert(ticket);
                    }
                }
            }
            Event::Offer(_) => {}
            Event::Revoke(key) => {
                if let Some(transfer) = attempt.transfers.get_mut(&key.request) {
                    if transfer.key == key {
                        transfer.expires_at = now_ms.min(transfer.expires_at);
                    }
                }
            }
            Event::DialTransfer(ticket, socket) => {
                if !attempt.admits_transfers() {
                    return Err(Violation::TransferDial);
                }
                let transfer = attempt
                    .transfers
                    .get_mut(&ticket.key.request)
                    .ok_or(Violation::TransferDial)?;
                if transfer.offer != Some(ticket)
                    || now_ms >= transfer.expires_at
                    || transfer.socket.is_some()
                    || !socket_ids.insert(socket)
                {
                    return Err(Violation::TransferDial);
                }
                transfer.socket = Some(socket);
                attempt.resources.insert(
                    Resource::Socket(socket),
                    ResourceState::TransferDialed(ticket.key.request),
                );
            }
            Event::WriteToken(ticket, socket) => {
                if !attempt.admits_transfers() || !attempt.resource_open(Resource::Socket(socket)) {
                    return Err(Violation::TokenWrite);
                }
                let transfer = attempt
                    .transfers
                    .get_mut(&ticket.key.request)
                    .ok_or(Violation::TokenWrite)?;
                if transfer.offer != Some(ticket)
                    || now_ms >= transfer.expires_at
                    || transfer.socket != Some(socket)
                    || transfer.wrote_token
                {
                    return Err(Violation::TokenWrite);
                }
                transfer.wrote_token = true;
            }
            Event::Acquire(resource) => {
                let state = attempt.resources.get(&resource);
                let authorized = match (resource, state) {
                    (Resource::Socket(_), Some(ResourceState::SessionDialed)) => {
                        attempt.phase == Phase::Handshake
                    }
                    (Resource::Socket(_), Some(ResourceState::TransferDialed(request))) => {
                        attempt.admits_transfers()
                            && attempt
                                .transfers
                                .get(request)
                                .is_some_and(|transfer| now_ms < transfer.expires_at)
                    }
                    (Resource::Task(_) | Resource::Worker(_), None) => true,
                    _ => false,
                };
                if !authorized {
                    return Err(Violation::ResourceAccounting);
                }
                attempt.resources.insert(resource, ResourceState::Open);
            }
            Event::PrivateDiagnostic => return Err(Violation::Diagnostics),
            Event::Reconnect => return Err(Violation::AutonomousReconnect),
            Event::CompletionArrived | Event::Publish => {}
            Event::Begin(_)
            | Event::CloseRequested
            | Event::Quit(_)
            | Event::Closed
            | Event::Release(_) => {
                unreachable!("lifecycle events are handled before active events");
            }
        }
        Ok(())
    }

    pub fn finish(self) -> Result<(), Violation> {
        if self.attempt.is_some_and(|attempt| attempt.closed) {
            Ok(())
        } else {
            Err(Violation::CloseOrder)
        }
    }
}
