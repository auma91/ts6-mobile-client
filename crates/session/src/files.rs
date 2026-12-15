//! Concurrent classic channel transfers over opaque handles and injected I/O.
//! Drive control events and deadlines through `Files` while it owns the session.
//! A positive control acknowledgement permits data I/O. Publication completes it.
//! On a control revision change or resync, read `Files::terminal_results` at the
//! current cursor. Acknowledge negotiation receipts and file results separately.

use crate::control::{
    self, Capability, Command, Context, Control, Cursor, Intent, Outcome, Phase, ReceiptId, Update,
};
use crate::ports::{AudioSource, Clock, KeyPort, Transport};
use crate::{ChannelId, RequestId};
use std::num::NonZeroU64 as Id;

#[cfg(test)]
mod tests;

pub const CHUNK_BYTES: usize = 16 * 1024;

pub use crate::control::Direction;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub direction: Direction,
    /// Remote object reference in the current channel.
    pub file: Id,
    /// Picker's opaque source (upload) or destination (download) handle.
    pub local: Id,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub context: Context,
    pub channel: ChannelId,
    pub selection: Selection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub permission: Capability,
    pub bytes: u64,
    pub max_bytes: u64,
    /// Available budget, including this transfer's own reservation. None is unknown.
    /// Use u64::MAX for a verified unlimited budget.
    pub quota: Option<u64>,
    /// Changes when the selected source or destination changes.
    pub revision: u64,
}

impl Access {
    fn check(self) -> Result<(), Error> {
        let error = match self.permission {
            Capability::Available(_) if self.bytes > self.max_bytes => Error::Size,
            Capability::Available(_) if self.quota.is_some_and(|quota| self.bytes <= quota) => {
                return Ok(())
            }
            Capability::Available(_) => Error::Quota,
            Capability::Unknown => control::Error::Unverified.into(),
            Capability::Denied(..) => control::Error::Denied.into(),
            Capability::Unsupported(..) => control::Error::Unsupported.into(),
        };
        Err(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offer {
    cursor: Cursor,
    target: Target,
    access: Access,
}

impl Offer {
    pub fn target(self) -> Target {
        self.target
    }

    pub fn access(self) -> Access {
        self.access
    }
}

/// A single negotiation validated by Files::approve. The backend receives
/// only the wire command, never the picker handle or the rest of the offer.
pub struct ApprovedTransfer(Command);

impl ApprovedTransfer {
    pub fn command(&self) -> Command {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishError {
    Failed,
    Uncertain,
}

/// Synchronous, bounded port. Keep staged bytes private and bind resources to
/// the original receipt, handles and revision. Calls for different receipts may
/// interleave. An open or write may fail partway.
pub trait FileIo {
    fn inspect(&self, target: Target) -> Result<Access, IoError>;
    /// Open the approved source revision and prepare private staging.
    fn open(&mut self, id: ReceiptId, approved: Offer) -> Result<(), IoError>;
    /// Return zero only at EOF. The session supplies at most CHUNK_BYTES.
    fn read(&mut self, id: ReceiptId, buffer: &mut [u8]) -> Result<usize, IoError>;
    fn stage(&mut self, id: ReceiptId, bytes: &[u8]) -> Result<(), IoError>;
    /// Recheck the approved revision and atomically publish staged data to the
    /// approved destination. A known failure leaves the destination untouched.
    fn publish(&mut self, id: ReceiptId, approved: Offer) -> Result<(), PublishError>;
    /// Release handles and discard unpublished staging, including after a
    /// partial open or failed publish. Preserve any already published data.
    fn cleanup(&mut self, id: ReceiptId);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Control(control::Error),
    Quota,
    Size,
    Io,
    IdleTimeout,
}

impl From<control::Error> for Error {
    fn from(error: control::Error) -> Self {
        Self::Control(error)
    }
}

impl From<IoError> for Error {
    fn from(_: IoError) -> Self {
        Self::Io
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    AwaitingAck,
    Transferring,
    Complete,
    /// Local work was canceled. This makes no claim about remote rollback.
    Canceled,
    Uncertain,
    Failed(Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub id: ReceiptId,
    pub bytes: u64,
    pub total: u64,
    pub status: Status,
}

#[derive(Clone, Copy)]
struct Active {
    progress: Progress,
    offer: Offer,
    opened: bool,
    deadline: u64,
}

/// Each admission reserves a file result slot through explicit acknowledgement,
/// even across reconnect or control history overflow.
pub struct Files<T: Transport, A: AudioSource, C: Clock, I: FileIo> {
    control: Control<T, A, C>,
    io: I,
    clock: C,
    idle_ms: Id,
    active: Vec<Active>,
    terminal: Vec<Progress>,
}

impl<T: Transport, A: AudioSource, C: Clock, I: FileIo> Files<T, A, C, I> {
    /// Install before submitting file commands. Supply a monotonic clock for
    /// the data phase and the host's idle budget in milliseconds.
    pub fn new(control: Control<T, A, C>, io: I, clock: C, idle_ms: Id) -> Self {
        Self {
            control,
            io,
            clock,
            idle_ms,
            active: Vec::new(),
            terminal: Vec::with_capacity(control::RECEIPT_CAPACITY),
        }
    }

    pub fn control(&self) -> &Control<T, A, C> {
        &self.control
    }

    /// Single-transfer convenience. Returns the newest active or last retained result.
    pub fn progress(&self) -> Option<Progress> {
        self.active
            .last()
            .map(|a| a.progress)
            .or_else(|| self.terminal.last().copied())
    }

    /// Sample coalesced progress in admission order, including pending negotiations.
    pub fn active_progress(&self) -> impl Iterator<Item = Progress> + '_ {
        self.active.iter().map(|a| a.progress)
    }

    /// Terminal file outcomes in completion order, including earlier epochs.
    pub fn terminal_results(&self, cursor: Cursor) -> Result<&[Progress], control::Error> {
        if cursor != self.control.snapshot().cursor() {
            return Err(control::Error::Stale);
        }
        Ok(&self.terminal)
    }

    pub fn acknowledge_result(&mut self, id: ReceiptId) -> Result<(), control::Error> {
        let index = self
            .terminal
            .iter()
            .position(|p| p.id == id)
            .ok_or(control::Error::WrongTarget)?;
        self.terminal.remove(index);
        self.control.publish_file_results();
        Ok(())
    }

    /// Inspect the destination and quota before asking the user to approve.
    pub fn offer(&self, selection: Selection) -> Result<Offer, Error> {
        let snapshot = self.control.snapshot();
        let channel = snapshot.view.channel.ok_or(control::Error::NotReady)?;
        let target = Target {
            context: snapshot.context,
            channel,
            selection,
        };
        self.check_scope(target)?;
        let access = self.io.inspect(target)?;
        access.check()?;
        Ok(Offer {
            cursor: snapshot.cursor(),
            target,
            access,
        })
    }

    /// Call only on explicit approval of this offer. Request IDs follow
    /// Control's monotonic sequence. Each attempt needs a new approval.
    /// Concurrent attempts need distinct remote objects and picker handles.
    /// A full result journal returns Busy until the consumer frees a slot.
    pub fn approve(&mut self, offer: Offer, request: RequestId) -> Result<ReceiptId, Error> {
        self.tick();
        let Target {
            context,
            channel,
            selection,
        } = offer.target;
        if self.active.len() + self.terminal.len() >= control::RECEIPT_CAPACITY
            || self.active.iter().any(|active| {
                let other = active.offer.target.selection;
                other.file == selection.file || other.local == selection.local
            })
        {
            return Err(control::Error::Busy.into());
        }
        if offer.cursor != self.control.snapshot().cursor() {
            return Err(control::Error::Stale.into());
        }
        self.check_scope(offer.target)?;
        let access = self.io.inspect(offer.target)?;
        access.check()?;
        if access != offer.access {
            return Err(control::Error::Stale.into());
        }
        let approved = ApprovedTransfer(Command {
            schema: control::SCHEMA,
            context,
            id: request,
            intent: Intent::NegotiateTransfer {
                direction: selection.direction,
                bytes: access.bytes,
                channel,
                file: selection.file,
            },
        });
        let result = self.control.submit_transfer(approved);
        self.reconcile();
        result?;
        let id = ReceiptId { context, request };
        self.active.push(Active {
            progress: Progress {
                id,
                bytes: 0,
                total: access.bytes,
                status: Status::AwaitingAck,
            },
            offer,
            opened: false,
            deadline: 0,
        });
        Ok(id)
    }

    /// Copy at most one chunk, or check EOF and publish. Use the original
    /// receipt and expected offset. Operational failures appear in progress.
    pub fn pump(&mut self, id: ReceiptId, offset: u64) -> Result<(), Error> {
        let index = self.current(id)?;
        if offset != self.active[index].progress.bytes {
            return Err(control::Error::Stale.into());
        }
        self.tick();
        let Ok(index) = self.current(id) else {
            return Ok(());
        };
        if self.active[index].progress.status == Status::AwaitingAck {
            return Err(control::Error::NotReady.into());
        }
        match self.pump_chunk(index) {
            Ok(None) => {}
            Ok(Some(status)) => self.finish(index, status),
            Err(error) => self.finish(index, Status::Failed(error)),
        }
        self.expire_idle();
        Ok(())
    }

    fn check_idle(&self, deadline: u64) -> Result<u64, Error> {
        let now = self.clock.now_ms();
        if now >= deadline {
            return Err(Error::IdleTimeout);
        }
        Ok(now)
    }

    fn pump_chunk(&mut self, index: usize) -> Result<Option<Status>, Error> {
        let Active {
            progress,
            offer,
            opened,
            deadline,
        } = self.active[index];
        let id = progress.id;
        self.check_idle(deadline)?;
        if !opened {
            self.active[index].opened = true;
            let result = self.io.open(id, offer);
            self.check_idle(deadline)?;
            result?;
        }
        let remaining = progress.total - progress.bytes;
        let mut buffer = [0; CHUNK_BYTES];
        let limit = remaining.clamp(1, CHUNK_BYTES as u64) as usize;
        let read = self.io.read(id, &mut buffer[..limit]);
        self.check_idle(deadline)?;
        match read? {
            0 if remaining == 0 => {
                let access = self.check_access(offer);
                self.check_idle(deadline)?;
                access?;
                // Once publication starts, a timeout cannot imply rollback.
                match self.io.publish(id, offer) {
                    Ok(()) if self.check_idle(deadline).is_ok() => Ok(Some(Status::Complete)),
                    Ok(()) | Err(PublishError::Uncertain) => Ok(Some(Status::Uncertain)),
                    Err(PublishError::Failed) => Err(Error::Io),
                }
            }
            0 => Err(Error::Size),
            count if remaining > 0 && count <= limit => {
                let staged = self.io.stage(id, &buffer[..count]);
                let now = self.check_idle(deadline)?;
                staged?;
                self.active[index].deadline = now.saturating_add(self.idle_ms.get());
                self.active[index].progress.bytes += count as u64;
                Ok(None)
            }
            _ => Err(Error::Size),
        }
    }

    /// Before acknowledgement, use a fresh Control command ID to abort negotiation.
    /// After acknowledgement, cancel staging locally.
    pub fn cancel(&mut self, id: ReceiptId, abort_request: RequestId) -> Result<(), Error> {
        self.current(id)?;
        self.tick();
        let Ok(index) = self.current(id) else {
            return Ok(());
        };
        if self.active[index].progress.status == Status::AwaitingAck {
            self.submit_and_reconcile(Command {
                schema: control::SCHEMA,
                context: id.context,
                id: abort_request,
                intent: Intent::Abort(id.request),
            })?;
        } else {
            self.finish(index, Status::Canceled);
        }
        Ok(())
    }

    /// Submit a non-file control command through the same serialized owner.
    pub fn submit(&mut self, command: Command) -> Result<(), control::Error> {
        if matches!(
            command.intent,
            Intent::Transfer { .. } | Intent::NegotiateTransfer { .. } | Intent::Abort(_)
        ) {
            return Err(control::Error::WrongTarget);
        }
        self.submit_and_reconcile(command)
    }

    // Control can retire earlier negotiations during admission, even on error.
    fn submit_and_reconcile(&mut self, command: Command) -> Result<(), control::Error> {
        let result = self.control.submit(command);
        self.reconcile();
        result
    }

    pub fn update(
        &mut self,
        context: Context,
        sequence: u64,
        update: Update,
    ) -> Result<(), control::Error> {
        let result = self.control.update(context, sequence, update);
        self.reconcile();
        result
    }

    /// Releases only the control receipt. For file completion use acknowledge_result.
    pub fn acknowledge_receipt(&mut self, id: ReceiptId) -> Result<(), control::Error> {
        self.control.acknowledge_receipt(id)
    }

    /// Shares the adapter sequence with updates. Even a rejected tree may
    /// have retired deadlines before validation.
    pub fn replace_tree(
        &mut self,
        context: Context,
        sequence: u64,
        rooms: &[control::Room],
    ) -> Result<(), control::Error> {
        let result = self.control.replace_tree(context, sequence, rooms);
        self.reconcile();
        result
    }

    /// Close capture immediately, before inspecting potentially revoked file access.
    pub fn interrupt(&mut self) {
        self.control.interrupt();
        self.reconcile();
    }

    /// Supply the fresh candidate and its synchronized channel. A scoped driver
    /// verifies both and binds the new context before Ready becomes visible.
    pub fn reconnect(
        &mut self,
        context: Context,
        channel: ChannelId,
        keys: &impl KeyPort,
    ) -> Result<(), control::Error> {
        self.control.reconnect(context, channel, keys)
    }

    pub fn tick(&mut self) {
        self.control.tick();
        self.reconcile();
    }

    pub fn close(&mut self) {
        self.control.close();
        self.reconcile();
    }

    fn current(&self, id: ReceiptId) -> Result<usize, Error> {
        self.active
            .iter()
            .position(|a| a.progress.id == id)
            .ok_or(control::Error::Stale.into())
    }

    fn check_scope(&self, target: Target) -> Result<(), control::Error> {
        let snapshot = self.control.snapshot();
        if snapshot.context != target.context || snapshot.view.channel != Some(target.channel) {
            return Err(control::Error::Stale);
        }
        if snapshot.view.phase != Phase::Ready
            || snapshot
                .view
                .movement
                .is_some_and(|receipt| receipt.outcome == Outcome::Pending)
        {
            return Err(control::Error::NotReady);
        }
        Ok(())
    }

    fn check_access(&self, offer: Offer) -> Result<(), Error> {
        let access = self.io.inspect(offer.target)?;
        access.check()?;
        if access.revision != offer.access.revision || access.bytes != offer.access.bytes {
            return Err(control::Error::Stale.into());
        }
        Ok(())
    }

    fn reconcile(&mut self) {
        let now = self.clock.now_ms();
        let mut index = 0;
        while index < self.active.len() {
            if let Some(status) = self.reconcile_one(index, now) {
                self.finish(index, status);
            } else {
                index += 1;
            }
        }
        self.expire_idle();
    }

    // Inspection or cleanup of a later sibling can exhaust an earlier budget.
    // Each pass removes a receipt, so even cascading cleanup is bounded.
    fn expire_idle(&mut self) {
        loop {
            let now = self.clock.now_ms();
            let Some(index) = self
                .active
                .iter()
                .position(|a| a.progress.status == Status::Transferring && now >= a.deadline)
            else {
                break;
            };
            self.finish(index, Status::Failed(Error::IdleTimeout));
        }
    }

    fn reconcile_one(&mut self, index: usize, now: u64) -> Option<Status> {
        let Active {
            offer, progress, ..
        } = self.active[index];
        // Observe a terminal negotiation before the consumer can acknowledge it.
        // Other requests may already have replaced the latest control view.
        if progress.status == Status::AwaitingAck {
            match self.control.transfer_outcome(progress.id) {
                Some(Outcome::Pending) => {}
                Some(Outcome::Accepted) => {
                    let active = &mut self.active[index];
                    active.progress.status = Status::Transferring;
                    active.deadline = now.saturating_add(self.idle_ms.get());
                }
                Some(Outcome::Aborted) => return Some(Status::Canceled),
                Some(Outcome::Denied) => {
                    return Some(Status::Failed(control::Error::Denied.into()))
                }
                _ => return Some(Status::Uncertain),
            }
        }
        if self.check_scope(offer.target).is_err() {
            return Some(Status::Canceled);
        }
        if let Err(error) = self.check_access(offer) {
            return Some(Status::Failed(error));
        }
        None
    }

    fn finish(&mut self, index: usize, status: Status) {
        let active = self.active.remove(index);
        let id = active.progress.id;
        if active.progress.status == Status::AwaitingAck {
            self.control.invalidate_transfer(id);
        }
        if active.opened {
            self.io.cleanup(id);
        }
        self.terminal.push(Progress {
            status,
            ..active.progress
        });
        self.control.publish_file_results();
    }
}

impl<T: Transport, A: AudioSource, C: Clock, I: FileIo> Drop for Files<T, A, C, I> {
    fn drop(&mut self) {
        self.close();
    }
}
