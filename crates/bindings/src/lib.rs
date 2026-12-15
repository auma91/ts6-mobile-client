//! Portable, versioned control boundary for a single Rust session.
//!
//! Keep session control and its synchronous ports off audio and video callback
//! threads. A native lifecycle owns one subscription, polls batches, and uses
//! [Session::recover] when a batch requests resynchronization.

#![forbid(unsafe_code)]

use crate::roster::{MemberId, WelcomeMembers, WelcomeOutcome};
use std::cell::RefCell;
use std::fmt;
use std::future::{poll_fn, Future};
use std::mem::{self, size_of};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::task::{Context as TaskContext, Poll, Waker};
use ts6_session::chat::Chat;
use ts6_session::control::{Control, Intent, Phase, HISTORY};
use ts6_session::ports::{AudioSource, Clock, KeyPort, Transport};
use ts6_session::roster::Roster;
use ts6_session::transport::{Backend, Driver};

pub mod chat;
#[cfg(feature = "native-audio")]
mod duplex;
pub mod roster;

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

/// A room and its optional server-confirmed display name, owned by the caller.
#[derive(Clone, PartialEq, Eq)]
pub struct NamedRoom {
    pub room: Room,
    pub name: Option<String>,
}

impl fmt::Debug for NamedRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NamedRoom")
            .field("room", &self.room)
            .finish_non_exhaustive()
    }
}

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

    // Match Control::acknowledge_receipt after the ports and history are gone.
    fn acknowledge(&mut self, identity: ReceiptId) -> Result<(), Error> {
        let index = self
            .terminal_receipts
            .iter()
            .position(|receipt| receipt.identity() == identity)
            .ok_or(Error::WrongTarget)?;
        self.terminal_receipts.remove(index);
        self.snapshot.revision += 1;
        Ok(())
    }
}

/// Owns synchronized session control and serializes native and host operations.
/// Ordinary control operations serialize synchronous ports and must not be
/// reentered. Explicit shutdown runs teardown outside the session lock.
pub struct Session<T: Transport, A: AudioSource, C: Clock> {
    state: Mutex<State<T, A, C>>,
}

struct State<T: Transport, A: AudioSource, C: Clock> {
    owner: Owner<T, A, C>,
    chat: Option<Box<Chat>>,
    roster: Option<Roster>,
    subscribed: bool,
    resync_after_cancel: bool,
    waiter: Option<Waker>,
}

enum Owner<T: Transport, A: AudioSource, C: Clock> {
    Open(Box<Control<T, A, C>>),
    Closing {
        previous: Box<Recovery>,
        result: Arc<OnceLock<Snapshot>>,
        waiters: Vec<Weak<Waker>>,
    },
    Closed(Box<Recovery>),
}

impl<T: Transport, A: AudioSource, C: Clock> Owner<T, A, C> {
    fn snapshot(&self) -> Snapshot {
        match self {
            Self::Open(control) => control.snapshot(),
            Self::Closing { previous, .. } => previous.snapshot,
            Self::Closed(recovery) => recovery.snapshot,
        }
    }
}

impl<T: Transport, A: AudioSource, C: Clock> Session<T, A, C> {
    /// Transfer ownership of a session created by [Control::ready].
    pub fn open(control: Control<T, A, C>) -> Self {
        Self::open_with_roster(control, None)
    }

    fn open_with_roster(control: Control<T, A, C>, roster: Option<Roster>) -> Self {
        let owner = if control.snapshot().view.phase == Phase::Closed {
            Owner::Closed(Box::new(Recovery::read(&control)))
        } else {
            Owner::Open(Box::new(control))
        };
        Self {
            state: Mutex::new(State {
                owner,
                chat: None,
                roster,
                subscribed: false,
                resync_after_cancel: false,
                waiter: None,
            }),
        }
    }

    /// Reads during synchronous teardown see the last committed revision until
    /// the owner publishes the closed snapshot and receipts together.
    pub fn snapshot(&self) -> Snapshot {
        self.lock().owner.snapshot()
    }

    /// As with [Self::snapshot], await [Self::close] for shutdown outcomes.
    pub fn recover(&self) -> Recovery {
        match &self.lock().owner {
            Owner::Open(control) => Recovery::read(control),
            Owner::Closing { previous, .. } => previous.as_ref().clone(),
            Owner::Closed(recovery) => recovery.as_ref().clone(),
        }
    }

    /// Fetch the tree for the current cursor. Retry from a fresh snapshot if stale.
    pub fn tree(&self, cursor: Cursor) -> Result<Vec<Room>, Error> {
        match &self.lock().owner {
            Owner::Open(control) => control.tree(cursor).map(<[Room]>::to_vec),
            Owner::Closing { .. } => Err(Error::Closed),
            Owner::Closed(recovery) if cursor == recovery.snapshot.cursor() => Ok(Vec::new()),
            Owner::Closed(_) => Err(Error::Stale),
        }
    }

    /// Copy room metadata and names in tree order under one lock. The read uses
    /// the same cursor and shutdown rules as [Self::tree] and inherits the
    /// admitted tree and display name size limits.
    pub fn named_tree(&self, cursor: Cursor) -> Result<Vec<NamedRoom>, Error> {
        match &self.lock().owner {
            Owner::Open(control) => control
                .tree(cursor)?
                .iter()
                .map(|&room| {
                    Ok(NamedRoom {
                        room,
                        name: control.room_name(cursor, room.id)?.map(str::to_owned),
                    })
                })
                .collect(),
            Owner::Closing { .. } => Err(Error::Closed),
            Owner::Closed(recovery) if cursor == recovery.snapshot.cursor() => Ok(Vec::new()),
            Owner::Closed(_) => Err(Error::Stale),
        }
    }

    /// Acceptance admits the command. Match the authoritative result by receipt identity.
    /// With chat enabled, use [Self::send_chat] for all text sends.
    pub fn submit(&self, command: Command) -> Result<(), Error> {
        self.change_with_chat(|control, chat| {
            if chat.is_some() && matches!(command.intent, Intent::Send { .. }) {
                return Err(Error::Unsupported);
            }
            control.submit(command)
        })
    }

    /// Pass the context captured at registration, even if the session reconnected.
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

    /// Admit a candidate on a transport that needs no explicit callback handoff.
    /// For a session opened with [Driver::ready], use [Session::reconnect_driver].
    pub fn reconnect(
        &self,
        context: Context,
        channel: ts6_session::ChannelId,
        keys: &impl KeyPort,
    ) -> Result<(), Error> {
        self.change_with_chat(|control, chat| match chat {
            Some(chat) => chat
                .reconnect(control, context, channel, keys)
                .map(|_| ())
                .map_err(chat::control_error),
            None => control.reconnect(context, channel, keys),
        })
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
        if !matches!(state.owner, Owner::Open(_)) {
            return Err(Error::Closed);
        }
        if state.subscribed {
            return Err(Error::Busy);
        }
        state.subscribed = true;
        Ok(Subscriber { session: self })
    }

    /// The first poll stops admission and runs synchronous teardown. Batch
    /// polls return [Error::Closed] as soon as teardown starts. After capture
    /// is purged, shutdown publishes the final snapshot and wakes racing closes
    /// before notifying the subscriber and destroying the ports.
    pub async fn close(&self) -> Snapshot {
        let mut result: Option<Arc<OnceLock<Snapshot>>> = None;
        let mut registration = None;
        poll_fn(|cx| {
            // Each future owns its executor reference. Re-poll and cancellation
            // retire it without taking the session lock or waiting for a port.
            drop(registration.take());
            let waker = cx.waker().clone();
            let mut state = self.lock();
            let previous = match &mut state.owner {
                Owner::Closed(recovery) => {
                    // An acknowledgement may already have advanced recovery.
                    return Poll::Ready(
                        result
                            .as_ref()
                            .and_then(|r| r.get().copied())
                            .unwrap_or(recovery.snapshot),
                    );
                }
                Owner::Closing {
                    waiters,
                    result: shared,
                    ..
                } => {
                    let signal = Arc::new(waker);
                    waiters.retain(|w| w.strong_count() != 0);
                    waiters.push(Arc::downgrade(&signal));
                    registration = Some(signal);
                    result = Some(shared.clone());
                    return Poll::Pending;
                }
                Owner::Open(control) => Box::new(Recovery::read(control)),
            };
            let closing = Owner::Closing {
                previous,
                result: Arc::new(OnceLock::new()),
                waiters: Vec::new(),
            };
            let Owner::Open(control) = mem::replace(&mut state.owner, closing) else {
                unreachable!()
            };
            let waiter = state.waiter.take();
            let chat = state.chat.take();
            let roster = state.roster.take();
            drop(state);
            drop(roster);
            let snapshot = self.finish_close(control, waiter);
            drop(chat);
            Poll::Ready(snapshot)
        })
        .await
    }

    fn finish_close(
        &self,
        mut control: Box<Control<T, A, C>>,
        batch_waiter: Option<Waker>,
    ) -> Snapshot {
        control.close();
        let recovery = Box::new(Recovery::read(&control));
        let snapshot = recovery.snapshot;
        let close_waiters = {
            let mut state = self.lock();
            let Owner::Closing {
                waiters, result, ..
            } = mem::replace(&mut state.owner, Owner::Closed(recovery))
            else {
                unreachable!()
            };
            result
                .set(snapshot)
                .expect("only the close owner publishes the shutdown snapshot");
            waiters
        };
        for waiter in close_waiters.into_iter().filter_map(|w| w.upgrade()) {
            waiter.wake_by_ref();
        }
        // A subscriber's executor may block waiting for a competing close.
        if let Some(waiter) = batch_waiter {
            waiter.wake();
        }
        // A port destructor can join a host worker waiting for the final result.
        drop(control);
        snapshot
    }

    fn lock(&self) -> MutexGuard<'_, State<T, A, C>> {
        self.state.lock().expect("session control owner panicked")
    }

    fn change<R>(
        &self,
        apply: impl FnOnce(&mut Control<T, A, C>) -> Result<R, Error>,
    ) -> Result<R, Error> {
        self.change_with_chat(|control, _| apply(control))
    }

    fn change_with_chat<R, E: From<Error>>(
        &self,
        apply: impl FnOnce(&mut Control<T, A, C>, Option<&mut Chat>) -> Result<R, E>,
    ) -> Result<R, E> {
        self.change_with_handoff(|control, chat, _| apply(control, chat))
    }

    fn change_with_handoff<R, E: From<Error>>(
        &self,
        apply: impl FnOnce(
            &mut Control<T, A, C>,
            Option<&mut Chat>,
            &mut Option<Roster>,
        ) -> Result<R, E>,
    ) -> Result<R, E> {
        let (result, waiter, closed_control) = {
            let mut state = self.lock();
            let State {
                owner,
                chat,
                roster,
                ..
            } = &mut *state;
            let Owner::Open(control) = owner else {
                return Err(Error::Closed.into());
            };
            let before = control.snapshot().cursor();
            let mut next_roster = None;
            let result = apply(control, chat.as_deref_mut(), &mut next_roster);
            let after = control.snapshot();
            if after.view.phase != Phase::Ready {
                *roster = None;
            } else if after.context != before.context {
                // Publish the new context and its own baseline before waking readers.
                *roster = next_roster;
            }
            // A rejected operation may also retire the session during teardown.
            if after.view.phase == Phase::Closed {
                let closed = Owner::Closed(Box::new(Recovery::read(control)));
                let Owner::Open(control) = mem::replace(owner, closed) else {
                    unreachable!()
                };
                let retired = (control, chat.take());
                (result, state.waiter.take(), Some(retired))
            } else {
                let waiter = if before != after.cursor() {
                    // Even a rejected update can expire writes or change placement.
                    if let Some(chat) = chat {
                        chat.sync(control)
                            .expect("chat follows the same control across reconnect");
                    }
                    state.waiter.take()
                } else {
                    None
                };
                (result, waiter, None)
            }
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
        // As in explicit close, a destructor can wait for a host to observe shutdown.
        drop(closed_control);
        result
    }
}

impl<'a, B: Backend, D: Clock, A: AudioSource, C: Clock> Session<&'a RefCell<Driver<B, D>>, A, C> {
    /// Open only after the setup driver's Ready event. Release the poll borrow
    /// first and retain the driver to drain quit or collect a rejected handoff.
    /// Cancel an unbound attempt with [Driver::cancel_setup]. Once published,
    /// use [Session::close] to revoke capture and close the session.
    pub fn open_driver(
        driver: &'a RefCell<Driver<B, D>>,
        candidate: Context,
        keys: &impl KeyPort,
        audio: A,
        clock: C,
    ) -> Result<Self, Error> {
        Driver::ready(driver, candidate, keys, audio, clock).map(Self::open)
    }

    /// Like [Self::open_driver], with an optional completed visibility view.
    /// The returned outcome describes membership at the first issued cursor.
    pub fn open_driver_with_members(
        driver: &'a RefCell<Driver<B, D>>,
        candidate: Context,
        keys: &impl KeyPort,
        audio: A,
        clock: C,
        members: WelcomeMembers<impl FnMut(&str) -> Option<MemberId>>,
    ) -> Result<(Self, WelcomeOutcome), Error> {
        let WelcomeMembers {
            completed,
            local,
            lookup,
        } = members;
        let ready = Driver::ready_with_members(driver, candidate, keys, audio, clock, completed)?;
        let mut roster = None;
        let outcome = roster::publish_welcome(
            driver,
            &ready.control,
            &mut roster,
            ready.members,
            local,
            lookup,
        );
        Ok((Self::open_with_roster(ready.control, roster), outcome))
    }

    /// Bind the synchronized driver before publishing the new scope to subscribers.
    pub fn reconnect_driver(
        &self,
        driver: &RefCell<Driver<B, D>>,
        candidate: Context,
        keys: &impl KeyPort,
    ) -> Result<(), Error> {
        self.change_with_chat(|control, chat| match chat {
            Some(chat) => chat
                .reconnect_driver(control, driver, candidate, keys)
                .map(|_| ())
                .map_err(chat::control_error),
            None => Driver::reconnect(driver, candidate, keys, control),
        })
    }

    /// Bind the original driver and publish a fresh roster under the same lock.
    /// Chat resumes in the new scope and requires independent authorization.
    pub fn reconnect_driver_with_members(
        &self,
        driver: &RefCell<Driver<B, D>>,
        candidate: Context,
        keys: &impl KeyPort,
        members: WelcomeMembers<impl FnMut(&str) -> Option<MemberId>>,
    ) -> Result<WelcomeOutcome, Error> {
        let WelcomeMembers {
            completed,
            local,
            lookup,
        } = members;
        self.change_with_handoff(|control, chat, next_roster| {
            let admitted = match chat {
                Some(chat) => chat
                    .reconnect_driver_with_members(control, driver, candidate, keys, completed)
                    .map(|(_, admitted)| admitted)
                    .map_err(chat::control_error)?,
                None => {
                    Driver::reconnect_with_members(driver, candidate, keys, control, completed)?
                }
            };
            Ok(roster::publish_welcome(
                driver,
                control,
                next_roster,
                admitted,
                local,
                lookup,
            ))
        })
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
    /// On shutdown, [Error::Closed] ends the wait. Use [Session::recover] for
    /// the final snapshot and receipts once the session has closed.
    pub fn next_batch(&mut self, after: Cursor, limit: usize) -> NextBatch<'_, T, A, C> {
        NextBatch {
            session: self.session,
            after,
            limit: limit.min(MAX_BATCH_CHANGES).min(MAX_CHANGES_BY_BYTES),
            finished: false,
        }
    }

    /// Acknowledge a handled outcome, including one recovered after shutdown.
    /// While open, this also releases the matching chat attempt, even for an
    /// uncertain handoff with no control receipt.
    /// During teardown, retry [Error::Busy] once [Session::close] completes.
    pub fn acknowledge_receipt(&mut self, identity: ReceiptId) -> Result<(), Error> {
        let mut state = self.session.lock();
        let State { owner, chat, .. } = &mut *state;
        match owner {
            Owner::Open(control) => {
                let Some(chat) = chat else {
                    return control.acknowledge_receipt(identity);
                };
                if chat
                    .attempts()
                    .any(|attempt| attempt.identity() == identity)
                {
                    chat.acknowledge_attempt(control, identity)
                        .map_err(chat::control_error)?;
                } else {
                    control.acknowledge_receipt(identity)?;
                }
                // Every release can publish, including unrelated receipts.
                chat.sync(control).map(|_| ()).map_err(chat::control_error)
            }
            Owner::Closing { .. } => Err(Error::Busy),
            Owner::Closed(recovery) => recovery.acknowledge(identity),
        }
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
                Owner::Closing { .. } | Owner::Closed(_) => Poll::Ready(Err(Error::Closed)),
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
