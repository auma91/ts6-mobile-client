//! Portable, versioned control boundary for a single Rust session.
//!
//! Keep session control and its synchronous ports off audio and video callback
//! threads. A native lifecycle owns one subscription, polls batches, and uses
//! [Session::recover] when a batch requests resynchronization.

#![forbid(unsafe_code)]

use std::future::Future;
use std::mem::size_of;
use std::pin::Pin;
use std::sync::{Mutex, MutexGuard};
use std::task::{Context as TaskContext, Poll, Waker};
use ts6_session::control::{Control, Phase, HISTORY};
use ts6_session::ports::{AudioSource, Clock, KeyPort, Transport};

pub use ts6_session::control::{
    Batch, Change, Command, Context, Cursor, Error, Receipt, ReceiptId, Room, Snapshot, Update,
    SCHEMA,
};

/// Maximum number of changes in a returned batch.
pub const MAX_BATCH_CHANGES: usize = 32;
/// Maximum bytes for the Rust batch value and its inline change payload.
/// A generated binding must measure its own encoding and object allocation.
pub const MAX_BATCH_BYTES: usize = 8 * 1024;
/// Maximum bytes of inline change payload retained by the session's history.
pub const MAX_HISTORY_PAYLOAD_BYTES: usize = HISTORY * size_of::<Change>();
const MAX_CHANGES_BY_BYTES: usize = (MAX_BATCH_BYTES - size_of::<Batch>()) / size_of::<Change>();
const _: () = assert!(MAX_CHANGES_BY_BYTES > 0 && MAX_BATCH_CHANGES <= HISTORY);

/// The current view, including pending outcomes, and all unacknowledged terminal
/// receipts at the same revision. Receipt identities can refer to earlier epochs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recovery {
    pub snapshot: Snapshot,
    pub terminal_receipts: Vec<Receipt>,
}

impl Recovery {
    fn read<T: Transport, A: AudioSource, C: Clock>(control: &Control<T, A, C>) -> Self {
        let snapshot = control.snapshot();
        let terminal_receipts = control
            .terminal_receipts(snapshot.cursor())
            .expect("the snapshot and receipts share one control owner")
            .to_vec();
        Self {
            snapshot,
            terminal_receipts,
        }
    }
}

/// Owns synchronized session control and serializes native and host operations.
/// Ports run inside the control operation and must not reenter the owner.
pub struct Session<T: Transport, A: AudioSource, C: Clock> {
    state: Mutex<State<T, A, C>>,
}

struct State<T: Transport, A: AudioSource, C: Clock> {
    owner: Owner<T, A, C>,
    subscribed: bool,
    resync_after_cancel: bool,
    waiter: Option<Waker>,
}

enum Owner<T: Transport, A: AudioSource, C: Clock> {
    Open(Box<Control<T, A, C>>),
    Closed(Box<Recovery>),
}

impl<T: Transport, A: AudioSource, C: Clock> Owner<T, A, C> {
    fn snapshot(&self) -> Snapshot {
        match self {
            Self::Open(control) => control.snapshot(),
            Self::Closed(recovery) => recovery.snapshot,
        }
    }
}

impl<T: Transport, A: AudioSource, C: Clock> Session<T, A, C> {
    /// Transfer ownership of a session created by [Control::ready].
    pub fn open(control: Control<T, A, C>) -> Self {
        let owner = if control.snapshot().view.phase == Phase::Closed {
            Owner::Closed(Box::new(Recovery::read(&control)))
        } else {
            Owner::Open(Box::new(control))
        };
        Self {
            state: Mutex::new(State {
                owner,
                subscribed: false,
                resync_after_cancel: false,
                waiter: None,
            }),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.lock().owner.snapshot()
    }

    pub fn recover(&self) -> Recovery {
        match &self.lock().owner {
            Owner::Open(control) => Recovery::read(control),
            Owner::Closed(recovery) => recovery.as_ref().clone(),
        }
    }

    /// Fetch the tree for the current cursor. Retry from a fresh snapshot if stale.
    pub fn tree(&self, cursor: Cursor) -> Result<Vec<Room>, Error> {
        match &self.lock().owner {
            Owner::Open(control) => control.tree(cursor).map(<[Room]>::to_vec),
            Owner::Closed(recovery) if cursor == recovery.snapshot.cursor() => Ok(Vec::new()),
            Owner::Closed(_) => Err(Error::Stale),
        }
    }

    /// Acceptance admits the command. Match the authoritative result by receipt identity.
    pub fn submit(&self, command: Command) -> Result<(), Error> {
        self.change(|control| control.submit(command))
    }

    /// Apply a normalized host event to the same control owner.
    pub fn update(&self, context: Context, sequence: u64, update: Update) -> Result<(), Error> {
        self.change(|control| control.update(context, sequence, update))
    }

    pub fn replace_tree(
        &self,
        context: Context,
        sequence: u64,
        rooms: &[Room],
    ) -> Result<(), Error> {
        self.change(|control| control.replace_tree(context, sequence, rooms))
    }

    pub fn reconnect(
        &self,
        context: Context,
        channel: ts6_session::ChannelId,
        keys: &impl KeyPort,
    ) -> Result<(), Error> {
        self.change(|control| control.reconnect(context, channel, keys))
    }

    pub fn tick(&self) -> Result<(), Error> {
        self.change(|control| {
            control.tick();
            Ok(())
        })
    }

    /// Close local capture gates without waiting for the subscriber or its cursor.
    pub fn interrupt(&self) -> Result<(), Error> {
        self.change(|control| {
            control.interrupt();
            Ok(())
        })
    }

    pub fn subscribe(&self) -> Result<Subscriber<'_, T, A, C>, Error> {
        let mut state = self.lock();
        if matches!(state.owner, Owner::Closed(_)) {
            return Err(Error::Closed);
        }
        if state.subscribed {
            return Err(Error::Busy);
        }
        state.subscribed = true;
        Ok(Subscriber { session: self })
    }

    /// Finish synchronous port teardown once and retain the final recovery values.
    /// An outstanding wait resolves to [Error::Closed] and yields no more deltas.
    pub async fn close(&self) -> Snapshot {
        let (snapshot, waiter) = {
            let mut state = self.lock();
            if let Owner::Open(control) = &mut state.owner {
                control.close();
                state.owner = Owner::Closed(Box::new(Recovery::read(control)));
            }
            (state.owner.snapshot(), state.waiter.take())
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
        snapshot
    }

    fn lock(&self) -> MutexGuard<'_, State<T, A, C>> {
        self.state.lock().expect("session control owner panicked")
    }

    fn change(
        &self,
        apply: impl FnOnce(&mut Control<T, A, C>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let (result, waiter) = {
            let mut state = self.lock();
            let Owner::Open(control) = &mut state.owner else {
                return Err(Error::Closed);
            };
            let before = control.snapshot().cursor();
            let result = apply(control);
            // Even a rejected operation may publish a deadline or safety change.
            let waiter = if before != control.snapshot().cursor() {
                state.waiter.take()
            } else {
                None
            };
            (result, waiter)
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
        result
    }
}

/// The single consumer lease. Dropping it releases the subscription.
pub struct Subscriber<'a, T: Transport, A: AudioSource, C: Clock> {
    session: &'a Session<T, A, C>,
}

impl<T: Transport, A: AudioSource, C: Clock> Subscriber<'_, T, A, C> {
    /// Wait for ordered changes from an epoch-scoped cursor.
    /// A zero limit, invalid cursor, expired history or canceled wait requests
    /// resynchronization. A positive limit is capped by count and payload bytes.
    pub fn next_batch(&mut self, after: Cursor, limit: usize) -> NextBatch<'_, T, A, C> {
        NextBatch {
            session: self.session,
            after,
            limit: limit.min(MAX_BATCH_CHANGES).min(MAX_CHANGES_BY_BYTES),
            finished: false,
        }
    }

    /// Acknowledge a terminal outcome only after handling it.
    pub fn acknowledge_receipt(&mut self, identity: ReceiptId) -> Result<(), Error> {
        self.session
            .change(|control| control.acknowledge_receipt(identity))
    }
}

impl<T: Transport, A: AudioSource, C: Clock> Drop for Subscriber<'_, T, A, C> {
    fn drop(&mut self) {
        let waiter = {
            let mut state = self.session.lock();
            state.subscribed = false;
            state.waiter.take()
        };
        drop(waiter);
    }
}

/// A poll-only wait that borrows the consumer lease.
///
/// An operation that claims the executor's waker may finish signaling after a
/// concurrent cancellation or close. Only polling can deliver a batch, and it
/// checks the lifecycle under the same lock as updates and shutdown.
#[must_use = "a batch wait must be polled to receive changes"]
pub struct NextBatch<'a, T: Transport, A: AudioSource, C: Clock> {
    session: &'a Session<T, A, C>,
    after: Cursor,
    limit: usize,
    finished: bool,
}

impl<T: Transport, A: AudioSource, C: Clock> NextBatch<'_, T, A, C> {
    /// Retire the wait. The next request will return [Batch::Resync].
    pub fn cancel(self) {
        drop(self);
    }
}

impl<T: Transport, A: AudioSource, C: Clock> Future for NextBatch<'_, T, A, C> {
    type Output = Result<Batch, Error>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        assert!(!self.finished, "polled a completed batch wait");
        let waker = cx.waker().clone();
        let (result, retired) = {
            let mut state = self.session.lock();
            let resync = std::mem::take(&mut state.resync_after_cancel);
            let result = match &state.owner {
                Owner::Closed(_) => Poll::Ready(Err(Error::Closed)),
                Owner::Open(_) if resync => Poll::Ready(Ok(Batch::Resync)),
                Owner::Open(control)
                    if self.limit > 0 && self.after == control.snapshot().cursor() =>
                {
                    Poll::Pending
                }
                Owner::Open(control) => Poll::Ready(Ok(control.next_batch(self.after, self.limit))),
            };
            let retired = if result.is_pending() {
                state.waiter.replace(waker)
            } else {
                state.waiter.take()
            };
            (result, retired)
        };
        drop(retired);
        self.finished = result.is_ready();
        result
    }
}

impl<T: Transport, A: AudioSource, C: Clock> Drop for NextBatch<'_, T, A, C> {
    fn drop(&mut self) {
        if !self.finished {
            let waiter = {
                let mut state = self.session.lock();
                state.resync_after_cancel = true;
                state.waiter.take()
            };
            drop(waiter);
        }
    }
}
