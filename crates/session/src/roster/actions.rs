//! Member actions for one admitted session. The session owner serializes this
//! module with the live Control and Roster and drives `Actions::tick` after
//! Control updates and at deadlines. Use one action owner and roster per context.
//!
//! An acknowledgement reports command acceptance. Placement, membership and
//! talk status advance only through authoritative Control and Roster events.
//! This slice defines an injected port. Wire mapping, stable-ID resolution,
//! permission collection and live TS3/TS6 verification belong to the adapter.
//! Only visible members and synchronized destination rooms are targetable.
//! Scope changes require a fresh selection and, when applicable, a new prompt.

use super::{MemberId, Roster, Stamp};
use crate::control::{Capability, Context, Control, Evidence, Outcome as ControlOutcome, Phase};
use crate::ports::{AudioSource, Clock, Transport};
use crate::{ChannelId, RequestId};
use std::fmt;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(test)]
mod tests;

pub use crate::control::ACK_TIMEOUT_MS;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Request talk power for the local member in the confirmed current room.
    RequestTalkPower,
    /// Grant talk power to another member in the confirmed current room.
    GrantTalkPower,
    /// Revoke talk power from another member in the confirmed current room.
    RevokeTalkPower,
    /// Move another visible member to a known room. Password handling is outside this port.
    Move { destination: ChannelId },
    /// Kick the selected member from the server.
    RemoveFromServer,
}

impl Action {
    pub fn requires_confirmation(self) -> bool {
        matches!(
            self,
            Self::RevokeTalkPower | Self::Move { .. } | Self::RemoveFromServer
        )
    }
}

/// Capture the stamp and channel from the roster view that presented the action.
/// Delayed intents must retain their original selection.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub stamp: Stamp,
    pub member: MemberId,
    pub channel: ChannelId,
    pub action: Action,
}

/// Permission scope includes the moderator, target, source placement and exact
/// operation, including the destination of a move.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Scope {
    pub selection: Selection,
    pub actor: MemberId,
    pub actor_channel: ChannelId,
}

pub struct PermissionEvidence {
    pub scope: Scope,
    pub capability: Capability,
    /// Use a fresh generation when authority changes or evidence is reestablished.
    pub generation: NonZeroU64,
}

/// Present this exact scope and consume the prompt only on explicit approval.
/// Any changed Control cursor, roster sequence or permission generation
/// requires a new prompt, even when the member is still in the same channel.
pub struct Confirmation {
    scope: Scope,
    permission_generation: NonZeroU64,
    owner: u64,
    request: RequestId,
}

impl Confirmation {
    pub fn scope(&self) -> Scope {
        self.scope
    }
}

/// Echo the original ID for completion. Its owner disambiguates callbacks
/// even if the same Control context is paired with a replacement action owner.
/// The original permission key travels with the ID so a late denial can
/// invalidate evidence after the receipt has been dismissed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ReceiptId {
    owner: u64,
    request: RequestId,
    scope: Scope,
    permission_generation: NonZeroU64,
}

impl ReceiptId {
    pub fn request(self) -> RequestId {
        self.request
    }
}

impl fmt::Debug for ReceiptId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ReceiptId(<redacted>)")
    }
}

/// Dispatch data issued after checking the live roster and permission evidence.
pub struct Command {
    id: ReceiptId,
}

impl Command {
    pub fn id(&self) -> ReceiptId {
        self.id
    }

    pub fn scope(&self) -> Scope {
        self.id.scope
    }

    pub fn permission_generation(&self) -> NonZeroU64 {
        self.id.permission_generation
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DispatchError;

/// Trusted adapter boundary. Calls must be bounded and serialized with session
/// observations. Adapters must preserve the original context, roster stamp
/// and stable peer identity when resolving the server target.
pub trait Port {
    /// Return current server evidence for the exact scope. Return None when
    /// evidence is unavailable, expired or invalidated, including on loss
    /// of the permission stream. Preserve the evidence's original scope and
    /// generation. General voice capability does not authorize moderation.
    fn permission(&self, scope: Scope) -> Option<PermissionEvidence>;

    /// Recheck the original scope and permission generation at dispatch. Make
    /// at most one attempt and never defer a write past its validated scope.
    /// An error may follow a partial dispatch, so the result is uncertain.
    fn dispatch(&mut self, command: Command) -> Result<(), DispatchError>;

    /// Invalidate current evidence only if both its scope and generation match.
    /// This may arrive after command correlation has been released.
    fn invalidate_permission(&mut self, scope: Scope, generation: NonZeroU64);

    /// Release local command correlation. Remote rollback is unverified.
    fn retire(&mut self, id: ReceiptId, outcome: Outcome);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denial {
    PermissionMissing,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Acknowledgement {
    Accepted,
    Denied(Denial),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    /// The server acknowledged the command. Its effect is observed separately.
    Accepted,
    Denied(Denial),
    Uncertain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub id: ReceiptId,
    pub outcome: Outcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Stale,
    Duplicate,
    Busy,
    NotReady,
    Closed,
    Resync,
    WrongTarget,
    PermissionUnknown,
    PermissionDenied,
    ConfirmationRequired,
    ConfirmationNotRequired,
}

/// One in-flight command or retained terminal receipt. Request IDs increase
/// within this owner. A scoped submission consumes its new request ID before
/// checking capacity or permission. There is no write queue or replay.
pub struct Actions<P: Port, C: Clock> {
    context: Context,
    owner: u64,
    port: P,
    clock: C,
    last_request: u64,
    receipt: Option<Receipt>,
    deadline: u64,
}

impl<P: Port, C: Clock> Actions<P, C> {
    pub fn new<T: Transport, A: AudioSource, K: Clock>(
        control: &Control<T, A, K>,
        port: P,
        clock: C,
    ) -> Result<Self, Error> {
        static LAST_OWNER: AtomicU64 = AtomicU64::new(0);
        let owner = LAST_OWNER
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
                last.checked_add(1)
            })
            .map_err(|_| Error::Busy)?
            + 1;
        Ok(Self {
            context: control.snapshot().context,
            owner,
            port,
            clock,
            last_request: 0,
            receipt: None,
            deadline: 0,
        })
    }

    pub fn prepare_confirmation<T: Transport, A: AudioSource, K: Clock>(
        &mut self,
        control: &Control<T, A, K>,
        roster: &mut Roster,
        request: RequestId,
        selection: Selection,
    ) -> Result<Confirmation, Error> {
        self.tick(control);
        if !selection.action.requires_confirmation() {
            return Err(Error::ConfirmationNotRequired);
        }
        self.check_request(control.snapshot().context, selection, request)?;
        self.check_capacity()?;
        let scope = Self::live_scope(control, roster, selection)?;
        let permission_generation = self.permission(scope)?;
        Ok(Confirmation {
            scope,
            permission_generation,
            owner: self.owner,
            request,
        })
    }

    pub fn submit<T: Transport, A: AudioSource, K: Clock>(
        &mut self,
        control: &Control<T, A, K>,
        roster: &mut Roster,
        request: RequestId,
        selection: Selection,
    ) -> Result<ReceiptId, Error> {
        self.dispatch(control, roster, request, selection, None)
    }

    pub fn confirm<T: Transport, A: AudioSource, K: Clock>(
        &mut self,
        control: &Control<T, A, K>,
        roster: &mut Roster,
        confirmation: Confirmation,
    ) -> Result<ReceiptId, Error> {
        if confirmation.owner != self.owner {
            return Err(Error::Stale);
        }
        self.dispatch(
            control,
            roster,
            confirmation.request,
            confirmation.scope.selection,
            Some(confirmation),
        )
    }

    fn dispatch<T: Transport, A: AudioSource, K: Clock>(
        &mut self,
        control: &Control<T, A, K>,
        roster: &mut Roster,
        request: RequestId,
        selection: Selection,
        confirmation: Option<Confirmation>,
    ) -> Result<ReceiptId, Error> {
        self.tick(control);
        if selection.action.requires_confirmation() && confirmation.is_none() {
            return Err(Error::ConfirmationRequired);
        }
        self.check_request(control.snapshot().context, selection, request)?;
        self.last_request = request.get();
        self.check_capacity()?;
        let scope = Self::live_scope(control, roster, selection)?;
        let permission_generation = self.permission(scope)?;
        if confirmation.is_some_and(|prompt| {
            prompt.scope != scope || prompt.permission_generation != permission_generation
        }) {
            return Err(Error::Stale);
        }

        let deadline = self
            .clock
            .now_ms()
            .checked_add(ACK_TIMEOUT_MS)
            .ok_or(Error::Busy)?;
        let id = ReceiptId {
            owner: self.owner,
            request,
            scope,
            permission_generation,
        };
        self.receipt = Some(Receipt {
            id,
            outcome: Outcome::Pending,
        });
        self.deadline = deadline;
        if self.port.dispatch(Command { id }).is_err() {
            self.finish(Outcome::Uncertain);
        }
        Ok(id)
    }

    fn check_request(
        &self,
        context: Context,
        selection: Selection,
        request: RequestId,
    ) -> Result<(), Error> {
        if context != self.context || selection.stamp.cursor.context != self.context {
            return Err(Error::Stale);
        }
        if request.get() <= self.last_request {
            return Err(Error::Duplicate);
        }
        Ok(())
    }

    fn check_capacity(&self) -> Result<(), Error> {
        if self.receipt.is_some() {
            return Err(Error::Busy);
        }
        Ok(())
    }

    fn live_scope<T: Transport, A: AudioSource, K: Clock>(
        control: &Control<T, A, K>,
        roster: &mut Roster,
        selection: Selection,
    ) -> Result<Scope, Error> {
        let state = control.snapshot();
        match state.view.phase {
            Phase::Closed => return Err(Error::Closed),
            Phase::Reconnecting => return Err(Error::NotReady),
            Phase::Ready => {}
        }
        if state
            .view
            .movement
            .is_some_and(|move_receipt| move_receipt.outcome == ControlOutcome::Pending)
        {
            return Err(Error::NotReady);
        }
        let view = roster.snapshot(control).map_err(|error| match error {
            super::Error::Stale => Error::Stale,
            _ => Error::Resync,
        })?;
        let members = view.membership.ok_or(Error::Resync)?;
        if view.cursor != selection.stamp.cursor
            || members.sequence != selection.stamp.sequence.get()
        {
            return Err(Error::Stale);
        }
        let member = members
            .members
            .get(&selection.member)
            .ok_or(Error::WrongTarget)?;
        if member.channel != selection.channel {
            return Err(Error::WrongTarget);
        }
        let local = member.id == members.local;
        let valid = match selection.action {
            Action::RequestTalkPower => local,
            Action::GrantTalkPower | Action::RevokeTalkPower => {
                !local && member.channel == view.channel
            }
            Action::Move { destination } => {
                let rooms = view.rooms.ok_or(Error::Resync)?;
                !local
                    && destination != member.channel
                    && rooms.iter().any(|room| room.id == destination)
            }
            Action::RemoveFromServer => !local,
        };
        if !valid {
            return Err(Error::WrongTarget);
        }
        Ok(Scope {
            selection,
            actor: members.local,
            actor_channel: view.channel,
        })
    }

    fn permission(&self, scope: Scope) -> Result<NonZeroU64, Error> {
        let evidence = self
            .port
            .permission(scope)
            .ok_or(Error::PermissionUnknown)?;
        if evidence.scope != scope {
            return Err(Error::PermissionUnknown);
        }
        match evidence.capability {
            Capability::Available(Evidence::ServerPermissions) => Ok(evidence.generation),
            Capability::Denied(..) => Err(Error::PermissionDenied),
            _ => Err(Error::PermissionUnknown),
        }
    }

    pub fn tick<T: Transport, A: AudioSource, K: Clock>(&mut self, control: &Control<T, A, K>) {
        let state = control.snapshot();
        if state.context != self.context
            || state.view.phase != Phase::Ready
            || self.clock.now_ms() >= self.deadline
        {
            self.finish(Outcome::Uncertain);
        }
    }

    pub fn receipt<T: Transport, A: AudioSource, K: Clock>(
        &mut self,
        control: &Control<T, A, K>,
    ) -> Option<Receipt> {
        self.tick(control);
        self.receipt
    }

    /// Apply the callback's original ID. A late or unmatched callback cannot
    /// change a receipt. A permission denial from this live owner and context
    /// can still invalidate the original scope and generation.
    pub fn acknowledge<T: Transport, A: AudioSource, K: Clock>(
        &mut self,
        control: &Control<T, A, K>,
        id: ReceiptId,
        acknowledgement: Acknowledgement,
    ) -> Result<(), Error> {
        self.tick(control);
        let state = control.snapshot();
        if acknowledgement == Acknowledgement::Denied(Denial::PermissionMissing)
            && id.owner == self.owner
            && id.scope.selection.stamp.cursor.context == state.context
            && state.view.phase == Phase::Ready
        {
            self.port
                .invalidate_permission(id.scope, id.permission_generation);
        }
        if self.receipt
            != Some(Receipt {
                id,
                outcome: Outcome::Pending,
            })
        {
            return Err(Error::Stale);
        }
        let outcome = match acknowledgement {
            Acknowledgement::Accepted => Outcome::Accepted,
            Acknowledgement::Denied(reason) => Outcome::Denied(reason),
        };
        self.finish(outcome);
        Ok(())
    }

    pub fn dismiss(&mut self, id: ReceiptId) -> Result<(), Error> {
        let receipt = self
            .receipt
            .filter(|receipt| receipt.id == id)
            .ok_or(Error::Stale)?;
        if receipt.outcome == Outcome::Pending {
            return Err(Error::Busy);
        }
        self.receipt = None;
        Ok(())
    }

    fn finish(&mut self, outcome: Outcome) {
        if let Some(receipt) = self
            .receipt
            .as_mut()
            .filter(|receipt| receipt.outcome == Outcome::Pending)
        {
            receipt.outcome = outcome;
            self.port.retire(receipt.id, outcome);
        }
    }
}

impl<P: Port, C: Clock> Drop for Actions<P, C> {
    fn drop(&mut self) {
        self.finish(Outcome::Uncertain);
    }
}
