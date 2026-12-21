//! Concurrent classic channel transfers over opaque handles and injected I/O.
//! Drive control events and deadlines through `Files` while it owns the session.
//! Classic sockets additionally require the one-use [egress] handoff after
//! acknowledgement. Publication completes the transfer.
//! On a control revision change or resync, read `Files::transfer_rows` at the
//! current cursor. Acknowledge negotiation receipts and file results separately.

use crate::control::{
    self, Capability, Command, Context, Control, Cursor, Intent, Outcome, Phase, ReceiptId, Update,
};
use crate::ports::{AudioSource, Clock, KeyPort, Transport};
use crate::{ChannelId, RequestId};
use std::num::NonZeroU64 as Id;

pub mod egress;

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

/// A single negotiation validated by Files::approve. The backend never
/// receives the picker handle or the rest of the offer.
pub struct ApprovedTransfer {
    command: Command,
    negotiation: Option<egress::Negotiation>,
}

impl ApprovedTransfer {
    pub fn command(&self) -> Command {
        self.command
    }

    /// Only classic socket transfers carry a one-use backend callback.
    pub fn into_negotiation(self) -> Option<egress::Negotiation> {
        self.negotiation
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishError {
    Failed,
    /// The final deadline check prevented publication. Nothing was committed.
    Expired,
    Uncertain,
}

/// Exclusive limit for a file I/O operation on the Files monotonic clock.
/// Progress can renew the idle limit but never extend the approved route.
pub struct IoDeadline<'a> {
    clock: &'a dyn Clock,
    deadline_ms: u64,
}

impl IoDeadline<'_> {
    pub fn deadline_ms(&self) -> u64 {
        self.deadline_ms
    }

    /// Sample the session clock after preparation, immediately before each effect.
    pub fn check(&self) -> Result<(), IoError> {
        if self.clock.now_ms() >= self.deadline_ms {
            return Err(IoError);
        }
        Ok(())
    }
}

/// Synchronous, bounded port. Keep staged bytes private and bind resources to
/// the original receipt, handles and revision. Calls for different receipts may
/// interleave. An open or write may fail partway. Never dial or write tokens
/// here. Use only the data stream already bound to this receipt by [egress].
/// In `open`, `read`, `stage`, and `publish`, call [IoDeadline::check] after
/// preparation and immediately before each I/O effect, including retries.
/// If the check fails, stop before that effect.
pub trait FileIo {
    fn inspect(&self, target: Target) -> Result<Access, IoError>;
    /// Open the approved source revision and prepare private staging.
    /// Check the deadline just before acquiring handles or creating staging.
    fn open(
        &mut self,
        id: ReceiptId,
        approved: Offer,
        deadline: IoDeadline<'_>,
    ) -> Result<(), IoError>;
    /// Return zero only at EOF. The session supplies at most CHUNK_BYTES.
    /// Check the deadline just before reading a source or receiving data.
    fn read(
        &mut self,
        id: ReceiptId,
        buffer: &mut [u8],
        deadline: IoDeadline<'_>,
    ) -> Result<usize, IoError>;
    /// Call [IoDeadline::check] immediately before writing or sending bytes.
    fn stage(
        &mut self,
        id: ReceiptId,
        bytes: &[u8],
        deadline: IoDeadline<'_>,
    ) -> Result<(), IoError>;
    /// Recheck the approved revision and atomically publish staged data to the
    /// approved destination. If [IoDeadline::check] fails just before commit,
    /// return [PublishError::Expired]. A known failure leaves the destination untouched.
    fn publish(
        &mut self,
        id: ReceiptId,
        approved: Offer,
        deadline: IoDeadline<'_>,
    ) -> Result<(), PublishError>;
    /// Release handles and discard unpublished staging, including after a
    /// failed open or publish. An open may have acquired no resources or only
    /// some of them. Preserve any already published data.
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
    /// The backend accepted the request. Only explicit local consent can authorize its route.
    AwaitingEndpointApproval,
    /// The exact route is approved but no connection has been attempted.
    EndpointApproved,
    /// Connection setup is pending. File data is still gated.
    Connecting,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferRow {
    pub direction: Direction,
    pub channel: ChannelId,
    pub progress: Progress,
}

/// A point-in-time view with at most [control::RECEIPT_CAPACITY] total rows.
#[derive(Debug, PartialEq, Eq)]
pub struct TransferRows {
    /// Current transfers in admission order, including pending negotiations.
    pub active: Vec<TransferRow>,
    /// Unacknowledged outcomes in completion order. Rows retain their original
    /// channel and session context, including after reconnect.
    pub terminal: Vec<TransferRow>,
}

struct TerminalResults {
    // Keep progress contiguous for the borrowed terminal_results API. Scope
    // fields share the same index and lifetime as their progress entry.
    progress: Vec<Progress>,
    scopes: Vec<(Direction, ChannelId)>,
}

impl TerminalResults {
    fn new() -> Self {
        Self {
            progress: Vec::with_capacity(control::RECEIPT_CAPACITY),
            scopes: Vec::with_capacity(control::RECEIPT_CAPACITY),
        }
    }

    fn last(&self) -> Option<&Progress> {
        self.progress.last()
    }

    fn push(&mut self, row: TransferRow) {
        self.progress.push(row.progress);
        self.scopes.push((row.direction, row.channel));
    }

    fn acknowledge(&mut self, id: ReceiptId) -> Result<(), control::Error> {
        let index = self
            .progress
            .iter()
            .position(|p| p.id == id)
            .ok_or(control::Error::WrongTarget)?;
        self.progress.remove(index);
        self.scopes.remove(index);
        Ok(())
    }
}

struct Active {
    progress: Progress,
    offer: Offer,
    opened: bool,
    idle_deadline: Option<u64>,
    gate: Option<egress::Gate>,
}

impl Active {
    fn row(&self) -> TransferRow {
        TransferRow {
            direction: self.offer.target.selection.direction,
            channel: self.offer.target.channel,
            progress: self.progress,
        }
    }

    fn start_data(&mut self, now: u64, idle_ms: Id) {
        self.progress.status = Status::Transferring;
        self.idle_deadline = Some(now.saturating_add(idle_ms.get()));
    }

    fn deadline(&self) -> Option<(u64, Error)> {
        let idle = self.idle_deadline.map(|ms| (ms, Error::IdleTimeout));
        let absolute = self
            .gate
            .as_ref()
            .and_then(egress::Gate::deadline_ms)
            .map(|ms| (ms, control::Error::Stale.into()));
        idle.into_iter().chain(absolute).min_by_key(|(ms, _)| *ms)
    }

    fn expiry(&self, now: u64) -> Option<Error> {
        let (ms, error) = self.deadline()?;
        (now >= ms).then_some(error)
    }
}

/// Each admission reserves a file result slot through explicit acknowledgement,
/// even across reconnect or control history overflow.
pub struct Files<T: Transport, A: AudioSource, C: Clock, I: FileIo> {
    control: Control<T, A, C>,
    io: I,
    clock: C,
    idle_ms: Id,
    port: Option<Box<dyn egress::Port>>,
    active: Vec<Active>,
    terminal: TerminalResults,
}

impl<T: Transport, A: AudioSource, C: Clock, I: FileIo> Files<T, A, C, I> {
    /// Offline I/O only. For classic sockets use [Files::with_egress].
    /// Supply a monotonic clock and the host's idle budget in milliseconds.
    pub fn new(control: Control<T, A, C>, io: I, clock: C, idle_ms: Id) -> Self {
        Self {
            control,
            io,
            clock,
            idle_ms,
            port: None,
            active: Vec::new(),
            terminal: TerminalResults::new(),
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

    /// Sample the transfer manager at the current control cursor. Active progress
    /// can advance between reads at the same cursor. Terminal rows are retained
    /// outcomes and can be acknowledged by their original scoped receipt.
    pub fn transfer_rows(&self, cursor: Cursor) -> Result<TransferRows, control::Error> {
        let terminal = self
            .terminal_results(cursor)?
            .iter()
            .copied()
            .zip(self.terminal.scopes.iter().copied())
            .map(|(progress, (direction, channel))| TransferRow {
                direction,
                channel,
                progress,
            })
            .collect();
        Ok(TransferRows {
            active: self.active.iter().map(Active::row).collect(),
            terminal,
        })
    }

    /// Terminal file outcomes in completion order, including earlier epochs.
    pub fn terminal_results(&self, cursor: Cursor) -> Result<&[Progress], control::Error> {
        if cursor != self.control.snapshot().cursor() {
            return Err(control::Error::Stale);
        }
        Ok(&self.terminal.progress)
    }

    pub fn acknowledge_result(&mut self, id: ReceiptId) -> Result<(), control::Error> {
        self.terminal.acknowledge(id)?;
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
        let result = self.admit(offer, request);
        self.expire_due();
        result
    }

    // Admission requires the entire offer, including the displayed quota.
    // Once admitted, reservations may change the available quota.
    fn check_offer(&self, offer: Offer) -> Result<(), Error> {
        if offer.cursor != self.control.snapshot().cursor() {
            return Err(control::Error::Stale.into());
        }
        self.check_scope(offer.target)?;
        let access = self.io.inspect(offer.target)?;
        access.check()?;
        if access != offer.access {
            return Err(control::Error::Stale.into());
        }
        Ok(())
    }

    fn admit(&mut self, offer: Offer, request: RequestId) -> Result<ReceiptId, Error> {
        let Target {
            context,
            channel,
            selection,
        } = offer.target;
        if self.active.len() + self.terminal.progress.len() >= control::RECEIPT_CAPACITY
            || self.active.iter().any(|active| {
                let other = active.offer.target.selection;
                other.file == selection.file || other.local == selection.local
            })
        {
            return Err(control::Error::Busy.into());
        }
        self.check_offer(offer)?;
        let command = Command {
            schema: control::SCHEMA,
            context,
            id: request,
            intent: Intent::NegotiateTransfer {
                direction: selection.direction,
                bytes: offer.access.bytes,
                channel,
                file: selection.file,
            },
        };
        let id = ReceiptId { context, request };
        let (gate, negotiation) = match self.port.as_deref_mut() {
            Some(port) => {
                let (gate, negotiation) = egress::Gate::register(port, id)?;
                (Some(gate), Some(negotiation))
            }
            None => (None, None),
        };
        let approved = ApprovedTransfer {
            command,
            negotiation,
        };
        if let Err(error) = self.submit_offer(offer, approved) {
            if let (Some(gate), Some(port)) = (gate, self.port.as_deref_mut()) {
                gate.retire(port);
            }
            self.reconcile();
            return Err(error);
        }
        self.active.push(Active {
            progress: Progress {
                id,
                bytes: 0,
                total: offer.access.bytes,
                status: Status::AwaitingAck,
            },
            offer,
            opened: false,
            idle_deadline: None,
            gate,
        });
        // An accepted send owns a receipt even if the callback invalidated it.
        self.reconcile();
        Ok(id)
    }

    fn submit_offer(&mut self, offer: Offer, approved: ApprovedTransfer) -> Result<(), Error> {
        if approved.negotiation.is_some() {
            // Registration can change the selected source or rights.
            self.check_offer(offer)?;
        }
        // Inspection itself can make older requests due. Run their cancellation
        // callbacks here so a changed cursor invalidates consent before enqueue.
        self.control.tick();
        if self.control.snapshot().cursor() != offer.cursor {
            return Err(control::Error::Stale.into());
        }
        self.control.submit_transfer(approved, offer.cursor)?;
        Ok(())
    }

    /// Copy at most one chunk, or check EOF and publish. Use the original
    /// receipt and expected offset. Operational failures appear in progress.
    pub fn pump(&mut self, id: ReceiptId, offset: u64) -> Result<(), Error> {
        let result = self.pump_one(id, offset);
        self.expire_due();
        result
    }

    fn pump_one(&mut self, id: ReceiptId, offset: u64) -> Result<(), Error> {
        let index = self.current(id)?;
        if offset != self.active[index].progress.bytes {
            return Err(control::Error::Stale.into());
        }
        self.tick();
        let Ok(index) = self.current(id) else {
            return Ok(());
        };
        let active = &self.active[index];
        if active.progress.status != Status::Transferring
            || active.gate.as_ref().is_some_and(|gate| !gate.connected())
        {
            return Err(control::Error::NotReady.into());
        }
        match self.pump_chunk(index) {
            Ok(None) => {}
            Ok(Some(status)) => self.finish(index, status),
            Err(error) => self.finish(index, Status::Failed(error)),
        }
        Ok(())
    }

    fn check_deadline(&self, index: usize) -> Result<u64, Error> {
        let now = self.clock.now_ms();
        if let Some(error) = self.active[index].expiry(now) {
            return Err(error);
        }
        Ok(now)
    }

    fn check_data_io(&self, index: usize, at_eof: bool) -> Result<u64, Error> {
        let active = &self.active[index];
        if active.gate.is_some() {
            self.check_access(active.offer)?;
            return self.check_deadline(index);
        }
        let now = self.check_deadline(index)?;
        if !at_eof {
            return Ok(now);
        }
        let access = self.check_access(active.offer);
        let now = self.check_deadline(index)?;
        access?;
        Ok(now)
    }

    fn pump_chunk(&mut self, index: usize) -> Result<Option<Status>, Error> {
        let Active {
            progress,
            offer,
            opened,
            ..
        } = self.active[index];
        let id = progress.id;
        // The budget stays fixed until a successful stage renews the idle limit.
        let (deadline_ms, expiry) = self.active[index]
            .deadline()
            .ok_or(control::Error::NotReady)?;
        let deadline = || IoDeadline {
            clock: &self.clock,
            deadline_ms,
        };
        if !opened {
            self.check_data_io(index, false)?;
            self.active[index].opened = true;
            if let Err(error) = self.io.open(id, offer, deadline()) {
                self.check_deadline(index)?;
                return Err(error.into());
            }
        }
        let remaining = progress.total - progress.bytes;
        let mut buffer = [0; CHUNK_BYTES];
        let limit = remaining.clamp(1, CHUNK_BYTES as u64) as usize;
        // A sibling callback or this transfer's open may have consumed the budget.
        self.check_data_io(index, false)?;
        let read = self.io.read(id, &mut buffer[..limit], deadline());
        self.check_data_io(index, matches!(read, Ok(0)) && remaining == 0)?;
        match read? {
            0 if remaining == 0 => {
                // Once publication starts, a timeout cannot imply rollback.
                match self.io.publish(id, offer, deadline()) {
                    Ok(()) if self.check_deadline(index).is_ok() => Ok(Some(Status::Complete)),
                    Ok(()) | Err(PublishError::Uncertain) => Ok(Some(Status::Uncertain)),
                    Err(PublishError::Expired) => Err(expiry),
                    Err(PublishError::Failed) => Err(Error::Io),
                }
            }
            0 => Err(Error::Size),
            count if remaining > 0 && count <= limit => {
                let staged = self.io.stage(id, &buffer[..count], deadline());
                let now = self.check_data_io(index, false)?;
                staged?;
                self.active[index].idle_deadline = Some(now.saturating_add(self.idle_ms.get()));
                self.active[index].progress.bytes += count as u64;
                Ok(None)
            }
            _ => Err(Error::Size),
        }
    }

    /// Pass the displayed row's original [Progress::id], including its session
    /// context. Never reconstruct a receipt from the current session.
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
            self.expire_due();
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
        if access.revision != offer.access.revision
            || access.bytes != offer.access.bytes
            || access.permission != offer.access.permission
        {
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
        self.expire_due();
    }

    // Inspecting or releasing a later entry may expire an earlier one.
    // Resample after each removal since cleanup itself can consume time.
    fn expire_due(&mut self) {
        loop {
            let now = self.clock.now_ms();
            let Some((index, error)) = self
                .active
                .iter()
                .enumerate()
                .find_map(|(i, active)| active.expiry(now).map(|error| (i, error)))
            else {
                break;
            };
            self.finish(index, Status::Failed(error));
        }
    }

    // Other transfers' callbacks and the port itself may advance the clock
    // or invalidate access during a serialized turn. Retire before returning.
    fn revalidate(&mut self, index: usize) -> Result<(), Error> {
        if let Some(status) = self.reconcile_one(index, self.clock.now_ms()) {
            self.finish(index, status);
            return Err(control::Error::Stale.into());
        }
        Ok(())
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
                    if let Err(error) = active.check_response() {
                        return Some(Status::Failed(error));
                    }
                    if active.gate.is_some() {
                        active.progress.status = Status::AwaitingEndpointApproval;
                    } else {
                        active.start_data(now, self.idle_ms);
                    }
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
        // Offline transfers keep their idle sweep after all siblings are inspected.
        let active = &self.active[index];
        active.gate.as_ref()?;
        active.expiry(self.clock.now_ms()).map(Status::Failed)
    }

    fn finish(&mut self, index: usize, status: Status) {
        let active = self.active.remove(index);
        let mut row = active.row();
        let id = row.progress.id;
        if row.progress.status == Status::AwaitingAck {
            self.control.invalidate_transfer(id);
        }
        if let (Some(gate), Some(port)) = (active.gate, self.port.as_deref_mut()) {
            gate.retire(port);
        }
        if active.opened {
            self.io.cleanup(id);
        }
        row.progress.status = status;
        self.terminal.push(row);
        self.control.publish_file_results();
    }
}

impl<T: Transport, A: AudioSource, C: Clock, I: FileIo> Drop for Files<T, A, C, I> {
    fn drop(&mut self) {
        self.close();
    }
}
