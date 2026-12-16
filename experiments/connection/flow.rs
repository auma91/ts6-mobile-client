//! Serialized opening through local proof inspection.
pub mod acquire;
pub mod foreground;
pub mod proof;
use crate::{AckConfig, Handoff, Inputs, Probe, Scope};
use proof::ProofWait;
use std::{
    net::{Ipv4Addr, SocketAddr},
    ops::ControlFlow,
    task::Poll,
    time::Duration,
};
use ts6_peer_proof::{ActiveSetup, DisposableClientEk, Error, IdentityLevelWork, UdpClientEk};
use ts6_session::{
    ports::Clock,
    transport::{
        init1::{
            udp::{AuthorizedOpening, LoopbackAuthorization, UdpIssuedResponse, UdpOpening},
            ClientBuild,
        },
        resolver::{Answer, DnsError, PlatformDns, Query, Resolver},
        Attempt, Failure, SETUP_TIMEOUT_MS,
    },
};

/// Local policy and independently obtained public inputs. Both callbacks must
/// be bounded and synchronous. Approve the exact preview, build, step 4,
/// replays and ACKs together by returning a fresh nonce, or return None.
/// Sample the live scope and Unix seconds each time. None withdraws consent.
pub struct Config<'a, B = &'a ClientBuild<'a>> {
    pub endpoint: SocketAddr,
    pub build: B,
    pub inputs: Inputs<'a>,
    pub acks: AckConfig,
    pub approve: &'a dyn Fn(Attempt, SocketAddr) -> Option<[u8; 4]>,
    pub active: &'a dyn Fn() -> Option<ActiveSetup>,
}

// Direct acquisition enters at Opening after consuming the preview.
type RunningConfig<'a> = Config<'a, Option<&'a ClientBuild<'a>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Resolve,
    Approve,
    Bind,
    Opening,
    Step4,
    IdentityLevel,
    Agreement,
    InspectProof,
    ConfirmKey,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Cause {
    Cancelled,
    ApprovalDenied,
    Transport(Failure),
    Proof(Error),
}

impl From<Failure> for Cause {
    fn from(failure: Failure) -> Self {
        Self::Transport(failure)
    }
}

impl From<Error> for Cause {
    fn from(error: Error) -> Self {
        match error {
            Error::Init1(failure) => Self::Transport(failure),
            other => Self::Proof(other),
        }
    }
}

/// Only fixed categories. No endpoint, attempt, key, payload or OS message.
#[derive(Debug, PartialEq, Eq)]
pub struct FlowError {
    pub stage: Stage,
    pub cause: Cause,
}

impl FlowError {
    pub fn recoverable(&self) -> bool {
        matches!(
            self.cause,
            Cause::Transport(Failure::Lost | Failure::Timeout)
        )
    }
}

struct NoDns;

impl PlatformDns for NoDns {
    type Handle = ();
    fn start(&mut self, _: &Query) -> Result<(), DnsError> {
        Err(DnsError)
    }
    fn poll(&mut self, _: &mut ()) -> Poll<(Query, Answer)> {
        Poll::Pending
    }
    fn draw(&mut self, _: u32) -> u32 {
        0
    }
}

type Sample<'a> = &'a dyn Fn() -> Option<ActiveSetup>;

enum State<'a, C> {
    Resolve,
    Approve(Resolver<NoDns, C>),
    Bind(AuthorizedOpening<C>),
    Opening(UdpOpening<C>),
    Step4(Box<UdpClientEk<C>>),
    IdentityLevel(Box<(UdpIssuedResponse<C>, IdentityLevelWork)>),
    Agreement(Box<(Probe<'a, C, Sample<'a>>, DisposableClientEk)>),
    InspectProof(Box<(Handoff<'a, C>, DisposableClientEk)>),
    Cancelled(Stage),
    Finished(Stage, bool),
}

/// One owner per setup. All clock clones must share a monotonic time base.
/// Dropping the current state releases its socket and disposable key together.
/// No background worker, timer, external socket handle or implicit reconnect.
pub struct Flow<'a, C> {
    config: RunningConfig<'a>,
    attempt: Attempt,
    clock: C,
    deadline_ms: u64,
    identity_level: u8,
    state: State<'a, C>,
}

impl<'a, C: Clock + Clone + 'a> Flow<'a, C> {
    /// Start with an unused attempt. The budget includes preview and approval.
    pub fn new(config: Config<'a>, attempt: Attempt, clock: C, timeout_ms: u64) -> Self {
        let deadline_ms = clock
            .now_ms()
            .saturating_add(timeout_ms.min(SETUP_TIMEOUT_MS));
        Self {
            config: Config {
                endpoint: config.endpoint,
                build: Some(config.build),
                inputs: config.inputs,
                acks: config.acks,
                approve: config.approve,
                active: config.active,
            },
            attempt,
            clock,
            deadline_ms,
            identity_level: 0,
            state: State::Resolve,
        }
    }

    pub fn stage(&self) -> Stage {
        match self.state {
            State::Resolve => Stage::Resolve,
            State::Approve(_) => Stage::Approve,
            State::Bind(_) => Stage::Bind,
            State::Opening(_) => Stage::Opening,
            State::Step4(_) => Stage::Step4,
            State::IdentityLevel(_) => Stage::IdentityLevel,
            State::Agreement(_) => Stage::Agreement,
            State::InspectProof(_) => Stage::InspectProof,
            State::Cancelled(stage) | State::Finished(stage, _) => stage,
        }
    }

    /// Available after bind and before the challenge. A local fixture can
    /// restrict replies to this socket before polling the first send.
    pub fn opening_addr(&self) -> Result<SocketAddr, Failure> {
        match &self.state {
            State::Opening(opening) => opening.local_addr(),
            _ => Err(Failure::InvalidState),
        }
    }

    /// Schedule another turn after Pending, waking immediately for cancellation.
    pub fn poll_after(&self) -> Duration {
        Duration::from_millis(self.deadline_ms.saturating_sub(self.clock.now_ms()).min(2))
    }

    /// Close immediately. Further polls cannot send or hand off a result.
    pub fn cancel(&mut self) {
        self.state = State::Cancelled(self.stage());
    }

    /// Only an observed timeout or socket loss can start a fresh preview.
    /// Activate the returned attempt before polling. Never wrap or reuse an epoch.
    pub fn retry(&mut self, timeout_ms: u64) -> Option<Attempt> {
        if !matches!(self.state, State::Finished(_, true)) {
            return None;
        }
        self.attempt.epoch = self.attempt.epoch.checked_add(1)?;
        self.deadline_ms = self
            .clock
            .now_ms()
            .saturating_add(timeout_ms.min(SETUP_TIMEOUT_MS));
        self.state = State::Resolve;
        Some(self.attempt)
    }

    /// Advance at most one stage. Ready is terminal. Ok means only that a
    /// disposable proof passed local inspection. Trust remains unconfirmed.
    pub fn poll(&mut self) -> Poll<Result<(), FlowError>> {
        self.poll_with(|handoff, key, _| handoff.inspect_proof(key).map_err(Into::into))
    }

    /// Carry the original socket into an unsent, unconfirmed exchange.
    /// Preparing the packet grants no permission to send it. A caller that
    /// only approved the opening must drop the result or use [Self::poll].
    pub fn poll_staged(&mut self) -> Poll<Result<ProofWait<'a, C>, FlowError>> {
        self.poll_with(ProofWait::stage)
    }

    fn poll_with<T>(
        &mut self,
        finish: impl FnOnce(Handoff<'a, C>, DisposableClientEk, &RunningConfig<'a>) -> Result<T, Cause>,
    ) -> Poll<Result<T, FlowError>> {
        let stage = self.stage();
        match self.state {
            State::Cancelled(_) => {
                return Poll::Ready(Err(FlowError {
                    stage,
                    cause: Cause::Cancelled,
                }))
            }
            State::Finished(..) => {
                return Poll::Ready(Err(FlowError {
                    stage,
                    cause: Failure::InvalidState.into(),
                }))
            }
            _ => {}
        }

        // Take ownership once. Only a live Pending turn may reinstall state.
        let state = std::mem::replace(&mut self.state, State::Finished(stage, false));
        let result = self.check_live().and_then(|_| {
            let result = match state {
                State::InspectProof(pair) => {
                    finish(pair.0, pair.1, &self.config).map(ControlFlow::Break)
                }
                state => self.advance(state).map(ControlFlow::Continue),
            };
            // Withdrawal also wins when the operation itself timed out.
            // Never turn a terminal protocol or policy error into a retry.
            match result {
                Ok(next) => self.check_live().map(|_| next),
                Err(error) => self.check_scope().and(Err(error)),
            }
        });
        match result {
            Ok(ControlFlow::Continue(next)) => {
                self.state = next;
                Poll::Pending
            }
            Ok(ControlFlow::Break(ready)) => Poll::Ready(Ok(ready)),
            Err(cause) => {
                let error = FlowError { stage, cause };
                self.state = State::Finished(stage, error.recoverable());
                Poll::Ready(Err(error))
            }
        }
    }

    fn check_live(&self) -> Result<u64, Cause> {
        let unix = self.check_scope()?;
        if self.clock.now_ms() >= self.deadline_ms {
            // Sample the clock after activation, even on the final success
            // path. A simultaneous withdrawal still outranks a timeout.
            self.check_scope()?;
            return Err(Failure::Timeout.into());
        }
        Ok(unix)
    }

    fn check_scope(&self) -> Result<u64, Cause> {
        let current = (self.config.active)().ok_or(Cause::Cancelled)?;
        let unix = current.unix_seconds;
        let scope = Scope {
            attempt: self.attempt,
            endpoint: self.config.endpoint,
        };
        scope.check(Some(current))?;
        Ok(unix)
    }

    fn advance(&self, state: State<'a, C>) -> Result<State<'a, C>, Cause> {
        let attempt = self.attempt;
        let endpoint = self.config.endpoint;
        let next = match state {
            State::Resolve => {
                if endpoint.ip() != Ipv4Addr::LOCALHOST || endpoint.port() == 0 {
                    return Err(Failure::Endpoint.into());
                }
                if self.config.inputs.pin.is_empty() {
                    return Err(Error::MissingPin.into());
                }
                let mut resolver = Resolver::new(
                    attempt.server,
                    &endpoint.to_string(),
                    NoDns,
                    self.clock.clone(),
                    SETUP_TIMEOUT_MS,
                )?;
                let mut lookup = resolver.resolve(attempt, self.deadline_ms)?;
                // Numeric literals always complete in the first resolver turn.
                let Poll::Ready(preview) = resolver.poll_resolution(&mut lookup) else {
                    return Err(Failure::Resolution.into());
                };
                if preview? != (attempt, endpoint) {
                    return Err(Failure::Endpoint.into());
                }
                State::Approve(resolver)
            }
            State::Approve(mut resolver) => {
                let nonce =
                    (self.config.approve)(attempt, endpoint).ok_or(Cause::ApprovalDenied)?;
                let now = u32::try_from(self.check_live()?).map_err(|_| Failure::InvalidState)?;
                let build = self.config.build.ok_or(Failure::InvalidState)?;
                State::Bind(LoopbackAuthorization::for_build(build).begin(
                    &mut resolver,
                    attempt,
                    endpoint,
                    now,
                    nonce,
                )?)
            }
            State::Bind(approved) => State::Opening(UdpOpening::bind(approved)?),
            State::Opening(mut opening) => match opening.poll(attempt, endpoint) {
                Poll::Pending => State::Opening(opening),
                Poll::Ready(challenge) => {
                    State::Step4(Box::new(UdpClientEk::new(challenge?.into_step4())))
                }
            },
            State::Step4(mut step) => match step.poll(attempt, endpoint, 8) {
                Poll::Pending => State::Step4(step),
                Poll::Ready(issued) => {
                    let (issued, key) = issued?;
                    let work = key.begin_identity_level(self.identity_level)?;
                    State::IdentityLevel(Box::new((issued, work)))
                }
            },
            State::IdentityLevel(mut pair) => {
                match pair.1.poll(attempt, endpoint, &pair.0.origin()?) {
                    Poll::Pending => State::IdentityLevel(pair),
                    Poll::Ready(key) => {
                        let key = key?;
                        let probe = Probe::with_acks(
                            pair.0,
                            self.config.inputs,
                            self.config.acks,
                            self.config.active,
                        )?;
                        State::Agreement(Box::new((probe, key)))
                    }
                }
            }
            State::Agreement(mut pair) => match pair.0.poll() {
                Poll::Pending => State::Agreement(pair),
                Poll::Ready(handoff) => State::InspectProof(Box::new((handoff?, pair.1))),
            },
            State::InspectProof(_) | State::Cancelled(_) | State::Finished(..) => {
                return Err(Failure::InvalidState.into())
            }
        };
        Ok(next)
    }
}
