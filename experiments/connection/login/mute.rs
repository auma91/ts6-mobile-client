//! One initial post-welcome self update before handing the same port to chat.
//! This observes an authenticated setting. It cannot prove muted entry.
use super::{established, Continuation, Port, Submission};
use std::{num::NonZeroU64, time::Duration};
use ts6_session::{
    control::Snapshot,
    transport::{
        welcome::mute::{self, SelfMute, Status},
        Failure,
    },
};

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Closed,
    Withdrawn,
    Unsettled,
    Sequence,
    UnexpectedCommand,
    Transport(established::Error),
    Mute(mute::Error),
}

pub enum Step {
    IdleUntil(Duration),
    BlockedUntil(Duration),
    Progress,
    Update(Status),
}

type Active<P> = (Continuation<P>, SelfMute);

/// One strictly ordered exchange on a quiet connection. Drop to cancel.
/// Read the current Control snapshot and authorization synchronously before
/// and after each turn. The port must also enforce authorization at I/O.
pub struct Pending<P, F> {
    active: Option<Active<P>>,
    current: F,
}

fn check<P, F: FnMut() -> Option<Snapshot>>(
    (owner, mute): &Active<P>,
    current: &mut F,
) -> Result<Snapshot, Error> {
    let snapshot = current().ok_or(Error::Withdrawn)?;
    let status = mute.status(owner.token, snapshot).map_err(Error::Mute)?;
    if !status.local_mic_closed {
        return Err(Error::Withdrawn);
    }
    Ok(snapshot)
}

impl<P: Port, F: FnMut() -> Option<Snapshot>> Pending<P, F> {
    /// Supply the exact admitted continuation and the one-use slot from its
    /// Driver. No prior unobserved commands or pending login bytes.
    pub fn begin(owner: Continuation<P>, mute: SelfMute, mut current: F) -> Result<Self, Error> {
        if !mute.belongs_to(&owner.welcome) {
            return Err(Error::Unsettled);
        }
        let mut active = (owner, mute);
        let snapshot = check(&active, &mut current)?;
        let (owner, mute) = &mut active;
        if !owner
            .transport
            .at_boundary(owner.binding)
            .map_err(Error::Transport)?
            || owner.transport.command_order_uncertain()
            || mute.last_sequence().map(NonZeroU64::get) != Some(owner.last_sequence)
        {
            return Err(Error::Unsettled);
        }
        mute.submit(owner.token, snapshot, |bytes| {
            match owner.transport.submit(owner.binding, bytes) {
                Ok(Submission::Queued) => Ok(()),
                _ => Err(Failure::Lost),
            }
        })
        .map_err(Error::Mute)?;
        check(&active, &mut current)?;
        Ok(Self {
            active: Some(active),
            current,
        })
    }

    /// Supply the next original command sequence. Only Update consumes it.
    /// Unknown commands could revoke placement. Stop instead of hiding them.
    pub fn step(&mut self, next: NonZeroU64) -> Result<Step, Error> {
        use established::Step as Wire;
        let mut active = self.active.take().ok_or(Error::Closed)?;
        let snapshot = check(&active, &mut self.current)?;
        let (owner, mute) = &mut active;
        if owner.last_sequence.checked_add(1) != Some(next.get()) {
            return Err(Error::Sequence);
        }
        let step = owner
            .transport
            .step_request(owner.binding)
            .map_err(Error::Transport)?;
        if owner.transport.command_order_uncertain() {
            return Err(Error::Sequence);
        }
        let result = match step {
            Wire::IdleUntil(t) => Step::IdleUntil(t),
            Wire::BlockedUntil(t) => Step::BlockedUntil(t),
            Wire::Progress | Wire::Receipt { .. } => Step::Progress,
            Wire::Command(command) => {
                let bytes = command.as_bytes();
                if !bytes.starts_with(b"notifyclientupdated ") {
                    return Err(Error::UnexpectedCommand);
                }
                mute.receive(owner.token, snapshot.context, next, bytes)
                    .map_err(Error::Mute)?;
                owner.last_sequence = next.get();
                // Even a settings update can contain a changed nickname.
                owner.welcome.invalidate_member_view(owner.token);
                Step::Update(mute.status(owner.token, snapshot).map_err(Error::Mute)?)
            }
        };
        check(&active, &mut self.current)?;
        self.active = Some(active);
        Ok(result)
    }

    /// Return only after a positive self observation and transport settlement.
    /// Caller must still drain input and revalidate placement before further use.
    pub fn finish(mut self) -> Result<(Continuation<P>, SelfMute), Error> {
        let mut active = self.active.take().ok_or(Error::Closed)?;
        let owner = &mut active.0;
        if !owner
            .transport
            .at_boundary(owner.binding)
            .map_err(Error::Transport)?
        {
            return Err(Error::Unsettled);
        }
        let snapshot = check(&active, &mut self.current)?;
        let status = active
            .1
            .status(active.0.token, snapshot)
            .map_err(Error::Mute)?;
        if !status.observed.is_some_and(|obs| obs.muted) {
            return Err(Error::Unsettled);
        }
        Ok(active)
    }
}
