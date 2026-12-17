//! One capture-closed session on the local test server. Private development only.
//! The expected UID is checked after SDK authentication, never as a pre-login pin.

use crate::{
    admitted::{self, MutedSnapshot},
    connection,
    lab_policy::Placement,
    native,
};
use std::{
    net::{Ipv4Addr, SocketAddr},
    num::{NonZeroU16, NonZeroU64},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{
    runtime::Builder,
    sync::oneshot,
    time::{Instant, timeout},
};
use tsclient_rs::{Client, ClientStatus};
use zeroize::Zeroizing;

pub struct LocalProfile {
    pub port: NonZeroU16,
    pub expected_server: Zeroizing<String>,
    pub room: NonZeroU64,
    pub password: Zeroizing<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Stopped,
    Failed,
    UnverifiedRelease,
}

/// A single consumer waits for the first view, then joins the worker.
/// Stop must remain available even while either wait is blocked.
pub struct Attempt {
    stop: Mutex<Option<oneshot::Sender<()>>>,
    ready: Mutex<Option<oneshot::Receiver<MutedSnapshot>>>,
    worker: Mutex<Option<JoinHandle<End>>>,
    retired: Arc<AtomicBool>,
}

// Invalidate an unconsumed view before disconnect starts, including on unwind.
struct Lifetime(Arc<AtomicBool>);

impl Drop for Lifetime {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Attempt {
    pub fn open_muted(profile: LocalProfile) -> Option<Self> {
        let uid = &profile.expected_server;
        if uid.is_empty()
            || uid.len() > 128
            || !uid.bytes().all(|b| b.is_ascii_graphic())
            || !connection::valid_password(&profile.password)
        {
            return None;
        }
        let (stop, cancelled) = oneshot::channel();
        let (publish, ready) = oneshot::channel();
        let retired = Arc::new(AtomicBool::new(false));
        let lifetime = Lifetime(retired.clone());
        let worker = thread::Builder::new()
            .spawn(move || {
                let Ok(runtime) = Builder::new_current_thread().enable_all().build() else {
                    return End::Failed;
                };
                runtime.block_on(run(profile, publish, cancelled, lifetime))
            })
            .ok()?;
        Some(Self {
            stop: Mutex::new(Some(stop)),
            ready: Mutex::new(Some(ready)),
            worker: Mutex::new(Some(worker)),
            retired,
        })
    }

    /// Call once off the UI thread and outside any async runtime.
    pub fn await_ready(&self) -> Option<MutedSnapshot> {
        let ready = self.ready.lock().ok()?.take()?;
        let view = ready.blocking_recv().ok()?;
        (!self.retired.load(Ordering::Acquire)).then_some(view)
    }

    pub fn request_stop(&self) {
        self.retired.store(true, Ordering::Release);
        if let Ok(mut sender) = self.stop.lock()
            && let Some(stop) = sender.take()
        {
            let _ = stop.send(());
        }
    }

    /// Call once on the consumer thread, including after a failed admission.
    /// Never permit another attempt on an unverified release.
    pub fn await_end(&self) -> End {
        let worker = self.worker.lock().ok().and_then(|mut value| value.take());
        worker
            .and_then(|job| job.join().ok())
            .unwrap_or(End::UnverifiedRelease)
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.request_stop();
    }
}

async fn run(
    profile: LocalProfile,
    ready: oneshot::Sender<MutedSnapshot>,
    mut stop: oneshot::Receiver<()>,
    lifetime: Lifetime,
) -> End {
    if !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return End::Stopped;
    }
    let endpoint = SocketAddr::from((Ipv4Addr::LOCALHOST, profile.port.get()));
    let Some((mut client, handle, mute)) = connection::disposable(endpoint, profile.password)
    else {
        return End::Failed;
    };
    // Locals drop in reverse order. Retire queued readiness before the SDK
    // client is dropped, including when the admitted worker unwinds.
    let retirement = lifetime;
    let admission = async {
        connection::welcome(&mut client, |_| {}).await?;
        let placement =
            Placement::loopback(&client, &profile.expected_server, profile.room, endpoint).await?;
        mute.observe(&client, client.client_id(), profile.room, |_| {})
            .await?;
        Ok::<_, &'static str>(placement)
    };
    let result = tokio::select! {
        biased;
        _ = &mut stop => End::Stopped,
        welcome = timeout(Duration::from_secs(20), admission) => match welcome {
            Ok(Ok(placement)) => {
                let deadline = Instant::now() + Duration::from_secs(90);
                match admitted::run_muted(&placement, handle, deadline, ready, stop).await {
                    Ok(()) => End::Stopped,
                    Err(native::Error::Teardown) => End::UnverifiedRelease,
                    Err(_) => End::Failed,
                }
            }
            _ => End::Failed,
        }
    };
    drop(retirement);
    finish(&client, result).await
}

async fn finish(client: &Client, result: End) -> End {
    if matches!(
        timeout(Duration::from_secs(3), client.disconnect()).await,
        Ok(Ok(()))
    ) && client.status() == ClientStatus::Disconnected
    {
        result
    } else {
        End::UnverifiedRelease
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_view_is_suppressed_without_waiting_for_disconnect() {
        let (publish, ready) = oneshot::channel();
        let (stop, cancelled) = oneshot::channel();
        let retired = Arc::new(AtomicBool::new(false));
        let lifetime = Lifetime(retired.clone());
        let worker = thread::spawn(move || {
            let _ = cancelled.blocking_recv();
            End::UnverifiedRelease
        });
        let attempt = Attempt {
            stop: Mutex::new(Some(stop)),
            ready: Mutex::new(Some(ready)),
            worker: Mutex::new(Some(worker)),
            retired,
        };
        assert!(
            publish
                .send(MutedSnapshot {
                    rooms: vec![],
                    members: vec![],
                    local: 1,
                    channel: 1,
                    muted: true,
                })
                .is_ok()
        );
        drop(lifetime);
        assert!(attempt.await_ready().is_none());
        attempt.request_stop();
        attempt.request_stop();
        assert_eq!(attempt.await_end(), End::UnverifiedRelease);
    }

    #[tokio::test]
    async fn already_cancelled_attempt_retires_without_disposable_setup() {
        let profile = LocalProfile {
            port: NonZeroU16::MIN,
            room: NonZeroU64::MIN,
            expected_server: Zeroizing::new(String::new()),
            password: Zeroizing::new(String::new()),
        };
        let (stop, cancelled) = oneshot::channel();
        let (publish, ready) = oneshot::channel();
        let retired = Arc::new(AtomicBool::new(false));
        drop(stop);
        let result = run(profile, publish, cancelled, Lifetime(retired.clone())).await;
        assert_eq!(result, End::Stopped);
        assert!(ready.await.is_err());
        assert!(retired.load(Ordering::Acquire));
    }
}
