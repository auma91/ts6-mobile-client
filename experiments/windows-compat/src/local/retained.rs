//! Rust control for one retained, capture-closed compatibility attempt.

use super::{Attempt, End, LocalProfile, LocalRoute, Owner};
use crate::admitted::updates::{self, VerifiedSnapshot};
use std::sync::Arc;
use tokio::sync::Mutex;

/// One reader consumes successive views. Stop can run independently of the
/// reader and of the worker join. Reconnect requires a fresh attempt after a
/// verified release.
pub struct RetainedAttempt {
    attempt: Attempt,
    reader: Mutex<updates::Caller>,
    feed_stop: updates::Stop,
}

impl RetainedAttempt {
    /// Start one attempt on the same numeric loopback route as the muted owner.
    pub fn open_muted(profile: LocalProfile) -> Option<Self> {
        let (reader, owner) = updates::channel();
        let attempt = Attempt::spawn_owner(
            LocalRoute::Loopback,
            profile,
            Owner::Retained(owner),
            None,
            None,
        )?;
        Some(Self::new(attempt, reader))
    }

    fn new(attempt: Attempt, reader: updates::Caller) -> Self {
        let feed_stop = reader.stop_handle();
        Self {
            attempt,
            reader: Mutex::new(reader),
            feed_stop,
        }
    }

    /// Read the latest unread verified view. Intermediate views may coalesce.
    /// Use one consumer and call serially. On `None`, clear the displayed view
    /// and await the end.
    pub async fn next_snapshot(&self) -> Option<Arc<VerifiedSnapshot>> {
        let view = self.reader.lock().await.next().await?;
        self.attempt.current_view(view)
    }

    /// Retire the reader immediately and cancel setup or the admitted feed.
    pub fn request_stop(&self) {
        self.attempt.request_stop();
        self.feed_stop.request();
    }

    /// Join once on a blocking thread. Only this call reports SDK teardown.
    pub fn await_end(&self) -> End {
        self.attempt.await_end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::{Lifetime, run, verify_shutdown};
    use std::{
        future::ready,
        num::{NonZeroU16, NonZeroU64},
        sync::{Mutex as StdMutex, atomic::AtomicBool, mpsc},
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
            chat: None,
            worker: StdMutex::new(None),
            retired: Arc::new(AtomicBool::new(false)),
        };
        (RetainedAttempt::new(attempt, reader), owner, cancelled)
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
