//! Nonshipping backend transition after independent peer and identity verification.
//! There is no path here from opening agreement or disposable proof inspection.

pub mod credential;
pub mod mute;
pub mod progress;
pub mod start;
pub mod udp;
pub mod visible;

use std::{cell::RefCell, num::NonZeroU64, time::Duration};
use ts6_command_frames::established::{self, Binding, Established, Port, Submission};
use ts6_session::{
    control::Context,
    transport::{
        client_init::{self, ClientInput, SetupBinding},
        init1::ClientBuild,
        welcome::{self, members, Welcome},
        Authentication, Frame, PeerFingerprint, SetupToken,
    },
};

/// Re-read from the authenticated connection, never reconstructed from the
/// login arguments. The session ID belongs to the transport. The token must
/// identify the completed identity exchange on that exact port and peer.
#[derive(Clone, Copy)]
pub struct Current {
    pub binding: Binding,
    pub context: Context,
    pub token: SetupToken,
    pub fingerprint: PeerFingerprint,
    pub now: Duration,
}

/// The original owner, binding and absolute setup cutoff on the port's clock.
/// The port must enforce the same scope, consent and setup deadline in
/// sample() even within an I/O turn. A completed write cannot be revoked.
/// Supply a clean receive path and never reuse a session/epoch pair.
pub struct Session<P> {
    pub transport: Established<P>,
    pub binding: Binding,
    pub setup: SetupBinding,
    pub deadline: Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Closed,
    Cancelled,
    Stale,
    Expired,
    ClockReversed,
    Encode(client_init::Error),
    Transport(established::Error),
    Submission(Submission),
    PrematureWelcome,
    ServerError,
    Sequence,
    Welcome(welcome::Error),
    Members(members::Error),
    TreeIncomplete,
    InputPending,
}

pub enum Step {
    IdleUntil(Duration),
    BlockedUntil(Duration),
    /// Includes transport receipts. No command sequence was consumed.
    Progress,
    /// A complete command consumed its sequence without producing a frame.
    Collecting,
    Frame(Frame),
    /// Route outside Welcome with the original setup metadata. This does not
    /// grant chat access or permit restamping as an admitted notification.
    Text {
        token: SetupToken,
        context: Context,
        sequence: NonZeroU64,
        command: ts6_command_frames::Plaintext,
    },
}

struct Guard<A> {
    expected: Current,
    deadline: Duration,
    current: A,
}

impl<A: FnMut() -> Option<Current>> Guard<A> {
    fn new(
        setup: &SetupBinding,
        auth: &Authentication,
        binding: Binding,
        deadline: Duration,
        current: A,
    ) -> Result<Self, Error> {
        if binding.epoch != auth.context().epoch.get()
            || setup.context() != auth.context()
            || !setup.matches(auth.token())
            || !setup.matches_endpoint(binding.peer)
        {
            return Err(Error::Stale);
        }
        let mut guard = Self {
            expected: Current {
                binding,
                context: auth.context(),
                token: auth.token(),
                fingerprint: setup.fingerprint(),
                now: Duration::ZERO,
            },
            deadline,
            current,
        };
        guard.check()?;
        Ok(guard)
    }

    fn check(&mut self) -> Result<(), Error> {
        self.refresh()?;
        if self.expected.now >= self.deadline {
            return Err(Error::Expired);
        }
        Ok(())
    }

    fn refresh(&mut self) -> Result<(), Error> {
        let live = (self.current)().ok_or(Error::Cancelled)?;
        let expected = &mut self.expected;
        if live.token != expected.token
            || live.context != expected.context
            || live.fingerprint != expected.fingerprint
            || live.binding != expected.binding
        {
            return Err(Error::Stale);
        }
        if live.now < expected.now {
            return Err(Error::ClockReversed);
        }
        *expected = live;
        Ok(())
    }
}

/// Keep the decoder alive through Driver admission and membership publication.
/// Invalidate its member view at origin on any intervening gap or change.
/// For channel text, drain through [Login::step] until [Login::settled]
/// before finishing. Transfer only after independent Driver admission.
pub struct Continuation<P> {
    transport: Established<P>,
    binding: Binding,
    token: SetupToken,
    welcome: Welcome,
    last_sequence: u64,
}

impl<P> Continuation<P> {
    pub fn last_sequence(&self) -> u64 {
        self.last_sequence
    }

    pub fn invalidate_member_view(&mut self, source: SetupToken) {
        self.welcome.invalidate_member_view(source);
    }

    pub(crate) fn into_channel_parts(
        self,
        setup: SetupToken,
        binding: Binding,
    ) -> Result<(Established<P>, Welcome, NonZeroU64), established::Error> {
        if self.token != setup || self.binding != binding {
            return Err(established::Error::Stale);
        }
        let sequence = NonZeroU64::new(self.last_sequence).ok_or(established::Error::Stale)?;
        Ok((self.transport, self.welcome, sequence))
    }
}

/// One serialized owner. Drop to cancel immediately, including between turns.
pub struct Login<P, A> {
    guard: Guard<A>,
    active: Option<Continuation<P>>,
    tree_complete: bool,
    pending_sequence: Option<NonZeroU64>,
}

impl<P: Port, A: FnMut() -> Option<Current>> Login<P, A> {
    /// Call inside Backend::authenticate after completing the identity exchange
    /// on this exact connection. Authorize the exact build and hardware ID.
    /// Sample the current setup before policy and keep checking that consent
    /// after approval. Return None on uncertainty, withdrawal or cancellation.
    /// All callbacks are bounded and synchronous.
    pub fn start<'a>(
        session: Session<P>,
        auth: &Authentication,
        build: &ClientBuild<'_>,
        hardware_id: &str,
        current: A,
        authorize: impl FnOnce(&SetupBinding, &ClientBuild<'_>, &str) -> bool,
        provide: impl FnOnce(&Authentication) -> Result<ClientInput<'a>, client_init::Error>,
    ) -> Result<Self, Error> {
        let Session {
            transport,
            binding,
            setup,
            deadline,
        } = session;
        let mut guard = Guard::new(&setup, auth, binding, deadline, current)?;

        // Both synchronous encode callbacks need the same exclusive owner.
        let owner = RefCell::new(transport);
        let mut denied = None;
        let mut submission = None;
        let sample = || {
            let result = match owner.borrow_mut().at_boundary(binding) {
                Ok(true) => guard.check(),
                Ok(false) => Err(Error::Submission(Submission::Busy)),
                Err(error) => Err(Error::Transport(error)),
            };
            match result {
                Ok(()) => Some(client_init::LiveSetup {
                    context: guard.expected.context,
                    token: guard.expected.token,
                    fingerprint: guard.expected.fingerprint,
                    endpoint: guard.expected.binding.peer,
                }),
                Err(error) => {
                    denied = Some(error);
                    None
                }
            }
        };
        let result = client_init::encode(
            auth,
            (setup, sample),
            build,
            hardware_id,
            authorize,
            provide,
            |command| {
                submission = Some(owner.borrow_mut().submit(binding, command.as_bytes()));
            },
        );
        if let Some(error) = denied {
            return Err(error);
        }
        result.map_err(Error::Encode)?;
        match submission.ok_or(Error::Closed)?.map_err(Error::Transport)? {
            Submission::Queued => {}
            other => return Err(Error::Submission(other)),
        }
        guard.check()?;
        Ok(Self {
            guard,
            active: Some(Continuation {
                transport: owner.into_inner(),
                binding,
                token: auth.token(),
                welcome: Welcome::with_members(auth.token()),
                last_sequence: 0,
            }),
            tree_complete: false,
            pending_sequence: None,
        })
    }

    /// One bounded transport turn, plus at most one final disconnect write
    /// on HostRequestedQuit. Supply the next original setup sequence.
    /// Advance it only on Collecting, Text or Frame. Every error retires this owner.
    /// Forward frames unchanged to Driver. After the tree, finish initial
    /// membership and drain setup receipts. Remote entries, departures and moves
    /// during the drain revoke even a completed member view.
    pub fn step(&mut self, sequence: NonZeroU64) -> Result<Step, Error> {
        let mut active = self.active.take().ok_or(Error::Closed)?;
        self.guard.check()?;
        if sequence.get() <= active.last_sequence
            || self.pending_sequence.is_some_and(|held| held != sequence)
        {
            return Err(Error::Sequence);
        }
        let step = active
            .transport
            .step_request(active.binding)
            .map_err(|error| match error {
                established::Error::PrematureResponse => Error::PrematureWelcome,
                other => Error::Transport(other),
            })?;
        self.pending_sequence = active.transport.input_pending().then_some(sequence);
        // An unexpected command ID cannot authenticate a change, but a
        // missing command could revoke even a completed membership view.
        if active.transport.command_order_uncertain() {
            active.welcome.invalidate_member_view(active.token);
        }
        let deadline = self.guard.deadline;
        let output = match step {
            established::Step::IdleUntil(at) => Step::IdleUntil(at.min(deadline)),
            established::Step::BlockedUntil(at) => Step::BlockedUntil(at.min(deadline)),
            established::Step::Progress | established::Step::Receipt { .. } => Step::Progress,
            established::Step::Command(command)
                if command.as_bytes().starts_with(b"notifytextmessage ") =>
            {
                active.last_sequence = sequence.get();
                Step::Text {
                    token: active.token,
                    context: self.guard.expected.context,
                    sequence,
                    command,
                }
            }
            established::Step::Command(command) => {
                // Never propagate a server-supplied message or interpret an
                // error notification as an admission, even with a zero code.
                let bytes = command.as_bytes();
                if bytes == b"error" || bytes.starts_with(b"error ") {
                    return Err(Error::ServerError);
                }
                active.last_sequence = sequence.get();
                let decoded = match active
                    .welcome
                    .receive_ordered(active.token, sequence, bytes)
                {
                    Ok(decoded) => decoded,
                    Err(welcome::Error::HostRequestedQuit) => {
                        // Preserve the terminal cause even when cleanup is
                        // withdrawn, blocked or fails. No admission was issued.
                        if self.guard.check().is_ok() {
                            let _ = active.transport.disconnect_once(active.binding, deadline);
                        }
                        return Err(Error::Welcome(welcome::Error::HostRequestedQuit));
                    }
                    Err(error) => return Err(Error::Welcome(error)),
                };
                match &decoded {
                    welcome::Step::Admitted(_) => {
                        self.guard.check()?;
                        let assigned = active
                            .welcome
                            .assigned_client_id(active.token)
                            .map_err(Error::Welcome)?;
                        active
                            .transport
                            .confirm_client_id(active.binding, assigned)
                            .map_err(Error::Transport)?;
                    }
                    welcome::Step::Complete(_) => self.tree_complete = true,
                    welcome::Step::Collecting => {}
                }
                match decoded.incoming() {
                    None => Step::Collecting,
                    Some(incoming) => Step::Frame(Frame {
                        context: self.guard.expected.context,
                        sequence: sequence.get(),
                        incoming,
                    }),
                }
            }
        };
        self.guard.check()?;
        self.active = Some(active);
        Ok(output)
    }

    /// Revoke optional evidence immediately on a gap or visibility change,
    /// including after completion. Stale registrations cannot revoke it.
    pub fn invalidate_member_view(&mut self, source: SetupToken) {
        if let Some(active) = &mut self.active {
            active.welcome.invalidate_member_view(source);
        }
    }

    /// Only for an independently attested visibility boundary on this setup.
    /// May precede or follow the tree. Incomplete evidence leaves tree admission
    /// available. Never call this based on timing, counts or channel completion.
    pub fn complete_member_view(
        &mut self,
        source: SetupToken,
        sequence: NonZeroU64,
    ) -> Result<members::Completed, Error> {
        let mut active = self.active.take().ok_or(Error::Closed)?;
        self.guard.check()?;
        let result = if source == active.token
            && (self.pending_sequence.is_some() || sequence.get() <= active.last_sequence)
        {
            // Do not consume the held command's sequence or publish a stale
            // snapshot. Allow the caller to drain it and retain the tree.
            active.welcome.invalidate_member_view(source);
            Err(members::Error::Incomplete)
        } else {
            active.welcome.complete_member_view(source, sequence)
        };
        if source == active.token && self.pending_sequence.is_none() {
            active.last_sequence = active.last_sequence.max(sequence.get());
        }
        self.guard.check()?;
        self.active = Some(active);
        result.map_err(Error::Members)
    }

    /// Drain any prefix or blocked ACK on its original sequence before transfer.
    pub fn input_pending(&self) -> bool {
        self.pending_sequence.is_some()
    }

    /// Check for a complete tree with all clientinit receipts and no held input.
    /// This checks framing state only. The port may still have queued datagrams.
    /// While false, keep driving `step` on the original sequence, routing any
    /// intervening commands normally. A transport receipt consumes no sequence.
    pub fn settled(&mut self) -> Result<bool, Error> {
        let mut active = self.active.take().ok_or(Error::Closed)?;
        self.guard.check()?;
        let settled = active
            .transport
            .at_boundary(active.binding)
            .map_err(Error::Transport)?;
        self.guard.check()?;
        self.active = Some(active);
        Ok(self.tree_complete && settled)
    }

    /// Display the joined room's observed entries without asserting a complete
    /// roster. Supply the authenticated local member and a bounded UID lookup
    /// scoped to this server. Discard the sample on a new input or setup loss.
    /// Unavailable evidence is distinct from an empty room.
    /// A possible command gap suppresses observations for the rest of this login.
    pub fn observed_occupants(
        &mut self,
        local: ts6_session::roster::MemberId,
        lookup: impl FnMut(&str) -> Option<ts6_session::roster::MemberId>,
    ) -> Result<Option<members::ObservedOccupants>, Error> {
        if !self.settled()? {
            return Ok(None);
        }
        let active = self.active.as_ref().ok_or(Error::Closed)?;
        let sequence = NonZeroU64::new(active.last_sequence).ok_or(Error::Sequence)?;
        let observed = active
            .welcome
            .observed_occupants(active.token, sequence, local, lookup);
        if !self.settled()? {
            return Ok(None);
        }
        Ok(observed)
    }

    /// Transfer after the tree even if no membership evidence is available.
    pub fn finish(mut self) -> Result<Continuation<P>, Error> {
        let mut active = self.active.take().ok_or(Error::Closed)?;
        self.guard.check()?;
        if active.transport.input_pending() {
            active.welcome.invalidate_member_view(active.token);
            return Err(Error::InputPending);
        }
        if !self.tree_complete {
            return Err(Error::TreeIncomplete);
        }
        Ok(active)
    }
}

#[cfg(test)]
mod tests;
