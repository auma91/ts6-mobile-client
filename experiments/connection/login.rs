//! Nonshipping backend transition after independent peer and identity verification.
//! There is no path here from opening agreement or disposable proof inspection.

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
    /// True only once this port has written the entire clientinit batch.
    /// Established drains reads first. Progress alone cannot attest a write.
    pub client_init_sent: bool,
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
}

pub enum Step {
    IdleUntil(Duration),
    BlockedUntil(Duration),
    /// Includes transport receipts. No command sequence was consumed.
    Progress,
    /// A complete command consumed its sequence without producing a frame.
    Collecting,
    Frame(Frame),
}

struct Guard<A> {
    expected: Current,
    deadline: Duration,
    current: A,
}

impl<A: FnMut() -> Option<Current>> Guard<A> {
    fn check(&mut self) -> Result<(), Error> {
        let live = (self.current)().ok_or(Error::Cancelled)?;
        let expected = &mut self.expected;
        if live.token != expected.token
            || live.context != expected.context
            || live.fingerprint != expected.fingerprint
            || live.binding != expected.binding
        {
            return Err(Error::Stale);
        }
        if expected.client_init_sent && !live.client_init_sent {
            return Err(Error::Stale);
        }
        if live.now < expected.now {
            return Err(Error::ClockReversed);
        }
        if live.now >= self.deadline {
            return Err(Error::Expired);
        }
        *expected = live;
        Ok(())
    }

    fn before_send(&mut self) -> Result<(), Error> {
        self.check()?;
        if self.expected.client_init_sent {
            return Err(Error::Stale);
        }
        Ok(())
    }
}

/// Keep the decoder alive through Driver admission and membership publication.
/// Invalidate its member view at origin on any intervening gap or change.
/// Continue on this same transport, including any outstanding retransmissions.
pub struct Continuation<P> {
    pub transport: Established<P>,
    pub binding: Binding,
    pub token: SetupToken,
    pub welcome: Welcome,
    pub last_sequence: u64,
}

/// One serialized owner. Drop to cancel immediately, including between turns.
pub struct Login<P, A> {
    guard: Guard<A>,
    active: Option<Continuation<P>>,
    tree_complete: bool,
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
        if binding.epoch != auth.context().epoch.get()
            || setup.context() != auth.context()
            || !setup.matches(auth.token())
        {
            return Err(Error::Stale);
        }
        let mut guard = Guard {
            expected: Current {
                binding,
                context: auth.context(),
                token: auth.token(),
                fingerprint: setup.fingerprint(),
                now: Duration::ZERO,
                client_init_sent: false,
            },
            deadline,
            current,
        };
        guard.before_send()?;

        // Both synchronous encode callbacks need the same exclusive owner.
        let owner = RefCell::new(transport);
        let mut denied = None;
        let mut submission = None;
        let result = client_init::encode(
            auth,
            setup,
            build,
            hardware_id,
            authorize,
            |auth| {
                let mut reject = |error| {
                    denied = Some(error);
                    client_init::Error::Unauthorized
                };
                // InvalidLength for an empty batch validates the actual owner
                // without I/O, sealing anything or consuming a position.
                match owner.borrow_mut().submit(binding, &[]) {
                    Ok(Submission::InvalidLength) => {}
                    Ok(other) => return Err(reject(Error::Submission(other))),
                    Err(error) => return Err(reject(Error::Transport(error))),
                }
                guard.before_send().map_err(&mut reject)?;
                let input = provide(auth);
                guard.before_send().map_err(reject)?;
                input
            },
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
        guard.before_send()?;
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
        })
    }

    /// One bounded transport turn. Supply the next original setup sequence.
    /// Advance it only on Collecting or Frame. Every error retires this owner.
    /// Forward frames unchanged to Driver. After the tree, continue here only
    /// for additional initial membership entries before their own boundary.
    pub fn step(&mut self, sequence: NonZeroU64) -> Result<Step, Error> {
        let mut active = self.active.take().ok_or(Error::Closed)?;
        self.guard.check()?;
        if sequence.get() <= active.last_sequence {
            return Err(Error::Sequence);
        }
        let step = active
            .transport
            .step(active.binding)
            .map_err(Error::Transport)?;
        let deadline = self.guard.deadline;
        let output = match step {
            established::Step::IdleUntil(at) => Step::IdleUntil(at.min(deadline)),
            established::Step::BlockedUntil(at) => Step::BlockedUntil(at.min(deadline)),
            established::Step::Progress | established::Step::Receipt { .. } => Step::Progress,
            established::Step::Command(command) => {
                if !self.guard.expected.client_init_sent {
                    return Err(Error::PrematureWelcome);
                }
                // Never propagate a server-supplied message or interpret an
                // error notification as an admission, even with a zero code.
                let bytes = command.as_bytes();
                if bytes == b"error" || bytes.starts_with(b"error ") {
                    return Err(Error::ServerError);
                }
                active.last_sequence = sequence.get();
                let decoded = active
                    .welcome
                    .receive_ordered(active.token, sequence, bytes)
                    .map_err(Error::Welcome)?;
                if matches!(decoded, welcome::Step::Complete(_)) {
                    self.tree_complete = true;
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
        let result = active.welcome.complete_member_view(source, sequence);
        if source == active.token {
            active.last_sequence = active.last_sequence.max(sequence.get());
        }
        self.guard.check()?;
        self.active = Some(active);
        result.map_err(Error::Members)
    }

    /// Transfer after the tree even if no membership evidence is available.
    pub fn finish(mut self) -> Result<Continuation<P>, Error> {
        let active = self.active.take().ok_or(Error::Closed)?;
        self.guard.check()?;
        if !self.tree_complete {
            return Err(Error::TreeIncomplete);
        }
        Ok(active)
    }
}

#[cfg(test)]
mod tests;
