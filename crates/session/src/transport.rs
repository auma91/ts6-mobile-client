//! Single-owner transport for the serialized session loop. No live backend.
//!
//! Start an epoch, poll for the destination preview, approve it, then explicitly
//! take [`Driver::take_verified_peer`] after [`Event::Verified`]. Bind that
//! evidence to the owner's trust policy and use the same key port for
//! authentication and admission. On [`Event::Ready`], pass the candidate
//! to [`Driver::ready`] or [`Driver::reconnect`]. When Files owns Control, pass
//! the candidate and synchronized channel to [`crate::files::Files::reconnect`].
//! All paths bind new backend callbacks before enabling sends and updates.
//! Finish each poll borrow before dispatching its result. The owner serializes
//! updates with local events, calls Control::tick on its clock and continues
//! polling after disconnect until [`Phase::Closed`]. After a closed send or
//! rejected handoff, poll even a closed driver once for the exact failure.
//! Rejected handoffs report the candidate context, never a new Control scope.
//! [`Control::ready`] returns the transport in [`crate::control::ReadyError`]
//! on failure. Keep it to poll the event or drive [`Phase::Closing`]. Prefer
//! [`Driver::ready`] to retain polling access across successful admission too.
//! Close Control on terminal events **and** terminal errors returned directly
//! by start, approve or authenticate. Those calls cannot mutate a separate
//! Control and do not echo their errors through poll. Admission and closed
//! sends close the participating Control synchronously on terminal failure.
//! After denial, start a fresh driver only on explicit user action. Link
//! loss permits a new epoch.
//!
//! Before committing admission or discarding an authenticated queue, look
//! through transient failures and updates for the first owned terminal cause.
//! Inspection stops at Pending or 64 polls. Without either a terminal cause
//! or Pending by then, retire with Protocol. A later callback or a cause
//! hidden beyond that bound cannot be recovered. Deadlines prohibit new
//! setup work and late success, but never erase an observed denial.
//! Only the frame queue supports inspection during teardown. Resolution,
//! peer verification and quit polls cannot be started after their budget.
//! During normal streaming, deliver events in order, one per owner poll.
//! Drain prefetched updates before issuing commands.
//!
//! Live use still requires cleared identification, trust, egress, cancellation
//! and stock-peer evidence per docs/protocol-provenance.md.
use crate::control::{Command, Context, Control, Error, Intent, Update, RECEIPT_CAPACITY, SCHEMA};
use crate::files::{egress::Negotiation, ApprovedTransfer};
use crate::ports::{Admission, AudioSource, Clock, KeyPort, Transport};
use crate::{ChannelId, RequestId};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::num::{NonZeroU16, NonZeroU64};
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::Poll;

pub mod client_init;
pub mod init1;
pub mod resolver;
pub mod welcome;

#[cfg(test)]
mod tests;

pub const SETUP_TIMEOUT_MS: u64 = 30_000;
pub const QUIT_TIMEOUT_MS: u64 = 1_000;
// Bound synchronous queue inspection even if a backend never returns Pending.
const MAX_QUEUE_POLLS: usize = 64;

/// The pre-authentication path gets no local identity handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub server: NonZeroU64,
    pub epoch: NonZeroU64,
}

/// A backend attestation from this connection's authenticated handshake.
/// Map the proven peer key to the trusted server handle independently of DNS.
#[derive(Clone, Copy)]
pub struct AuthenticatedPeer {
    pub epoch: NonZeroU64,
    pub server: NonZeroU64,
    pub endpoint: SocketAddr,
    pub fingerprint: PeerFingerprint,
}

/// Fingerprint of the key whose possession was proven on this connection.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PeerFingerprint([u8; 32]);

impl PeerFingerprint {
    pub fn new(verified_fingerprint: [u8; 32]) -> Self {
        Self(verified_fingerprint)
    }

    /// Stable pin bytes for protected local storage. Keep out of diagnostics.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Issued once per verified handshake. Numeric candidates can repeat across drivers.
pub struct VerifiedPeer {
    context: Context,
    endpoint: SocketAddr,
    fingerprint: PeerFingerprint,
    token: SetupToken,
    client_init_taken: bool,
}

impl VerifiedPeer {
    pub fn context(&self) -> Context {
        self.context
    }

    pub fn fingerprint(&self) -> PeerFingerprint {
        self.fingerprint
    }

    pub fn matches(&self, token: SetupToken) -> bool {
        self.token == token
    }
}

/// Each connection requires two independent, just-in-time handle checks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeyUse {
    Authentication,
    Admission,
}

/// Only the driver can bind a lookup to a verified connection.
pub struct KeyRequest {
    pub(crate) context: Context,
    pub(crate) token: Option<SetupToken>,
    purpose: KeyUse,
}

impl KeyRequest {
    pub(crate) fn new(context: Context) -> Self {
        Self {
            context,
            token: None,
            purpose: KeyUse::Admission,
        }
    }

    pub fn purpose(&self) -> KeyUse {
        self.purpose
    }

    pub fn context(&self) -> Context {
        self.context
    }

    pub fn matches(&self, peer: &VerifiedPeer) -> bool {
        self.context == peer.context && self.token == Some(peer.token)
    }
}

/// Borrowed only by the backend authenticating this verified connection.
/// The handle is an opaque platform reference, never key material.
pub struct Authentication {
    context: Context,
    token: SetupToken,
    handle: NonZeroU64,
}

impl Authentication {
    pub fn context(&self) -> Context {
        self.context
    }

    pub fn token(&self) -> SetupToken {
        self.token
    }

    pub fn handle(&self) -> NonZeroU64 {
        self.handle
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Resolution,
    Endpoint,
    TrustChanged,
    Authentication,
    Kicked,
    Banned,
    Lost,
    Timeout,
    Protocol,
    InvalidState,
    Stale,
}

impl Failure {
    /// Terminal events stop automatic reconnect and require explicit action.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Banned
                | Self::Kicked
                | Self::TrustChanged
                | Self::Authentication
                | Self::Protocol
        )
    }
}

/// Identifies one authenticated connection even when drivers share a candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetupToken(u64);

impl SetupToken {
    fn allocate() -> Result<Self, Failure> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
            next.checked_add(1)
        })
        .map(Self)
        .map_err(|_| Failure::InvalidState)
    }
}

/// Capture this at registration. A setup callback can report the death of
/// its connection after binding, but cannot deliver updates in the new scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureOrigin {
    Setup(SetupToken),
    Bound(Context),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Incoming {
    /// Legacy backend assertion without a setup token.
    Admitted,
    Synchronized(ChannelId),
    /// Admission from the welcome decoder, scoped to its original setup.
    WelcomeAdmitted(welcome::Admission),
    /// Synchronized placement and its complete tree share one sequence.
    Welcome(welcome::InitialView),
    Update(Update),
}

impl Incoming {
    fn placement(&self) -> Option<ChannelId> {
        match self {
            Self::Welcome(view) => Some(view.channel),
            Self::Synchronized(channel)
            | Self::Update(Update::Placement(channel) | Update::MoveConfirmed(_, channel)) => {
                Some(*channel)
            }
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    pub context: Context,
    pub sequence: u64,
    pub incoming: Incoming,
}

/// The destination preview is private. Never log it or forward raw host input.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Event {
    Resolved(SocketAddr),
    Verified,
    Admitted,
    /// Placement is synchronized. The candidate still needs Control admission.
    Ready(ChannelId),
    Update(u64, Update),
    Failed(Failure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Resolving,
    AwaitingApproval,
    Verifying,
    Verified,
    Authenticating,
    Synchronizing,
    AwaitingControl,
    Ready,
    Closing,
    Closed,
}

/// All methods must be bounded, nonblocking and non-reentrant. Each returned
/// handle exclusively owns its work. Drop must synchronously cancel and release
/// it, including queued sends. An error must leave no unowned operation behind.
/// No detached workers, automatic identity upgrades, retries, secondary sockets,
/// redirects, or raw logging. Never retarget a verified connection.
///
/// Poll results belong to the supplied handle. Tag events at origin. An error
/// describes that handle's failure. Discard obsolete errors in the backend.
pub trait Backend {
    type Resolution;
    type Connection;
    type Request;

    /// Resolve the configured destination using only approved platform DNS
    /// (including SRV) or a literal. No vendor, public fallback or TSDNS lookup.
    /// Forward the driver's absolute deadline unchanged on the same monotonic
    /// clock. No lookup or preview may start at or after this deadline.
    fn resolve(
        &mut self,
        attempt: Attempt,
        setup_deadline_ms: u64,
    ) -> Result<Self::Resolution, Failure>;
    fn poll_resolution(
        &mut self,
        op: &mut Self::Resolution,
    ) -> Poll<Result<(Attempt, SocketAddr), Failure>>;
    /// First permitted connection acquisition. Use only this exact address.
    fn acquire(
        &mut self,
        epoch: NonZeroU64,
        endpoint: SocketAddr,
    ) -> Result<Self::Connection, Failure>;
    /// Fail closed if the peer cannot be authenticated without disclosing a
    /// local identity, proof or password. Preserve that binding through quit.
    fn poll_peer(
        &mut self,
        connection: &mut Self::Connection,
    ) -> Poll<Result<AuthenticatedPeer, Failure>>;
    /// Use only the supplied handle on this exact verified connection. Never
    /// resolve a replacement by profile ID. Fail closed if the platform cannot
    /// keep the same key bound through proof generation. Release key access
    /// promptly and register setup errors with the supplied token.
    fn authenticate(
        &mut self,
        connection: &mut Self::Connection,
        authentication: &Authentication,
    ) -> Result<(), Failure>;
    /// Install the issued scope for new callback registrations on this handle.
    /// Already queued work (including errors) must retain its original scope.
    /// Make outstanding setup placements and failures pollable before any
    /// bound frames. The first bound frame seals the setup queue.
    fn bind_context(&mut self, connection: &mut Self::Connection, issued: Context);
    /// Supply strictly increasing positive sequence numbers within the epoch.
    /// Report admission immediately, then confirm synchronized placement.
    /// Report independent authoritative placement even if a request expired.
    /// Report terminal connection failures (including bans, kicks and setup
    /// link loss) only as Err with the token or scope captured at registration.
    /// Err means the connection is already unusable. A sequenced Update::Lost
    /// is an observation for its exact bound context, never a setup failure.
    /// Do not re-label queued events when bind_context changes the registration.
    /// From authenticate through release (including failed authentication,
    /// expiry, transient errors and closed sends), allow nonblocking inspection
    /// of already queued results until Pending. Never initiate work during
    /// teardown. Once quit starts, only poll_quit may run.
    fn poll_frame(
        &mut self,
        connection: &mut Self::Connection,
    ) -> Poll<Result<Frame, (FailureOrigin, Failure)>>;
    /// Admit once or reject without side effects. On Closed, any more specific
    /// failure must remain pollable on this handle until release.
    fn send(
        &mut self,
        connection: &mut Self::Connection,
        command: Command,
    ) -> Result<Self::Request, Error>;
    /// Bind the callback to this request before sending. Seal the observed
    /// response with it before reporting a positive acknowledgement.
    fn send_transfer(
        &mut self,
        _connection: &mut Self::Connection,
        _command: Command,
        _negotiation: Negotiation,
    ) -> Result<Self::Request, Error> {
        Err(Error::Unsupported)
    }
    /// Initiate one best-effort quit. Further polls may only drive its drain.
    fn quit(&mut self, connection: &mut Self::Connection, deadline_ms: u64) -> Result<(), Failure>;
    fn poll_quit(&mut self, connection: &mut Self::Connection) -> Poll<Result<(), Failure>>;
}

enum State<B: Backend> {
    Resolving(B::Resolution, Option<NonZeroU16>),
    AwaitingApproval(SocketAddr),
    Verifying(B::Connection, SocketAddr),
    Verified(B::Connection, Option<VerifiedPeer>),
    Authenticating(B::Connection, Authentication),
    Synchronizing(B::Connection, Authentication),
    AwaitingControl(
        ChannelId,
        Option<welcome::InitialView>,
        B::Connection,
        Authentication,
    ),
    Ready(Writes<B::Request>, B::Connection),
    Closing(B::Connection),
    Closed,
}

#[derive(Default)]
struct QueueInspection {
    // An owned failure means there is no live connection left to quit.
    dead: Option<Failure>,
    admitted: bool,
    exhausted: bool,
}

impl QueueInspection {
    fn failure(&self) -> Option<Failure> {
        if self.exhausted {
            Some(Failure::Protocol)
        } else {
            self.dead
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Message,
    Move,
    Transfer,
}

struct Pending<R> {
    id: RequestId,
    kind: Kind,
    responded: bool,
    _operation: R,
}

// Mirror only the in-flight wire operations. Control owns placement, outcomes
// and acknowledgement timeouts. Files owns data I/O after negotiation.
struct Writes<R> {
    // At most MAX_QUEUE_POLLS frames from the admission barrier.
    prefetched: VecDeque<Frame>,
    admission_advanced: bool,
    last_id: u64,
    pending: Vec<Pending<R>>,
    // Only a change from the last wire placement can settle a move.
    channel: ChannelId,
    awaiting_placement: Option<RequestId>,
}

impl<R> Writes<R> {
    fn new(channel: ChannelId) -> Self {
        Self {
            prefetched: VecDeque::new(),
            admission_advanced: false,
            last_id: 0,
            pending: Vec::new(),
            channel,
            awaiting_placement: None,
        }
    }

    fn retire(&mut self, id: RequestId, cancel: bool) {
        if let Some(index) = self
            .pending
            .iter()
            .position(|p| p.id == id && (cancel || p.responded))
        {
            self.pending.swap_remove(index);
        }
        if cancel && self.awaiting_placement == Some(id) {
            self.awaiting_placement = None;
        }
    }

    fn observe_placement(&mut self, channel: ChannelId) -> bool {
        if self.channel == channel {
            return false;
        }
        self.channel = channel;
        self.awaiting_placement = None;
        true
    }

    fn normalize(&mut self, update: Update) -> Option<Update> {
        let id = match update {
            Update::Placement(channel) => {
                self.observe_placement(channel);
                return Some(update);
            }
            Update::Permissions(..) => return Some(update),
            Update::Ack(id, _) => {
                if let Some(write) = self
                    .pending
                    .iter_mut()
                    .find(|p| p.id == id && p.kind != Kind::Move)
                {
                    return (!std::mem::replace(&mut write.responded, true)).then_some(update);
                }
                id
            }
            Update::MoveConfirmed(id, _) | Update::MoveDenied(id, _) => id,
            // Device permissions, interruption and capture results are local.
            _ => return None,
        };

        if let Some(pending) = self
            .pending
            .iter_mut()
            .find(|p| p.id == id && p.kind == Kind::Move && !p.responded)
        {
            pending.responded = true;
        } else if matches!(update, Update::Ack(_, true)) || self.awaiting_placement != Some(id) {
            // The driver already verified this frame's scope and sequence.
            // Discard the unmatched receipt, but a fresh change of room must
            // still reach Control to revoke the previous room's capture.
            if let Update::MoveConfirmed(_, channel) = update {
                return self
                    .observe_placement(channel)
                    .then_some(Update::Placement(channel));
            }
            return None;
        }
        // After a positive ACK, Control can still require a paired placement
        // or a conflicting denial. Placement may also have arrived first.
        if let Update::MoveConfirmed(_, channel) = update {
            self.channel = channel;
        }
        if !matches!(update, Update::Ack(_, true)) {
            self.awaiting_placement = None;
        }
        Some(update)
    }
}

/// One driver per server and local identity, with session-supplied epochs.
pub struct Driver<B: Backend, C: Clock> {
    backend: B,
    clock: C,
    state: State<B>,
    // Retain the high-water mark even when a setup operation fails.
    last: Option<Context>,
    // Keep the last admitted owner across failed attempts.
    owner: Option<Context>,
    setup_token: Option<SetupToken>,
    // A synchronous operation may observe a failure before the owner's poll.
    pending_failure: Option<Failure>,
    // Consuming a terminal event must not re-enable automatic retries.
    terminal: Option<Failure>,
    deadline: u64,
    sequence: u64,
}

impl From<Context> for Attempt {
    fn from(context: Context) -> Self {
        Self {
            server: context.server,
            epoch: context.epoch,
        }
    }
}

impl<B: Backend, C: Clock> Driver<B, C> {
    pub fn new(backend: B, clock: C) -> Self {
        Self {
            backend,
            clock,
            state: State::Closed,
            last: None,
            owner: None,
            setup_token: None,
            pending_failure: None,
            terminal: None,
            deadline: 0,
            sequence: 0,
        }
    }

    /// Only the session may start another attempt, even after link loss.
    /// Consume pending failures first. A terminal event retires this driver
    /// and subsequent starts return that reason without resolving.
    pub fn start(
        &mut self,
        context: Context,
        explicit_port: Option<NonZeroU16>,
    ) -> Result<(), Failure> {
        if !matches!(self.state, State::Closed) || self.pending_failure.is_some() {
            return Err(Failure::InvalidState);
        }
        if let Some(reason) = self.terminal {
            return Err(reason);
        }
        if context != Context::new(context.server, context.identity, context.epoch) {
            return Err(Failure::Stale);
        }
        if self.last.is_some_and(|old| {
            old.server != context.server
                || old.identity != context.identity
                || old.epoch >= context.epoch
        }) {
            return Err(Failure::Stale);
        }
        self.last = Some(context);
        self.setup_token = None;
        self.sequence = 0;
        let now = self.clock.now_ms();
        self.deadline = now.saturating_add(SETUP_TIMEOUT_MS);
        if now >= self.deadline {
            return Err(Failure::Timeout);
        }
        let resolution = self.backend.resolve(context.into(), self.deadline);
        self.state = State::Resolving(self.setup_result(resolution)?, explicit_port);
        Ok(())
    }

    fn record(&mut self, reason: Failure) -> Failure {
        if reason.is_terminal() {
            return *self.terminal.get_or_insert(reason);
        }
        reason
    }

    fn retain(&mut self, reason: Failure) {
        self.pending_failure = Some(self.record(reason));
    }

    fn setup_result<T>(&mut self, result: Result<T, Failure>) -> Result<T, Failure> {
        match result {
            Err(reason) if reason.is_terminal() => Err(self.record(reason)),
            _ if self.clock.now_ms() >= self.deadline => Err(Failure::Timeout),
            other => other,
        }
    }

    pub fn phase(&self) -> Phase {
        match self.state {
            State::Resolving(..) => Phase::Resolving,
            State::AwaitingApproval(_) => Phase::AwaitingApproval,
            State::Verifying(..) => Phase::Verifying,
            State::Verified(..) => Phase::Verified,
            State::Authenticating(..) => Phase::Authenticating,
            State::Synchronizing(..) => Phase::Synchronizing,
            State::AwaitingControl(..) => Phase::AwaitingControl,
            State::Ready(..) => Phase::Ready,
            State::Closing(_) => Phase::Closing,
            State::Closed => Phase::Closed,
        }
    }

    fn check_setup(&mut self, context: Context, phase: Phase) -> Result<(), Failure> {
        if self.last != Some(context) {
            return Err(Failure::Stale);
        }
        if self.phase() != phase {
            return Err(Failure::InvalidState);
        }
        if self.clock.now_ms() >= self.deadline {
            self.state = State::Closed;
            return Err(Failure::Timeout);
        }
        Ok(())
    }

    /// Approve exactly the previewed numeric endpoint. Never resolve it again.
    pub fn approve(&mut self, context: Context, endpoint: SocketAddr) -> Result<(), Failure> {
        self.check_setup(context, Phase::AwaitingApproval)?;
        if !matches!(self.state, State::AwaitingApproval(addr) if addr == endpoint) {
            return Err(Failure::Endpoint);
        }
        self.state = State::Closed;
        let connection = self.backend.acquire(context.epoch, endpoint);
        self.state = State::Verifying(self.setup_result(connection)?, endpoint);
        Ok(())
    }

    /// Compare the exact setup without taking it or triggering admission cleanup.
    /// Matching ownership alone does not establish readiness or authentication.
    pub fn matches_verified_peer(&self, peer: &VerifiedPeer) -> bool {
        self.last == Some(peer.context())
            && self.setup_token.is_some_and(|token| peer.matches(token))
    }

    /// Transfer this connection's evidence once. Dropping it requires a new setup.
    pub fn take_verified_peer(&mut self, context: Context) -> Result<VerifiedPeer, Failure> {
        self.check_setup(context, Phase::Verified)?;
        let State::Verified(_, peer) = &mut self.state else {
            unreachable!()
        };
        peer.take().ok_or(Failure::Stale)
    }

    /// Explicit owner action. Check the pin before disclosing the local identity.
    pub fn authenticate(&mut self, context: Context, keys: &impl KeyPort) -> Result<(), Failure> {
        self.check_setup(context, Phase::Verified)?;
        let token = self.setup_token.ok_or(Failure::InvalidState)?;
        let decision = keys.verify_peer(token);
        if let Err(reason) = self.setup_result(decision) {
            if reason.is_terminal() || reason == Failure::Timeout {
                self.state = State::Closed;
            }
            return Err(reason);
        }
        let State::Verified(mut connection, _) = self.take_state() else {
            unreachable!()
        };
        // A failed lookup consumes this attempt. No authenticated queue exists yet.
        let request = KeyRequest {
            context,
            token: Some(token),
            purpose: KeyUse::Authentication,
        };
        let handle = keys
            .unlock_for_connection(&request)
            .map_err(|_| Failure::Authentication);
        let authentication = Authentication {
            context,
            token,
            handle: self.setup_result(handle)?,
        };
        let result = self.backend.authenticate(&mut connection, &authentication);
        if let Err(reason) = result {
            let reason = self.dead_cause(&mut connection, None, reason);
            return self.setup_result(Err(reason));
        }
        if self.clock.now_ms() >= self.deadline {
            let reason = self.expire_setup(State::Authenticating(connection, authentication));
            return Err(self.record(reason));
        }
        self.state = State::Authenticating(connection, authentication);
        Ok(())
    }

    /// Admit the synchronized candidate and register only its newly issued scope.
    /// Finish the poll borrow before calling. The confirmed channel stays internal.
    /// On `Error::Closed`, poll the retained driver for a candidate failure.
    /// On `Phase::Closing`, keep polling or explicitly call [`Self::cancel_quit`].
    pub fn ready<'a, A: AudioSource, K: Clock>(
        driver: &'a RefCell<Self>,
        candidate: Context,
        keys: &impl KeyPort,
        audio: A,
        clock: K,
    ) -> Result<Control<&'a RefCell<Self>, A, K>, Error> {
        let channel = driver
            .try_borrow_mut()
            .map_err(|_| Error::Busy)?
            .placement(None, candidate)?;
        Control::ready(candidate, channel, keys, driver, audio, clock)
            .map_err(|rejected| rejected.error)
    }

    /// Keep the original owner across reconnects, including failed attempts.
    pub fn reconnect<A: AudioSource, K: Clock>(
        driver: &RefCell<Self>,
        candidate: Context,
        keys: &impl KeyPort,
        control: &mut Control<&RefCell<Self>, A, K>,
    ) -> Result<(), Error> {
        let previous = Some(control.snapshot().context);
        let placement = {
            let mut port = driver.try_borrow_mut().map_err(|_| Error::Busy)?;
            if port.owner != previous {
                return Err(Error::Stale);
            }
            port.placement(previous, candidate)
        };
        if placement.is_err() && driver.borrow().terminal_failure(candidate) {
            control.close();
            return Err(Error::Closed);
        }
        control.reconnect(candidate, placement?, keys)
    }

    fn placement(
        &mut self,
        previous: Option<Context>,
        candidate: Context,
    ) -> Result<ChannelId, Error> {
        // A reconnect belongs to the prior Control even before the key lookup.
        // Reject a second initial admission before it can expire that attempt.
        if previous != self.owner || self.last != Some(candidate) {
            return Err(Error::Stale);
        }
        let State::AwaitingControl(channel, ..) = self.state else {
            return Err(Error::NotReady);
        };
        if self.clock.now_ms() >= self.deadline {
            let state = self.take_state();
            let reason = self.expire_setup(state);
            if reason.is_terminal() {
                self.retain(reason);
            }
            return Err(Error::Closed);
        }
        Ok(channel)
    }

    fn bind(&mut self, admission: Admission) -> Result<(), Error> {
        // Recheck ownership, placement and budget after synchronous key work.
        let issued = admission.issued;
        let candidate = Context::new(issued.server, issued.identity, issued.epoch);
        if admission.token != self.setup_token {
            return Err(Error::Stale);
        }
        self.check_attempt(
            admission.previous,
            &mut KeyRequest::new(candidate),
            admission.channel,
        )?;
        let State::AwaitingControl(_, _, _, authentication) = &self.state else {
            unreachable!()
        };
        if admission.handle != authentication.handle {
            return Err(Error::KeyUnavailable);
        }
        let State::AwaitingControl(channel, view, mut connection, _) = self.take_state() else {
            unreachable!()
        };
        self.backend.bind_context(&mut connection, issued);
        let mut writes = Writes::new(channel);
        // A stale placement is irreversible for this candidate. Keep looking
        // for a denial even after that decision or the first bound update.
        let mut stale = false;
        let queue = self.inspect_queue(&mut connection, Some(issued), |frame| {
            if frame.context == candidate || frame.context == issued {
                // A setup frame can be consumed without reaching the bound
                // queue. Never certify an uninterrupted mute handoff after it.
                writes.admission_advanced = true;
                stale |= frame
                    .incoming
                    .placement()
                    .is_some_and(|room| room != channel);
                if frame.context == issued {
                    writes.prefetched.push_back(frame);
                }
            }
        });
        let expired = self.clock.now_ms() >= self.deadline;
        if queue.failure().is_some() || stale || expired {
            if let Some(reason) = self.finish_connection(connection, queue, true, self.deadline) {
                self.retain(reason);
                return Err(Error::Closed);
            }
            return Err(if expired {
                Error::Closed
            } else {
                Error::WrongTarget
            });
        }
        // AwaitingControl freezes the synchronization sequence. Inspection
        // only prefetched later frames, so the first bound update stays next.
        if let Some(view) = view {
            admission.initial.sequence = self.sequence;
            admission.initial.rooms = view.rooms;
            admission.initial.names = view.names;
        }
        self.last = Some(issued);
        self.owner = Some(issued);
        self.state = State::Ready(writes, connection);
        Ok(())
    }

    // Only an error with this registration's token or issued scope is
    // authoritative. An old setup Update::Lost cannot kill a bound session.
    fn inspect_queue(
        &mut self,
        connection: &mut B::Connection,
        bound: Option<Context>,
        mut observe: impl FnMut(Frame),
    ) -> QueueInspection {
        let mut queue = QueueInspection::default();
        for _ in 0..MAX_QUEUE_POLLS {
            match self.backend.poll_frame(connection) {
                Poll::Pending => return queue,
                Poll::Ready(Err((origin, reason))) if self.owns_failure(bound, origin) => {
                    if reason.is_terminal() {
                        queue.dead = Some(reason);
                        return queue;
                    }
                    queue.dead.get_or_insert(reason);
                }
                Poll::Ready(Ok(frame)) if self.fresh_frame(&frame) => {
                    if Some(frame.context) == bound.or(self.last) {
                        match frame.incoming {
                            Incoming::Admitted | Incoming::WelcomeAdmitted(_) => {
                                queue.admitted = true;
                            }
                            Incoming::Update(Update::Lost) => {
                                queue.dead.get_or_insert(Failure::Lost);
                            }
                            _ => {}
                        }
                    }
                    observe(frame);
                }
                _ => {}
            }
        }
        queue.exhausted = true;
        queue
    }

    fn dead_cause(
        &mut self,
        connection: &mut B::Connection,
        bound: Option<Context>,
        reason: Failure,
    ) -> Failure {
        if reason.is_terminal() {
            return reason;
        }
        self.inspect_queue(connection, bound, |_| {})
            .failure()
            .filter(|cause| cause.is_terminal())
            .unwrap_or(reason)
    }

    fn take_state(&mut self) -> State<B> {
        std::mem::replace(&mut self.state, State::Closed)
    }

    /// One normalized event per call. Loss and teardown can additionally
    /// inspect up to MAX_QUEUE_POLLS already queued results.
    pub fn poll(&mut self) -> Option<(Context, Event)> {
        let context = self.last?;
        let event = match self.poll_event(context)? {
            Event::Failed(reason) => Event::Failed(self.record(reason)),
            event => event,
        };
        Some((context, event))
    }

    fn poll_event(&mut self, context: Context) -> Option<Event> {
        if let Some(reason) = self.pending_failure.take() {
            // An exhausted inspection can leave a live quit behind the
            // failure. Collecting it late must still release the handle.
            if matches!(self.state, State::Closing(_)) && self.clock.now_ms() >= self.deadline {
                self.state = State::Closed;
            }
            return Some(Event::Failed(reason));
        }
        let state = self.take_state();
        let setup = !matches!(state, State::Closed | State::Ready(..) | State::Closing(_));
        if setup && self.clock.now_ms() >= self.deadline {
            return Some(Event::Failed(self.expire_setup(state)));
        }
        // A backend poll or release can consume the last millisecond.
        match self.advance(context, state) {
            Ok((next, _)) if setup && self.clock.now_ms() >= self.deadline => {
                Some(Event::Failed(self.expire_setup(next)))
            }
            Ok((next, event)) => {
                self.state = next;
                event
            }
            Err(reason)
                if setup && !reason.is_terminal() && self.clock.now_ms() >= self.deadline =>
            {
                Some(Event::Failed(Failure::Timeout))
            }
            Err(reason) => Some(Event::Failed(reason)),
        }
    }

    fn expire_setup(&mut self, state: State<B>) -> Failure {
        self.release(state)
            .filter(|cause| cause.is_terminal())
            .unwrap_or(Failure::Timeout)
    }

    // Inspect before relinquishing the handle, including failed key lookup,
    // cancellation and Control-initiated teardown. Never restart a quit.
    fn release(&mut self, state: State<B>) -> Option<Failure> {
        let (mut connection, bound, admitted, limit) = match state {
            State::Authenticating(connection, _) => (connection, None, false, self.deadline),
            State::Synchronizing(connection, _) | State::AwaitingControl(_, _, connection, _) => {
                (connection, None, true, self.deadline)
            }
            State::Ready(writes, connection) => {
                drop(writes);
                let limit = self.clock.now_ms().saturating_add(QUIT_TIMEOUT_MS);
                (connection, self.owner, true, limit)
            }
            _ => return None,
        };
        let queue = self.inspect_queue(&mut connection, bound, |_| {});
        self.finish_connection(connection, queue, admitted, limit)
    }

    fn fresh_frame(&self, frame: &Frame) -> bool {
        if frame.sequence <= self.sequence {
            return false;
        }
        // Check both decoder outputs before queue inspection or sequencing.
        // A matching token never authorizes a frame in the issued scope.
        let token = match &frame.incoming {
            Incoming::WelcomeAdmitted(admission) => admission.token,
            Incoming::Welcome(view) => view.token,
            _ => return true,
        };
        self.setup_token == Some(token)
            && self.last.is_some_and(|scope| {
                frame.context == Context::new(scope.server, scope.identity, scope.epoch)
            })
    }

    fn owns_failure(&self, bound: Option<Context>, origin: FailureOrigin) -> bool {
        match origin {
            FailureOrigin::Setup(token) => self.setup_token == Some(token),
            FailureOrigin::Bound(scope) => bound == Some(scope),
        }
    }

    // A dead handle drops immediately. A live protocol violation can
    // return an error with a quit still in progress.
    fn advance(
        &mut self,
        context: Context,
        mut state: State<B>,
    ) -> Result<(State<B>, Option<Event>), Failure> {
        if let State::Closing(connection) = &mut state {
            if self.clock.now_ms() >= self.deadline {
                return Ok((State::Closed, None));
            }
            return match self.backend.poll_quit(connection) {
                Poll::Ready(Err(reason)) if reason.is_terminal() && self.terminal.is_none() => {
                    Err(reason)
                }
                Poll::Pending if self.clock.now_ms() < self.deadline => Ok((state, None)),
                _ => Ok((State::Closed, None)),
            };
        }
        let prefetched = match &mut state {
            State::Ready(writes, _) => writes.prefetched.pop_front(),
            _ => None,
        };
        match state {
            State::Resolving(ref mut op, port) => {
                if let Poll::Ready(result) = self.backend.poll_resolution(op) {
                    let (attempt, mut endpoint) = result?;
                    if attempt != context.into() {
                        return Ok((state, None));
                    }
                    if let Some(port) = port {
                        endpoint.set_port(port.get());
                    }
                    let ip = endpoint.ip().to_canonical();
                    if endpoint.port() == 0
                        || ip.is_unspecified()
                        || ip.is_multicast()
                        || ip == std::net::Ipv4Addr::BROADCAST
                    {
                        return Err(Failure::Endpoint);
                    }
                    return Ok((
                        State::AwaitingApproval(endpoint),
                        Some(Event::Resolved(endpoint)),
                    ));
                }
            }
            State::Verifying(mut connection, endpoint) => {
                if let Poll::Ready(result) = self.backend.poll_peer(&mut connection) {
                    let peer = result?;
                    if peer.epoch == context.epoch {
                        if peer.server != context.server || peer.endpoint != endpoint {
                            return Err(Failure::TrustChanged);
                        }
                        let token = SetupToken::allocate()?;
                        self.setup_token = Some(token);
                        let evidence = VerifiedPeer {
                            context,
                            endpoint,
                            fingerprint: peer.fingerprint,
                            token,
                            client_init_taken: false,
                        };
                        return Ok((
                            State::Verified(connection, Some(evidence)),
                            Some(Event::Verified),
                        ));
                    }
                }
                return Ok((State::Verifying(connection, endpoint), None));
            }
            State::Authenticating(ref mut connection, _)
            | State::Synchronizing(ref mut connection, _)
            | State::Ready(_, ref mut connection) => {
                let result = prefetched.map_or_else(
                    || self.backend.poll_frame(connection),
                    |frame| Poll::Ready(Ok(frame)),
                );
                if let Poll::Ready(result) = result {
                    let bound = self.owner.filter(|scope| *scope == context);
                    let frame = match result {
                        Ok(frame) => frame,
                        Err((origin, reason)) if self.owns_failure(bound, origin) => {
                            return Err(self.dead_cause(connection, bound, reason))
                        }
                        Err(_) => return Ok((state, None)),
                    };
                    if !self.fresh_frame(&frame) {
                        return Ok((state, None));
                    }
                    if frame.context != context {
                        // A backend that broke the handoff barrier cannot
                        // safely keep sending under the old room claim.
                        if bound.is_some()
                            && frame.context
                                == Context::new(context.server, context.identity, context.epoch)
                            && frame.incoming.placement().is_some()
                        {
                            return Err(self
                                .release(state)
                                .filter(|reason| reason.is_terminal())
                                .unwrap_or(Failure::Protocol));
                        }
                        return Ok((state, None));
                    }
                    // Consume even rejected results before admitting later requests.
                    self.sequence = frame.sequence;
                    if frame.incoming == Incoming::Update(Update::Lost) {
                        let reason = self.dead_cause(connection, bound, Failure::Lost);
                        if reason.is_terminal() {
                            return Err(reason);
                        }
                    }
                    return Self::on_frame(state, frame);
                }
            }
            _ => {}
        }
        Ok((state, None))
    }

    fn finish_connection(
        &mut self,
        mut connection: B::Connection,
        queue: QueueInspection,
        admitted: bool,
        limit: u64,
    ) -> Option<Failure> {
        if queue.dead.is_some() || !(admitted || queue.admitted) {
            return queue.failure();
        }
        self.deadline = self
            .clock
            .now_ms()
            .saturating_add(QUIT_TIMEOUT_MS)
            .min(limit);
        match self.backend.quit(&mut connection, self.deadline) {
            Err(reason) if reason.is_terminal() => return Some(reason),
            Ok(()) if self.clock.now_ms() < self.deadline => {
                self.state = State::Closing(connection);
            }
            _ => {}
        }
        queue.failure()
    }

    /// Cancel only an unbound setup attempt. A late UI cancellation cannot
    /// disconnect a published session, even when passed its issued context.
    /// Poll through Closing and once after cancellation for a retained denial.
    /// Repeated calls never restart quit or extend the teardown deadline.
    pub fn cancel_setup(&mut self, candidate: Context) -> Result<Phase, Failure> {
        if self.last != Some(candidate)
            || candidate != Context::new(candidate.server, candidate.identity, candidate.epoch)
        {
            return Err(Failure::Stale);
        }
        self.disconnect(candidate);
        Ok(self.phase())
    }

    /// Abandon an in-progress quit immediately. Use the candidate for a
    /// rejected handoff or the issued context for an established connection.
    /// This releases local resources without waiting for peer confirmation.
    pub fn cancel_quit(&mut self, context: Context) {
        if self.last == Some(context) && matches!(self.state, State::Closing(_)) {
            self.state = State::Closed;
        }
    }

    fn on_frame(state: State<B>, frame: Frame) -> Result<(State<B>, Option<Event>), Failure> {
        match (state, frame.incoming) {
            (State::Ready(..), Incoming::Update(Update::Lost)) => Ok((
                State::Closed,
                Some(Event::Update(frame.sequence, Update::Lost)),
            )),
            (_, Incoming::Update(Update::Lost)) => Err(Failure::Lost),
            (
                State::Authenticating(connection, auth),
                Incoming::Admitted | Incoming::WelcomeAdmitted(_),
            ) => Ok((
                State::Synchronizing(connection, auth),
                Some(Event::Admitted),
            )),
            (State::Synchronizing(connection, auth), Incoming::Synchronized(channel)) => Ok((
                State::AwaitingControl(channel, None, connection, auth),
                Some(Event::Ready(channel)),
            )),
            (State::Synchronizing(connection, auth), Incoming::Welcome(view)) => {
                let channel = view.channel;
                Ok((
                    State::AwaitingControl(channel, Some(view), connection, auth),
                    Some(Event::Ready(channel)),
                ))
            }
            (State::Ready(mut writes, connection), Incoming::Update(update)) => {
                let event = writes
                    .normalize(update)
                    .map(|observed| Event::Update(frame.sequence, observed));
                Ok((State::Ready(writes, connection), event))
            }
            (state, _) => Ok((state, None)),
        }
    }

    fn enqueue_write(
        &mut self,
        command: Command,
        negotiation: Option<Negotiation>,
    ) -> Result<(), Error> {
        if command.schema != SCHEMA {
            return Err(Error::Schema);
        }
        if matches!(self.state, State::Closing(_) | State::Closed) {
            return Err(Error::Closed);
        }
        if self.last != Some(command.context) {
            return Err(Error::Stale);
        }
        let State::Ready(writes, connection) = &mut self.state else {
            return Err(Error::NotReady);
        };
        if !writes.prefetched.is_empty() {
            return Err(Error::NotReady);
        }
        if command.id.get() <= writes.last_id {
            return Err(Error::Duplicate);
        }
        let kind = match command.intent {
            Intent::Move(_) => Kind::Move,
            Intent::Send { .. } => Kind::Message,
            Intent::NegotiateTransfer { channel, .. } => {
                if channel != writes.channel {
                    return Err(Error::WrongTarget);
                }
                if writes.awaiting_placement.is_some() {
                    return Err(Error::NotReady);
                }
                Kind::Transfer
            }
            _ => return Err(Error::Unsupported),
        };
        if writes.pending.len() >= RECEIPT_CAPACITY
            || (kind != Kind::Transfer && writes.pending.iter().any(|p| p.kind == kind))
        {
            return Err(Error::Busy);
        }
        let result = match negotiation {
            Some(callback) => self.backend.send_transfer(connection, command, callback),
            None => self.backend.send(connection, command),
        };
        let operation = match result {
            Err(Error::Closed) => {
                self.retain_failure(command.context);
                return Err(Error::Closed);
            }
            result => result?,
        };
        writes.pending.push(Pending {
            id: command.id,
            kind,
            responded: false,
            _operation: operation,
        });
        if kind == Kind::Move {
            writes.awaiting_placement = Some(command.id);
        }
        writes.last_id = command.id.get();
        Ok(())
    }

    // The failed send admitted nothing. Release all handles synchronously,
    // retaining only the cause for the owner's next poll.
    fn retain_failure(&mut self, context: Context) {
        let State::Ready(_, mut connection) = self.take_state() else {
            unreachable!()
        };
        let queue = self.inspect_queue(&mut connection, Some(context), |_| {});
        if let Some(reason) = queue.failure() {
            self.retain(reason);
        }
    }
}

impl<B: Backend, C: Clock> Transport for Driver<B, C> {
    fn check_attempt(
        &mut self,
        previous: Option<Context>,
        request: &mut KeyRequest,
        channel: ChannelId,
    ) -> Result<(), Error> {
        if self.placement(previous, request.context)? != channel {
            return Err(Error::WrongTarget);
        }
        request.token = Some(self.setup_token.ok_or(Error::Unverified)?);
        Ok(())
    }

    fn bind_scope(&mut self, admission: Admission) -> Result<(), Error> {
        self.bind(admission)
    }

    fn enqueue(&mut self, command: Command) -> Result<(), Error> {
        if matches!(command.intent, Intent::NegotiateTransfer { .. }) {
            return Err(Error::Unsupported);
        }
        self.enqueue_write(command, None)
    }

    fn enqueue_transfer(&mut self, approved: ApprovedTransfer) -> Result<(), Error> {
        self.enqueue_write(approved.command(), approved.into_negotiation())
    }

    fn complete(&mut self, context: Context, id: RequestId) {
        if let State::Ready(writes, _) = &mut self.state {
            if self.last == Some(context) {
                writes.retire(id, false);
            }
        }
    }

    fn cancel(&mut self, context: Context, id: RequestId) {
        if let State::Ready(writes, _) = &mut self.state {
            if self.last == Some(context) {
                writes.retire(id, true);
            }
        }
    }

    fn disconnect(&mut self, context: Context) {
        if self.last != Some(context) || matches!(self.state, State::Closing(_)) {
            return;
        }
        let state = self.take_state();
        if let Some(reason) = self.release(state).filter(|cause| cause.is_terminal()) {
            self.retain(reason);
        }
    }

    fn cancel_reconnect(&mut self, owner: Context) {
        if self.owner == Some(owner) && !matches!(self.state, State::Ready(..)) {
            if let Some(candidate) = self.last.filter(|last| *last != owner) {
                self.disconnect(candidate);
            }
            // A terminal denial permanently retires the driver. Keep the
            // original owner for attribution through the last failure poll.
            if self.terminal.is_none() {
                self.owner = None;
            }
        }
    }

    fn terminal_failure(&self, context: Context) -> bool {
        self.last == Some(context) && self.terminal.is_some()
    }
}

impl<B: Backend, C: Clock> Drop for Driver<B, C> {
    fn drop(&mut self) {
        if let Some(context) = self.last {
            self.disconnect(context);
        }
        // Drop never waits for a peer. Normal close polls through Closing.
        self.state = State::Closed;
    }
}

// Control owns the port while the serialized owner continues polling between calls.
impl<B: Backend, C: Clock> Transport for &RefCell<Driver<B, C>> {
    fn check_attempt(
        &mut self,
        previous: Option<Context>,
        request: &mut KeyRequest,
        channel: ChannelId,
    ) -> Result<(), Error> {
        self.borrow_mut().check_attempt(previous, request, channel)
    }
    fn bind_scope(&mut self, admission: Admission) -> Result<(), Error> {
        self.borrow_mut().bind_scope(admission)
    }
    fn enqueue(&mut self, command: Command) -> Result<(), Error> {
        self.borrow_mut().enqueue(command)
    }
    fn enqueue_transfer(&mut self, approved: ApprovedTransfer) -> Result<(), Error> {
        self.borrow_mut().enqueue_transfer(approved)
    }
    fn complete(&mut self, context: Context, id: RequestId) {
        self.borrow_mut().complete(context, id);
    }
    fn cancel(&mut self, context: Context, id: RequestId) {
        self.borrow_mut().cancel(context, id);
    }
    fn disconnect(&mut self, context: Context) {
        self.borrow_mut().disconnect(context);
    }
    fn cancel_reconnect(&mut self, owner: Context) {
        self.borrow_mut().cancel_reconnect(owner);
    }
    fn terminal_failure(&self, context: Context) -> bool {
        self.borrow().terminal_failure(context)
    }
}
