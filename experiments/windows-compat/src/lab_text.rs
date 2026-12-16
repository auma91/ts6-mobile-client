//! Passive callback evidence for two disposable, already admitted SDK clients.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use ts6_session::chat::MAX_TEXT_BYTES;
use tsclient_rs::{Client, ClientStatus, ClientType, Event, TextMessageTarget, ViewStatus};
use zeroize::Zeroizing;

const MAX_UID_BYTES: usize = 128;
const MAX_CALLBACKS: u8 = 32;
const QUIET: Duration = Duration::from_millis(250);
const MAX_DRAIN: Duration = Duration::from_secs(2);
const CHECK_INTERVAL: Duration = Duration::from_millis(10);

pub struct Member<'a> {
    pub uid: &'a str,
    pub slot: i32,
    pub session: u64,
    pub revision: u64,
    pub synthetic_text: &'a str,
}

/// The caller independently confirms that channel text access is restricted to
/// these two participants throughout the observation. Both SDK views must agree.
pub struct ConfirmedAudience<'a> {
    pub channel: u64,
    pub members: [Member<'a>; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    InvalidAudience,
    ScopeChanged,
    Expired,
    UnexpectedCallback,
    Duplicate,
    Missing,
    DrainLimit,
    Unavailable,
}

/// One matching peer callback per receiver during the observed interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Evidence(());

struct Expected {
    slot: i32,
    uid: Zeroizing<String>,
    text: Zeroizing<String>,
}

impl From<&Member<'_>> for Expected {
    fn from(member: &Member<'_>) -> Self {
        Self {
            slot: member.slot,
            uid: Zeroizing::new(member.uid.to_owned()),
            text: Zeroizing::new(member.synthetic_text.to_owned()),
        }
    }
}

struct Inbox {
    channel: u64,
    deadline: Instant,
    local: Expected,
    peer: Expected,
    last: Instant,
    count: u8,
    seen: Result<bool, Stop>,
}

impl Inbox {
    fn record(&mut self, mode: i32, target: u64, slot: i32, uid: &str, text: &str) {
        let Ok(seen) = self.seen else { return };
        self.last = Instant::now();
        if self.last >= self.deadline {
            self.seen = Err(Stop::Expired);
            return;
        }
        if self.count == MAX_CALLBACKS {
            self.seen = Err(Stop::DrainLimit);
            return;
        }
        self.count += 1;
        let matches = |expected: &Expected| {
            slot == expected.slot && uid == expected.uid.as_str() && text == expected.text.as_str()
        };
        // The SDK can omit the target ID for current-channel text. The bound
        // live view supplies that channel, with the revision checked at finish.
        self.seen = if mode != i32::from(TextMessageTarget::Channel)
            || (target != 0 && target != self.channel)
        {
            Err(Stop::UnexpectedCallback)
        } else if matches(&self.local) {
            Ok(seen)
        } else if !matches(&self.peer) {
            Err(Stop::UnexpectedCallback)
        } else if seen {
            Err(Stop::Duplicate)
        } else {
            Ok(true)
        };
    }
}

// One admission counter for both inboxes. Enter before waiting for either
// lock. The only terminal transition seals both sides together when idle.
#[derive(Default)]
struct Callbacks(AtomicUsize);

struct InFlight<'a>(&'a Callbacks);

impl Callbacks {
    fn enter(&self) -> Option<InFlight<'_>> {
        self.0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
            .ok()?;
        Some(InFlight(self))
    }

    fn admit_or_report(&self, late: &dyn Fn()) -> Option<InFlight<'_>> {
        self.enter().or_else(|| {
            late();
            None
        })
    }

    fn seal_if_idle(&self) -> bool {
        self.0
            .compare_exchange(0, usize::MAX, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    // Both inboxes are already locked. A callback can have entered before
    // either lock was taken and still be waiting to record a duplicate.
    // Order this synchronous poll against callback entry before handing off.
    fn poll_if_idle<T>(&self, poll: impl FnOnce() -> T) -> Result<T, Stop> {
        self.0
            .compare_exchange(0, 0, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Stop::Unavailable)?;
        Ok(poll())
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        (self.0).0.fetch_sub(1, Ordering::Release);
    }
}

struct Receiver<'a> {
    client: &'a Client,
    session: u64,
    revision: u64,
    slot: i32,
    inbox: Arc<Mutex<Option<Inbox>>>,
}

impl Receiver<'_> {
    fn current(&self, channel: u64) -> bool {
        self.client.status() == ClientStatus::Connected
            && self.client.session() == self.session
            && self.client.view_status() == ViewStatus::Live
            && self.client.client_id() == self.slot
            && self.client.channel_id() == channel
            && self.client.view_revision() == self.revision
    }

    fn subscribe(&self, callbacks: Arc<Callbacks>, late: Arc<dyn Fn() + Send + Sync>) {
        let inbox = Arc::downgrade(&self.inbox);
        self.client.on_text_message(Arc::new(move |event| {
            let Some(_active) = callbacks.admit_or_report(late.as_ref()) else {
                return;
            };
            let Some(inbox) = inbox.upgrade() else { return };
            let Ok(mut inbox) = inbox.lock() else { return };
            let Some(inbox) = inbox.as_mut() else { return };
            if let Event::TextMessage(message) = event {
                let text = Zeroizing::new(message.message);
                inbox.record(
                    message.target_mode,
                    message.target_id,
                    message.invoker_id,
                    &message.invoker_uid,
                    text.as_str(),
                );
            } else if inbox.seen.is_ok() {
                inbox.seen = Err(Stop::UnexpectedCallback);
            }
        }));
    }
}

pub struct Pair<'a> {
    revoked: tsclient_rs::AbortSignal,
    callbacks: Arc<Callbacks>,
    receivers: [Receiver<'a>; 2],
    channel: u64,
    deadline: Instant,
}

// Use the same lock order as finish. Hold both guards through exactly one
// synchronous poll. Never retain them across Pending or call an inbox handler.
fn with_inboxes<T>(
    left: &Mutex<Option<Inbox>>,
    right: &Mutex<Option<Inbox>>,
    poll: impl FnOnce() -> T,
) -> Result<T, Stop> {
    let a = left.lock().map_err(|_| Stop::Unavailable)?;
    let b = right.lock().map_err(|_| Stop::Unavailable)?;
    a.as_ref().ok_or(Stop::Unavailable)?.seen?;
    b.as_ref().ok_or(Stop::Unavailable)?.seen?;
    Ok(poll())
}

impl<'a> Pair<'a> {
    /// Bind each receiver once, before either synthetic message is sent. Use a
    /// fresh SDK client for each receiver and drop the pair on consent loss.
    pub fn bind(
        clients: [&'a Client; 2],
        audience: &ConfirmedAudience<'_>,
        deadline: Instant,
    ) -> Result<Self, Stop> {
        Self::bind_monitored(clients, audience, deadline, Arc::new(|| {}))
    }

    /// Keep detecting callbacks after the successful drain, even if already
    /// scheduled when the original receiver pair is dropped. The hook must
    /// be nonblocking and must not retain messages or SDK clients.
    pub fn bind_monitored(
        clients: [&'a Client; 2],
        audience: &ConfirmedAudience<'_>,
        deadline: Instant,
        late: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, Stop> {
        let channel = audience.channel;
        let [left, right] = &audience.members;
        if channel == 0
            || std::ptr::eq(clients[0], clients[1])
            || left.uid == right.uid
            || left.slot == right.slot
            || left.synthetic_text == right.synthetic_text
            || audience.members.iter().any(|m| {
                m.slot <= 0
                    || m.session == 0
                    || m.uid.is_empty()
                    || m.uid.len() > MAX_UID_BYTES
                    || m.synthetic_text.is_empty()
                    || m.synthetic_text.len() > MAX_TEXT_BYTES
                    || m.synthetic_text.contains('\0')
            })
        {
            return Err(Stop::InvalidAudience);
        }
        let receivers = std::array::from_fn(|index| {
            let local = &audience.members[index];
            Receiver {
                client: clients[index],
                session: local.session,
                revision: local.revision,
                slot: local.slot,
                inbox: Arc::new(Mutex::new(Some(Inbox {
                    channel,
                    deadline,
                    local: local.into(),
                    peer: (&audience.members[1 - index]).into(),
                    last: Instant::now(),
                    count: 0,
                    seen: Ok(false),
                }))),
            }
        });
        let pair = Self {
            revoked: tsclient_rs::AbortSignal::new(),
            callbacks: Arc::default(),
            receivers,
            channel,
            deadline,
        };
        pair.check()?;
        for (client, local) in clients.into_iter().zip(&audience.members) {
            let rows = client.clients_in(channel);
            if client.uid() != local.uid
                || rows.len() != 2
                || !audience.members.iter().all(|member| {
                    rows.iter().any(|row| {
                        row.id == member.slot
                            && row.channel_id == channel
                            && row.r#type == i32::from(ClientType::Voice)
                            && row.uid.as_deref() == Some(member.uid)
                    })
                })
            {
                return Err(Stop::InvalidAudience);
            }
        }
        pair.check()?;
        for receiver in &pair.receivers {
            receiver.subscribe(pair.callbacks.clone(), late.clone());
        }
        pair.check()?;
        Ok(pair)
    }

    pub fn cancellation(&self) -> tsclient_rs::AbortSignal {
        self.revoked.clone()
    }

    fn check(&self) -> Result<(), Stop> {
        if self.revoked.is_aborted() {
            return Err(Stop::ScopeChanged);
        }
        if Instant::now() >= self.deadline {
            return Err(Stop::Expired);
        }
        self.receivers
            .iter()
            .all(|r| r.current(self.channel))
            .then_some(())
            .ok_or(Stop::ScopeChanged)
    }

    /// Check both clients before polling an SDK operation, including after
    /// a throttle wait. Never allow a prior observer failure to authorize a send.
    pub async fn guard<T>(&self, operation: impl Future<Output = T>) -> Result<T, Stop> {
        tokio::pin!(operation);
        std::future::poll_fn(|cx| {
            self.check()?;
            let [left, right] = &self.receivers;
            with_inboxes(&left.inbox, &right.inbox, || {
                self.check()?;
                self.callbacks
                    .poll_if_idle(|| operation.as_mut().poll(cx).map(Ok))?
            })?
        })
        .await
    }

    /// Keep both filters active through a bounded quiet window. Evidence covers
    /// callbacks observed before sealing. The SDK may deliver later callbacks.
    pub async fn finish(self) -> Result<Evidence, Stop> {
        let started = Instant::now();
        let [left, right] = &self.receivers;
        loop {
            self.check()?;
            {
                let mut left = left.inbox.lock().map_err(|_| Stop::Unavailable)?;
                let mut right = right.inbox.lock().map_err(|_| Stop::Unavailable)?;
                let a = left.as_ref().ok_or(Stop::Unavailable)?;
                let b = right.as_ref().ok_or(Stop::Unavailable)?;
                let both_seen = (a.seen?, b.seen?) == (true, true);
                let now = Instant::now();
                if now >= self.deadline {
                    return Err(Stop::Expired);
                }
                if now.duration_since(started) >= MAX_DRAIN {
                    return Err(if both_seen {
                        Stop::DrainLimit
                    } else {
                        Stop::Missing
                    });
                }
                if both_seen
                    && now.duration_since(started.max(a.last).max(b.last)) >= QUIET
                    && self.callbacks.seal_if_idle()
                {
                    *left = None;
                    *right = None;
                    break;
                }
            }
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
        self.check()?;
        Ok(Evidence(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_inboxes_are_locked_during_handoff_and_rechecked_on_resume() {
        let left = Mutex::new(Some(inbox()));
        let right = Mutex::new(Some(inbox()));
        with_inboxes(&left, &right, || {
            assert!(left.try_lock().is_err());
            assert!(right.try_lock().is_err());
        })
        .unwrap();
        left.lock().unwrap().as_mut().unwrap().seen = Err(Stop::UnexpectedCallback);
        assert_eq!(
            with_inboxes(&left, &right, || panic!("unexpected handoff")),
            Err::<(), _>(Stop::UnexpectedCallback)
        );
    }

    #[test]
    fn a_callback_waiting_to_record_blocks_handoff() {
        let callbacks = Callbacks::default();
        let left = Mutex::new(Some(inbox()));
        let right = Mutex::new(Some(inbox()));
        let waiting = callbacks.enter().unwrap();
        let blocked = with_inboxes(&left, &right, || {
            assert!(right.try_lock().is_err());
            callbacks.poll_if_idle(|| panic!("resumed with callback outstanding"))
        })
        .unwrap();
        assert_eq!(blocked, Err::<(), _>(Stop::Unavailable));
        drop(waiting);
        assert_eq!(callbacks.poll_if_idle(|| 1), Ok(1));
        assert!(callbacks.seal_if_idle());
        assert!(callbacks.poll_if_idle(|| ()).is_err());
    }

    #[test]
    fn a_duplicate_waiting_for_a_lock_prevents_sealing() {
        let callbacks = Callbacks::default();
        let channel = i32::from(TextMessageTarget::Channel);
        let inbox = Mutex::new(inbox());
        let mut reading = inbox.lock().unwrap();
        reading.record(channel, 5, 2, "peer", "synthetic right");
        let waiting = callbacks.enter().unwrap();
        assert_eq!(reading.seen, Ok(true));
        assert!(!callbacks.seal_if_idle());
        drop(reading);
        inbox
            .lock()
            .unwrap()
            .record(channel, 5, 2, "peer", "synthetic right");
        drop(waiting);
        assert_eq!(inbox.lock().unwrap().seen, Err(Stop::Duplicate));
        assert!(callbacks.seal_if_idle());
        let late = std::cell::Cell::new(false);
        assert!(callbacks.admit_or_report(&|| late.set(true)).is_none());
        assert!(late.get());
    }

    fn inbox() -> Inbox {
        let expected = |slot, uid: &str, text: &str| Expected {
            slot,
            uid: Zeroizing::new(uid.to_owned()),
            text: Zeroizing::new(text.to_owned()),
        };
        Inbox {
            channel: 5,
            deadline: Instant::now() + Duration::from_secs(5),
            local: expected(1, "local", "synthetic left"),
            peer: expected(2, "peer", "synthetic right"),
            last: Instant::now(),
            count: 0,
            seen: Ok(false),
        }
    }

    #[test]
    fn only_exact_local_echo_is_ignored() {
        let channel = i32::from(TextMessageTarget::Channel);
        let mut observer = inbox();
        observer.record(channel, 0, 1, "local", "synthetic left");
        assert_eq!(observer.seen, Ok(false));
        for (mode, room, slot, uid, text) in [
            (channel, 6, 2, "peer", "synthetic right"),
            (0, 5, 2, "peer", "synthetic right"),
            (channel, 5, 3, "peer", "synthetic right"),
            (channel, 5, 2, "other", "synthetic right"),
            (channel, 5, 2, "peer", "synthetic left"),
            (channel, 5, 1, "local", "synthetic right"),
        ] {
            let mut observer = inbox();
            observer.record(mode, room, slot, uid, text);
            observer.record(channel, 5, 2, "peer", "synthetic right");
            assert_eq!(observer.seen, Err(Stop::UnexpectedCallback));
        }
    }

    #[test]
    fn duplicate_after_receipt_is_latched_through_drain() {
        let channel = i32::from(TextMessageTarget::Channel);
        let mut observer = inbox();
        observer.record(channel, 5, 2, "peer", "synthetic right");
        assert_eq!(observer.seen, Ok(true));
        observer.record(channel, 5, 1, "local", "synthetic left");
        observer.record(channel, 0, 2, "peer", "synthetic right");
        observer.record(channel, 5, 1, "local", "synthetic left");
        assert_eq!(observer.seen, Err(Stop::Duplicate));
    }
}
