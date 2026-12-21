//! One coalescing roster feed on an already validated muted placement.

use super::{MutedSnapshot, NamedRoom, VisibleMember, number};
use crate::{
    lab_policy::Placement,
    native::Error,
    projection::{RosterProjection, RosterProjector},
};
use std::{
    num::NonZeroU64 as Id,
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    sync::{Notify, watch},
    time::{Instant, MissedTickBehavior, interval, sleep_until},
};

const VIEW_CHECK: Duration = Duration::from_millis(50);

/// Immutable application view stamped with the exact observed SDK revision.
pub struct VerifiedSnapshot {
    revision: u64,
    deadline: Instant,
    view: MutedSnapshot,
}

impl VerifiedSnapshot {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn view(&self) -> &MutedSnapshot {
        &self.view
    }

    #[cfg(feature = "retained-ffi")]
    pub(crate) fn copy_current(&self) -> Option<MutedSnapshot> {
        // Copying a large roster can outlast the owner's absolute deadline.
        let copy = self.view.clone();
        (Instant::now() < self.deadline).then_some(copy)
    }
}

enum State {
    Pending,
    Live(Arc<VerifiedSnapshot>),
    Retired(Result<(), Error>),
}

/// Single reader. Dropping it retires the feed and wakes the owner.
pub struct Caller {
    feed: watch::Receiver<State>,
    stop: Stop,
}

/// May be used while the caller is waiting for an update.
#[derive(Clone)]
pub struct Stop(Weak<watch::Sender<State>>);

/// Producer endpoint, driven by the existing connection owner.
pub struct Owner(Arc<watch::Sender<State>>);

/// Read-only revision checks against the original feed. No snapshots or Stop
/// handles are retained or returned by the observer.
pub(crate) struct Observer(watch::Receiver<State>);

pub fn channel() -> (Caller, Owner) {
    let (feed, reader) = watch::channel(State::Pending);
    let feed = Arc::new(feed);
    let stop = Stop(Arc::downgrade(&feed));
    (Caller { feed: reader, stop }, Owner(feed))
}

impl Caller {
    pub fn stop_handle(&self) -> Stop {
        self.stop.clone()
    }

    /// Wait for the latest unread view. Intermediate views may coalesce.
    /// `None` is terminal. The owner receives the reason for retirement.
    pub async fn next(&mut self) -> Option<Arc<VerifiedSnapshot>> {
        if matches!(&*self.feed.borrow(), State::Retired(_)) {
            return None;
        }
        self.feed.changed().await.ok()?;
        if let State::Live(view) = &*self.feed.borrow_and_update() {
            if Instant::now() < view.deadline {
                return Some(Arc::clone(view));
            }
        } else {
            return None;
        }
        // Release the watch borrow before retiring an expired unread view.
        if let Some(feed) = self.stop.0.upgrade() {
            let _ = retire(&feed, Err(Error::Deadline));
        }
        None
    }
}

impl Observer {
    pub(crate) async fn wait_for_revision(
        &mut self,
        expected: u64,
        deadline: Instant,
    ) -> Result<(), Error> {
        loop {
            let (revision, expires) = self.revision(deadline)?;
            if let Some(revision) = revision {
                if revision == expected {
                    return Ok(());
                }
                if revision > expected {
                    return Err(Error::Scope);
                }
            }
            self.changed_before(expires).await?;
        }
    }

    pub(crate) async fn wait_for_loss(&mut self, expected: u64, deadline: Instant) {
        while let Ok((Some(revision), expires)) = self.revision(deadline) {
            if revision != expected || self.changed_before(expires).await.is_err() {
                break;
            }
        }
    }

    fn revision(&mut self, deadline: Instant) -> Result<(Option<u64>, Instant), Error> {
        let (revision, expires) = match &*self.0.borrow_and_update() {
            State::Pending => (None, deadline),
            State::Live(view) => (Some(view.revision), deadline.min(view.deadline)),
            State::Retired(result) => return Err(result.err().unwrap_or(Error::Closed)),
        };
        if Instant::now() >= expires {
            return Err(Error::Deadline);
        }
        Ok((revision, expires))
    }

    async fn changed_before(&mut self, deadline: Instant) -> Result<(), Error> {
        tokio::select! {
            biased;
            _ = sleep_until(deadline) => Err(Error::Deadline),
            changed = self.0.changed() => changed.map_err(|_| Error::Closed),
        }
    }
}

impl Drop for Caller {
    fn drop(&mut self) {
        if let Some(feed) = self.stop.0.upgrade() {
            let _ = retire(&feed, Err(Error::CallerDropped));
        }
    }
}

impl Stop {
    /// Clear any unread view and wake the owner and reader immediately.
    pub fn request(&self) {
        if let Some(feed) = self.0.upgrade() {
            let _ = retire(&feed, Ok(()));
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = retire(&self.0, Err(Error::Closed));
    }
}

fn retire(feed: &watch::Sender<State>, mut result: Result<(), Error>) -> Result<(), Error> {
    feed.send_if_modified(|state| {
        if let State::Retired(first) = state {
            result = *first;
            false
        } else {
            *state = State::Retired(result);
            true
        }
    });
    result
}

impl Owner {
    pub(crate) fn observe(&self) -> Observer {
        Observer(self.0.subscribe())
    }

    /// Poll on the runtime that owns the admitted SDK view. Pass the existing
    /// absolute deadline and keep driving until this returns. The existing
    /// owner remains responsible for SDK disconnect and clearing its UI state.
    /// Capture admission_revision at mute confirmation, before yielding.
    pub async fn run(
        self,
        placement: &Placement<'_>,
        handle: Id,
        admission_revision: u64,
        deadline: Instant,
    ) -> Result<(), Error> {
        let client = placement.client();
        let mut projector = RosterProjector::new(placement, handle);
        // A peer can join and mute within one fallback interval. Wake the
        // serialized owner for each SDK change without reading it in a callback.
        // If changes coalesce, drive still rejects any skipped revision.
        let changed = Arc::new(Notify::new());
        let wake = Arc::clone(&changed);
        client.on_view_changed(Arc::new(move |_| wake.notify_one()));
        let mut cadence = interval(VIEW_CHECK);
        cadence.set_missed_tick_behavior(MissedTickBehavior::Skip);
        self.drive(
            admission_revision,
            deadline,
            async || {
                tokio::select! {
                    _ = changed.notified() => {}
                    _ = cadence.tick() => {}
                }
            },
            || {
                let revision = client.view_revision();
                // Placement pins the verified local route, including the
                // emulator's host alias when that build explicitly allows it.
                (placement.current_muted_loopback() && client.view_revision() == revision)
                    .then_some(revision)
                    .ok_or(Error::Scope)
            },
            |revision| {
                let projected = projector.refresh().map_err(|_| Error::Scope)?;
                let view = named_view(&projected)?;
                (projected.revision() == revision && projected.current())
                    .then_some(view)
                    .ok_or(Error::Scope)
            },
        )
        .await
    }

    async fn drive(
        self,
        admission_revision: u64,
        deadline: Instant,
        mut pulse: impl AsyncFnMut(),
        mut revision: impl FnMut() -> Result<u64, Error>,
        mut refresh: impl FnMut(u64) -> Result<MutedSnapshot, Error>,
    ) -> Result<(), Error> {
        let mut life = self.0.subscribe();
        let mut previous: Option<(u64, i64)> = None;
        let result = async {
            loop {
                tokio::select! {
                    biased;
                    _ = life.wait_for(|state| matches!(state, State::Retired(_))) => break Ok(()),
                    _ = sleep_until(deadline) => break Err(Error::Deadline),
                    _ = pulse() => {}
                }
                let revision = revision()?;
                if let Some((last, _)) = previous {
                    if revision == last {
                        continue;
                    }
                    // Consumer coalescing is permitted only after projection.
                    // A skipped SDK revision may hide a departure or unmute.
                    if last.checked_add(1) != Some(revision) {
                        break Err(Error::Scope);
                    }
                } else if revision != admission_revision {
                    break Err(Error::Scope);
                }
                let view = refresh(revision)?;
                if !view.muted
                    || previous.is_some_and(|(_, local)| local != view.local)
                    || !view
                        .members
                        .iter()
                        .any(|member| member.id == view.local && member.channel == view.channel)
                {
                    break Err(Error::Scope);
                }
                if Instant::now() >= deadline {
                    break Err(Error::Deadline);
                }
                previous = Some((revision, view.local));
                let snapshot = Arc::new(VerifiedSnapshot {
                    revision,
                    deadline,
                    view,
                });
                if !self.0.send_if_modified(|state| {
                    if matches!(state, State::Retired(_)) {
                        return false;
                    }
                    *state = State::Live(snapshot);
                    true
                }) {
                    break Ok(());
                }
            }
        }
        .await;
        retire(&self.0, result)
    }
}

fn named_view(projected: &RosterProjection<'_>) -> Result<MutedSnapshot, Error> {
    let rooms = projected
        .rooms
        .iter()
        .map(|room| {
            let name = projected.names.get(&room.id).ok_or(Error::Tree)?;
            Ok(NamedRoom {
                id: number(room.id)?,
                parent: room.parent.map(number).transpose()?,
                name: name.as_str().to_owned(),
            })
        })
        .collect::<Result<_, Error>>()?;
    let members = projected
        .members
        .iter()
        .map(|member| {
            Ok(VisibleMember {
                id: number(member.id.0)?,
                channel: number(member.channel)?,
                name: member.name.as_str().to_owned(),
            })
        })
        .collect::<Result<_, Error>>()?;
    Ok(MutedSnapshot {
        rooms,
        members,
        local: number(projected.local.0)?,
        channel: number(projected.channel())?,
        muted: true, // The retained projector requires explicit self mute in both SDK views.
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tokio::{sync::mpsc, time::timeout};

    const LIMIT: Duration = Duration::from_secs(2);

    fn view(peer: i64) -> MutedSnapshot {
        MutedSnapshot {
            rooms: vec![NamedRoom {
                id: 7,
                parent: None,
                name: "Room".into(),
            }],
            members: vec![
                VisibleMember {
                    id: 1,
                    channel: 7,
                    name: "Self".into(),
                },
                VisibleMember {
                    id: peer,
                    channel: 7,
                    name: format!("Peer {peer}"),
                },
            ],
            local: 1,
            channel: 7,
            muted: true,
        }
    }

    async fn published(feed: &mut watch::Receiver<State>, revision: u64) {
        drop(
            feed.wait_for(
                |state| matches!(state, State::Live(snapshot) if snapshot.revision() == revision),
            )
            .await
            .unwrap(),
        );
    }

    #[tokio::test]
    async fn observer_detects_retirement_without_consuming_or_retaining_the_view() {
        let (mut caller, owner) = channel();
        let mut observer = owner.observe();
        let deadline = Instant::now() + LIMIT;
        let snapshot = Arc::new(VerifiedSnapshot {
            revision: 1,
            deadline,
            view: view(2),
        });
        let unread = Arc::downgrade(&snapshot);
        owner.0.send_replace(State::Live(snapshot));

        assert_eq!(observer.wait_for_revision(1, deadline).await, Ok(()));
        assert_eq!(caller.next().await.unwrap().revision(), 1);
        {
            let loss = observer.wait_for_loss(1, deadline);
            tokio::pin!(loss);
            tokio::select! {
                biased;
                () = &mut loss => panic!("observer lost a current revision"),
                () = std::future::ready(()) => {}
            }
            caller.stop_handle().request();
            timeout(LIMIT, loss).await.unwrap();
        }
        assert_eq!(
            observer.wait_for_revision(1, deadline).await,
            Err(Error::Closed)
        );
        assert!(unread.upgrade().is_none());
        assert!(caller.next().await.is_none());
    }

    #[tokio::test]
    async fn observer_rejects_gaps_and_expiry_without_retiring_the_feed() {
        let (_caller, owner) = channel();
        let mut observer = owner.observe();
        let deadline = Instant::now() + LIMIT;
        owner.0.send_replace(State::Live(Arc::new(VerifiedSnapshot {
            revision: 3,
            deadline,
            view: view(2),
        })));
        assert_eq!(
            observer.wait_for_revision(2, deadline).await,
            Err(Error::Scope)
        );
        observer.wait_for_loss(2, deadline).await;

        owner.0.send_replace(State::Live(Arc::new(VerifiedSnapshot {
            revision: 4,
            deadline: Instant::now(),
            view: view(2),
        })));
        assert_eq!(
            observer.wait_for_revision(4, deadline).await,
            Err(Error::Deadline)
        );
        observer.wait_for_loss(4, deadline).await;
        assert!(matches!(&*owner.0.borrow(), State::Live(_)));
    }

    #[tokio::test]
    async fn rejects_change_between_admission_and_initial_projection() {
        let (mut caller, owner) = channel();
        let result = owner
            .drive(
                1,
                Instant::now() + LIMIT,
                async || {},
                || Ok(3),
                |_| panic!("must reject a gap before projection"),
            )
            .await;
        assert_eq!(result, Err(Error::Scope));
        assert!(caller.next().await.is_none());
    }

    #[cfg(feature = "retained-ffi")]
    #[test]
    fn binding_copy_rejects_a_view_that_expired_after_read() {
        let mut snapshot = VerifiedSnapshot {
            revision: 1,
            deadline: Instant::now() + LIMIT,
            view: view(2),
        };
        assert_eq!(snapshot.copy_current().unwrap().members.len(), 2);
        snapshot.deadline = Instant::now();
        assert!(snapshot.copy_current().is_none());
    }

    #[tokio::test]
    async fn expired_unread_view_retires_even_when_owner_is_idle() {
        let (mut caller, owner) = channel();
        owner.0.send_replace(State::Live(Arc::new(VerifiedSnapshot {
            revision: 1,
            deadline: Instant::now(),
            view: view(2),
        })));
        assert!(caller.next().await.is_none());
        assert!(matches!(
            &*owner.0.borrow(),
            State::Retired(Err(Error::Deadline))
        ));
        assert!(caller.next().await.is_none());
    }

    #[tokio::test]
    async fn replacement_coalesces_and_self_loss_clears_an_unread_view() {
        let (mut caller, owner) = channel();
        let mut observed = caller.feed.clone();
        let (tick, mut pulses) = mpsc::channel(1);
        let revision = Cell::new(1);
        let driver = owner.drive(
            1,
            Instant::now() + LIMIT * 2,
            async || {
                pulses.recv().await.unwrap();
            },
            || Ok(revision.get()),
            |revision| {
                let mut snapshot = view(revision as i64 + 1);
                if revision == 5 {
                    snapshot.members.remove(0);
                }
                Ok(snapshot)
            },
        );
        let consumer = async {
            tick.send(()).await.unwrap();
            let first = caller.next().await.unwrap();
            assert_eq!(first.revision(), 1);
            for next in 2..=3 {
                revision.set(next);
                tick.send(()).await.unwrap();
                published(&mut observed, next).await;
            }
            let latest = caller.next().await.unwrap();
            assert_eq!(latest.revision(), 3);
            assert_eq!(first.view().members[1].id, 2);
            assert_eq!(latest.view().members[1].id, 4);
            assert_eq!(latest.view().local, first.view().local);
            assert_eq!(latest.view().members[0].channel, latest.view().channel);
            assert!(latest.view().muted);

            revision.set(4);
            tick.send(()).await.unwrap();
            published(&mut observed, 4).await;
            revision.set(5);
            tick.send(()).await.unwrap();
        };
        let (result, ()) = timeout(LIMIT, async { tokio::join!(driver, consumer) })
            .await
            .unwrap();
        assert_eq!(result, Err(Error::Scope));
        assert!(caller.next().await.is_none());
    }

    #[tokio::test]
    async fn stop_before_first_read_discards_the_view_and_wakes_idle_owner() {
        let (mut caller, owner) = channel();
        let mut observed = caller.feed.clone();
        let (tick, mut pulses) = mpsc::channel(1);
        tick.send(()).await.unwrap();
        let driver = owner.drive(
            1,
            Instant::now() + LIMIT * 2,
            async || {
                pulses.recv().await.unwrap();
            },
            || Ok(1),
            |_| Ok(view(2)),
        );
        let consumer = async {
            published(&mut observed, 1).await;
            caller.stop_handle().request();
            assert!(caller.next().await.is_none());
            assert!(caller.next().await.is_none());
        };
        let (result, ()) = timeout(LIMIT, async { tokio::join!(driver, consumer) })
            .await
            .unwrap();
        assert_eq!(result, Ok(()));
        drop(tick);
    }

    #[tokio::test]
    async fn idle_consumer_departure_retires_the_feed() {
        let (caller, owner) = channel();
        let mut observed = caller.feed.clone();
        let (tick, mut pulses) = mpsc::channel(1);
        tick.send(()).await.unwrap();
        let driver = owner.drive(
            1,
            Instant::now() + LIMIT * 2,
            async || {
                pulses.recv().await.unwrap();
            },
            || Ok(1),
            |_| Ok(view(2)),
        );
        let consumer = async move {
            published(&mut observed, 1).await;
            drop(caller);
        };
        let (result, ()) = timeout(LIMIT, async { tokio::join!(driver, consumer) })
            .await
            .unwrap();
        assert_eq!(result, Err(Error::CallerDropped));
        drop(tick);
    }

    #[tokio::test]
    async fn rejects_mute_loss_and_missed_revisions() {
        for (next, expected_refresh) in [(2, 2), (3, 1)] {
            let (mut caller, owner) = channel();
            let (tick, mut pulses) = mpsc::channel(2);
            tick.send(()).await.unwrap();
            tick.send(()).await.unwrap();
            let revision = Cell::new(1);
            let refreshed = Cell::new(0);
            let result = timeout(
                LIMIT,
                owner.drive(
                    1,
                    Instant::now() + LIMIT * 2,
                    async || {
                        pulses.recv().await.unwrap();
                    },
                    || Ok(revision.replace(next)),
                    |revision| {
                        refreshed.set(revision);
                        let mut view = view(2);
                        view.muted = revision == 1;
                        Ok(view)
                    },
                ),
            )
            .await
            .unwrap();
            assert_eq!(result, Err(Error::Scope));
            assert_eq!(refreshed.get(), expected_refresh);
            assert!(caller.next().await.is_none());
            drop(tick);
        }
    }
}
