//! Rust control for one retained, capture-closed compatibility attempt.

use super::{
    AdmissionStage, Attempt, End, LocalProfile, LocalRoute, Owner, RetainedChat, interactive,
};
#[cfg(feature = "retained-ffi")]
use crate::admitted::MutedSnapshot;
use crate::admitted::updates::{self, VerifiedSnapshot};
use std::sync::Arc;
use tokio::sync::Mutex;
use tsclient_rs::AbortSignal;

/// One reader consumes successive views. Stop can run independently of the
/// reader and of the worker join. Reconnect requires a fresh attempt after a
/// verified release.
#[cfg_attr(feature = "retained-ffi", derive(uniffi::Object))]
pub struct RetainedAttempt {
    attempt: Attempt,
    reader: Mutex<updates::Caller>,
    feed_stop: updates::Stop,
    chat_stop: Option<Arc<AbortSignal>>,
}

#[cfg(feature = "retained-ffi")]
#[derive(uniffi::Record)]
pub struct RetainedUpdate {
    pub revision: u64,
    pub snapshot: MutedSnapshot,
}

impl RetainedAttempt {
    /// Start one attempt on the same numeric loopback route as the muted owner.
    pub fn open_muted(profile: LocalProfile) -> Option<Self> {
        Self::open_on(LocalRoute::Loopback, profile)
    }

    /// Explicit private opt-in on the numeric loopback owner.
    pub fn open_interactive(profile: LocalProfile) -> Option<(Self, RetainedChat)> {
        Self::open_interactive_on(LocalRoute::Loopback, profile, None, None)
    }

    pub(super) fn open_interactive_on(
        route: LocalRoute,
        profile: LocalProfile,
        admission_stage: Option<AdmissionStage>,
        setup_retirement: Option<interactive::SetupRetirement>,
    ) -> Option<(Self, RetainedChat)> {
        let (reader, owner) = updates::channel();
        let (chat, mut owner) = interactive::channel(owner, reader.stop_handle());
        owner.setup_retirement = setup_retirement;
        let attempt = Attempt::spawn_owner(
            route,
            profile,
            Owner::Interactive(owner, admission_stage),
            None,
            None,
        )?;
        let mut retained = Self::new(attempt, reader);
        retained.chat_stop = Some(chat.stop_signal());
        Some((retained, chat))
    }

    pub(super) fn open_on(route: LocalRoute, profile: LocalProfile) -> Option<Self> {
        let (reader, owner) = updates::channel();
        let attempt = Attempt::spawn_owner(route, profile, Owner::Retained(owner), None, None)?;
        Some(Self::new(attempt, reader))
    }

    fn new(attempt: Attempt, reader: updates::Caller) -> Self {
        let feed_stop = reader.stop_handle();
        Self {
            attempt,
            reader: Mutex::new(reader),
            feed_stop,
            chat_stop: None,
        }
    }

    fn revoke_chat(&self) {
        if let Some(cancel) = &self.chat_stop
            && !cancel.is_aborted()
        {
            cancel.abort();
        }
    }

    /// Read the latest unread verified view. Intermediate views may coalesce.
    /// Use one consumer and call serially. On `None`, clear the displayed view
    /// and await the end.
    pub async fn next_snapshot(&self) -> Option<Arc<VerifiedSnapshot>> {
        let view = self.reader.lock().await.next().await?;
        self.attempt.current_view(view)
    }
}

#[cfg(feature = "retained-ffi")]
impl RetainedAttempt {
    fn read_update(&self) -> Option<RetainedUpdate> {
        use tokio::runtime::{Builder, Handle};

        if Handle::try_current().is_ok() {
            return None;
        }
        let runtime = Builder::new_current_thread().build().ok()?;
        let view = runtime.block_on(self.next_snapshot())?;
        let update = RetainedUpdate {
            revision: view.revision(),
            snapshot: view.copy_current()?,
        };
        self.attempt.current_view(update)
    }
}

#[cfg(feature = "retained-ffi")]
#[uniffi::export]
impl RetainedAttempt {
    /// Call serially on a foreign worker thread outside any Tokio runtime.
    /// On `None`, clear the displayed view and await the end.
    pub fn await_next(&self) -> Option<RetainedUpdate> {
        let update = self.read_update();
        if update.is_none() {
            self.request_stop();
        }
        update
    }
}

#[cfg_attr(feature = "retained-ffi", uniffi::export)]
impl RetainedAttempt {
    /// Retire the reader immediately and cancel setup or the admitted feed.
    pub fn request_stop(&self) {
        self.revoke_chat();
        self.attempt.request_stop();
        self.feed_stop.request();
    }

    /// Join once on a blocking thread. Only this call reports SDK teardown.
    pub fn await_end(&self) -> End {
        self.attempt.await_end()
    }
}

impl Drop for RetainedAttempt {
    fn drop(&mut self) {
        self.revoke_chat();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        admitted::chat::ChatControlError,
        local::{Lifetime, run, verify_shutdown},
    };
    use std::{
        future::ready,
        num::{NonZeroU16, NonZeroU64},
        pin::pin,
        sync::{Mutex as StdMutex, atomic::AtomicBool, mpsc},
        task::{Context, Poll, Waker},
        thread,
        time::Duration,
    };
    use tokio::{runtime::Builder, sync::oneshot, time::timeout};
    use tsclient_rs::{ClientStatus, Error};
    use zeroize::Zeroizing;

    const LIMIT: Duration = Duration::from_secs(2);

    fn pending_attempt() -> (RetainedAttempt, updates::Owner, oneshot::Receiver<()>) {
        let (reader, owner) = updates::channel();
        let (stop, cancelled) = oneshot::channel();
        let attempt = Attempt {
            stop: StdMutex::new(Some(stop)),
            ready: StdMutex::new(None),
            ready_stopped: Default::default(),
            chat: None,
            #[cfg(feature = "lab-speech")]
            voice: None,
            worker: StdMutex::new(None),
            retired: Arc::new(AtomicBool::new(false)),
        };
        (RetainedAttempt::new(attempt, reader), owner, cancelled)
    }

    fn pending_interactive_attempt() -> (
        RetainedAttempt,
        RetainedChat,
        interactive::Owner,
        oneshot::Receiver<()>,
    ) {
        let (mut attempt, roster, cancelled) = pending_attempt();
        let (chat, owner) = interactive::channel(roster, attempt.feed_stop.clone());
        attempt.chat_stop = Some(chat.stop_signal());
        (attempt, chat, owner, cancelled)
    }

    #[cfg(feature = "retained-ffi")]
    #[test]
    fn stop_wakes_blocked_binding_read() {
        let (attempt, _owner, mut cancelled) = pending_attempt();
        let attempt = Arc::new(attempt);
        let (send, result) = mpsc::channel();
        let reader = thread::spawn({
            let attempt = Arc::clone(&attempt);
            move || send.send(attempt.await_next().is_none()).unwrap()
        });

        let deadline = std::time::Instant::now() + LIMIT;
        while attempt.reader.try_lock().is_ok() {
            assert!(std::time::Instant::now() < deadline, "read never blocked");
            thread::yield_now();
        }
        assert!(matches!(result.try_recv(), Err(mpsc::TryRecvError::Empty)));

        let stopper = thread::spawn({
            let attempt = Arc::clone(&attempt);
            move || attempt.request_stop()
        });
        assert!(result.recv_timeout(LIMIT).unwrap());
        reader.join().unwrap();
        stopper.join().unwrap();
        assert!(cancelled.try_recv().is_ok());
        assert!(attempt.await_next().is_none());
    }

    #[cfg(feature = "retained-ffi")]
    #[tokio::test]
    async fn binding_read_rejects_nested_runtime_and_stops_the_owner() {
        let (attempt, _owner, mut cancelled) = pending_attempt();
        assert!(attempt.await_next().is_none());
        assert!(cancelled.try_recv().is_ok());
        assert!(attempt.next_snapshot().await.is_none());
    }

    #[tokio::test]
    async fn stop_before_admission_wakes_a_pending_read_and_cancels_setup() {
        let (attempt, owner, cancelled) = pending_attempt();
        let read = attempt.next_snapshot();
        tokio::pin!(read);
        tokio::select! {
            biased;
            _ = &mut read => panic!("pending feed ended before stop"),
            _ = ready(()) => {}
        }

        attempt.request_stop();
        attempt.request_stop();
        assert!(timeout(LIMIT, read).await.unwrap().is_none());

        let profile = LocalProfile {
            port: NonZeroU16::MIN,
            room: NonZeroU64::MIN,
            expected_server: Zeroizing::new(String::new()),
            password: Zeroizing::new(String::new()),
        };
        let result = run(
            LocalRoute::Loopback,
            profile,
            Owner::Retained(owner),
            cancelled,
            Lifetime(attempt.attempt.retired.clone()),
        )
        .await;
        assert_eq!(result, End::Stopped);
        assert!(
            timeout(LIMIT, attempt.next_snapshot())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn stop_retires_pending_interactive_waits_without_affecting_a_fresh_attempt() {
        let (attempt, mut chat, owner, mut cancelled) = pending_interactive_attempt();
        let (fresh, mut fresh_chat, fresh_owner, mut fresh_cancelled) =
            pending_interactive_attempt();
        let mut cx = Context::from_waker(Waker::noop());
        let mut roster = pin!(attempt.next_snapshot());
        let mut fresh_roster = pin!(fresh.next_snapshot());
        let mut fresh_proof = pin!(fresh_chat.await_pair_proof());

        {
            let mut proof = pin!(chat.await_pair_proof());
            assert!(roster.as_mut().poll(&mut cx).is_pending());
            assert!(proof.as_mut().poll(&mut cx).is_pending());
            assert!(fresh_roster.as_mut().poll(&mut cx).is_pending());
            assert!(fresh_proof.as_mut().poll(&mut cx).is_pending());

            attempt.request_stop();

            assert!(matches!(roster.as_mut().poll(&mut cx), Poll::Ready(None)));
            assert_eq!(
                proof.as_mut().poll(&mut cx),
                Poll::Ready(Err(ChatControlError::Stopped))
            );
            cancelled.try_recv().unwrap();
        }

        assert_eq!(chat.supply_peer([1; 32]), Err(ChatControlError::Stopped));
        assert!(fresh_roster.as_mut().poll(&mut cx).is_pending());
        assert!(fresh_proof.as_mut().poll(&mut cx).is_pending());
        assert_eq!(
            fresh_cancelled.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        );
        drop((owner, fresh_owner));
    }

    #[tokio::test]
    async fn dropping_retained_attempt_revokes_chat_while_publishers_are_held() {
        let (attempt, mut chat, owner, mut cancelled) = pending_interactive_attempt();
        let (fresh, mut fresh_chat, fresh_owner, mut fresh_cancelled) =
            pending_interactive_attempt();
        let mut cx = Context::from_waker(Waker::noop());
        let mut fresh_roster = pin!(fresh.next_snapshot());
        let mut fresh_proof = pin!(fresh_chat.await_pair_proof());

        assert!(fresh_roster.as_mut().poll(&mut cx).is_pending());
        assert!(fresh_proof.as_mut().poll(&mut cx).is_pending());

        {
            let mut proof = pin!(chat.await_pair_proof());
            assert!(proof.as_mut().poll(&mut cx).is_pending());

            drop(attempt);

            assert_eq!(
                proof.as_mut().poll(&mut cx),
                Poll::Ready(Err(ChatControlError::Stopped))
            );
            cancelled.try_recv().unwrap();
        }

        assert_eq!(chat.supply_peer([1; 32]), Err(ChatControlError::Stopped));
        assert!(matches!(
            pin!(chat.await_ready()).as_mut().poll(&mut cx),
            Poll::Ready(Err(ChatControlError::Stopped))
        ));
        assert!(fresh_roster.as_mut().poll(&mut cx).is_pending());
        assert!(fresh_proof.as_mut().poll(&mut cx).is_pending());
        assert_eq!(
            fresh_cancelled.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        );
        drop((owner, fresh_owner));
    }

    #[test]
    fn feed_retirement_precedes_the_joined_shutdown_result() {
        let (attempt, owner, _cancelled) = pending_attempt();
        let (release, teardown) = mpsc::channel();
        let worker = thread::spawn(move || {
            drop(owner);
            teardown.recv().unwrap();
            End::UnverifiedRelease
        });
        let runtime = Builder::new_current_thread().enable_time().build().unwrap();
        let view = runtime.block_on(async { timeout(LIMIT, attempt.next_snapshot()).await });
        assert!(view.unwrap().is_none());
        assert!(!worker.is_finished());
        *attempt.attempt.worker.lock().unwrap() = Some(worker);
        release.send(()).unwrap();
        assert_eq!(attempt.await_end(), End::UnverifiedRelease);
    }

    #[tokio::test]
    async fn shutdown_requires_both_disconnect_success_and_disconnected_status() {
        for (disconnect, status, expected) in [
            (Ok(()), ClientStatus::Disconnected, End::Stopped),
            (Ok(()), ClientStatus::Connected, End::UnverifiedRelease),
            (
                Err(Error::NotConnected),
                ClientStatus::Disconnected,
                End::UnverifiedRelease,
            ),
        ] {
            assert_eq!(
                verify_shutdown(End::Stopped, ready(disconnect), || status).await,
                expected
            );
        }
        for result in [End::Failed, End::UnverifiedRelease] {
            assert_eq!(
                verify_shutdown(result, ready(Ok(())), || ClientStatus::Disconnected).await,
                result
            );
        }
    }
}
