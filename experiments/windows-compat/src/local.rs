//! One capture-closed session on the local test server. Private development only.
//! The expected UID is checked after SDK authentication, never as a pre-login pin.

#[cfg(feature = "lab-speech")]
use crate::voice::duplex::VoiceOwner;
use crate::{
    admitted::{
        self, MutedSnapshot,
        chat::{ChatCaller, ChatOwner, chat_control},
        updates,
    },
    connection::{self, LocalRoute, Milestone},
    lab_policy::Placement,
    native,
    text::PairSide,
};
use std::{
    num::{NonZeroU16, NonZeroU64},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{
    runtime::Builder,
    sync::{Notify, oneshot},
    time::{Instant, interval, timeout},
};
use tsclient_rs::{Client, ClientStatus};
use zeroize::Zeroizing;

mod chat;
mod interactive;
#[cfg(all(
    feature = "interactive-ffi",
    any(
        all(target_os = "android", target_arch = "x86_64", debug_assertions),
        all(windows, test)
    )
))]
mod interactive_ffi;
mod retained;
#[cfg(feature = "lab-speech")]
mod speech;
pub use interactive::RetainedChat;
pub use retained::RetainedAttempt;
#[cfg(feature = "retained-ffi")]
pub use retained::RetainedUpdate;

pub struct LocalProfile {
    pub port: NonZeroU16,
    pub expected_server: Zeroizing<String>,
    pub room: NonZeroU64,
    pub password: Zeroizing<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "local-ffi", derive(uniffi::Enum))]
pub enum End {
    Stopped,
    Failed,
    UnverifiedRelease,
}

/// A single consumer waits for the first view, then joins the worker.
/// Stop must remain available even while either wait is blocked.
#[cfg_attr(feature = "local-ffi", derive(uniffi::Object))]
pub struct Attempt {
    stop: Mutex<Option<oneshot::Sender<()>>>,
    ready: Mutex<Option<oneshot::Receiver<MutedSnapshot>>>,
    ready_stopped: Notify,
    chat: Option<ChatCaller>,
    #[cfg(feature = "lab-speech")]
    voice: Option<Box<speech::SpeechCaller>>,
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

enum Owner {
    Muted(oneshot::Sender<MutedSnapshot>),
    Retained(updates::Owner),
    Interactive(interactive::Owner, Option<AdmissionStage>),
    Paired(ChatOwner, PairSide),
    #[cfg(feature = "lab-speech")]
    Speech(Box<VoiceOwner>, Option<AdmissionStage>),
}

#[derive(Clone, Default)]
struct AdmissionStage(Arc<AtomicU8>);

impl AdmissionStage {
    fn record(&self, milestone: Milestone) {
        let code = match milestone {
            Milestone::Connecting => 1,
            Milestone::Login { .. } => 2,
            Milestone::Welcome => 3,
            Milestone::MuteUpdate => 5,
            Milestone::MuteSeen { .. } => 6,
        };
        self.0.store(code, Ordering::Relaxed);
    }

    fn placement_verified(&self) {
        self.0.store(4, Ordering::Relaxed);
    }

    #[cfg(any(
        test,
        all(
            feature = "lab-speech",
            any(
                windows,
                all(
                    feature = "paired-ffi",
                    target_os = "android",
                    target_arch = "x86_64",
                    debug_assertions
                )
            )
        )
    ))]
    fn code(&self) -> &'static str {
        match self.0.load(Ordering::Relaxed) {
            1 => "connecting",
            2 => "login",
            3 => "welcome",
            4 => "placement",
            5 => "mute_update",
            6 => "mute_seen",
            _ => "pre_worker",
        }
    }
}

impl Attempt {
    pub fn open_muted(profile: LocalProfile) -> Option<Self> {
        Self::open_on(LocalRoute::Loopback, profile)
    }

    fn open_on(route: LocalRoute, profile: LocalProfile) -> Option<Self> {
        Self::spawn(route, profile, None)
    }

    fn spawn(route: LocalRoute, profile: LocalProfile, side: Option<PairSide>) -> Option<Self> {
        let (owner, ready, chat) = match side {
            Some(side) => {
                let (caller, owner) = chat_control();
                (Owner::Paired(owner, side), None, Some(caller))
            }
            None => {
                let (publish, ready) = oneshot::channel();
                (Owner::Muted(publish), Some(ready), None)
            }
        };
        Self::spawn_owner(route, profile, owner, ready, chat)
    }

    fn spawn_owner(
        route: LocalRoute,
        profile: LocalProfile,
        owner: Owner,
        ready: Option<oneshot::Receiver<MutedSnapshot>>,
        chat: Option<ChatCaller>,
    ) -> Option<Self> {
        let uid = &profile.expected_server;
        if uid.is_empty()
            || uid.len() > 128
            || !uid.bytes().all(|b| b.is_ascii_graphic())
            || !connection::valid_password(&profile.password)
        {
            return None;
        }
        let (stop, cancelled) = oneshot::channel();
        let retired = Arc::new(AtomicBool::new(false));
        let lifetime = Lifetime(retired.clone());
        let worker = thread::Builder::new()
            .spawn(move || {
                let Ok(runtime) = Builder::new_current_thread().enable_all().build() else {
                    return End::Failed;
                };
                runtime.block_on(run(route, profile, owner, cancelled, lifetime))
            })
            .ok()?;
        Some(Self {
            stop: Mutex::new(Some(stop)),
            ready: Mutex::new(ready),
            ready_stopped: Notify::new(),
            chat,
            #[cfg(feature = "lab-speech")]
            voice: None,
            worker: Mutex::new(Some(worker)),
            retired,
        })
    }

    fn current_view<T>(&self, view: T) -> Option<T> {
        (!self.retired.load(Ordering::Acquire)).then_some(view)
    }
}

#[cfg_attr(feature = "local-ffi", uniffi::export)]
impl Attempt {
    /// Call once off the UI thread and outside any async runtime.
    pub fn await_ready(&self) -> Option<MutedSnapshot> {
        let ready = self.ready.lock().ok()?.take()?;
        Builder::new_current_thread().build().ok()?.block_on(async {
            tokio::select! {
                biased;
                _ = self.ready_stopped.notified() => None,
                view = ready => self.current_view(view.ok()?),
            }
        })
    }

    pub fn request_stop(&self) {
        self.retired.store(true, Ordering::Release);
        if let Some(chat) = &self.chat {
            chat.request_stop();
        }
        #[cfg(feature = "lab-speech")]
        if let Some(voice) = self.voice_caller() {
            voice.cancel();
        }
        if let Ok(mut sender) = self.stop.lock()
            && let Some(stop) = sender.take()
        {
            let _ = stop.send(());
        }
        // Signal the owner before waking a waiter that can drop the ready receiver.
        self.ready_stopped.notify_one();
    }

    /// Call once on the consumer thread, including after a failed admission.
    /// Never permit another attempt on an unverified release.
    pub fn await_end(&self) -> End {
        let Some(worker) = self.worker.lock().ok().and_then(|mut value| value.take()) else {
            return End::UnverifiedRelease;
        };
        let end = worker.join().unwrap_or(End::UnverifiedRelease);
        #[cfg(all(
            feature = "lab-speech",
            any(
                test,
                all(
                    feature = "paired-ffi",
                    target_os = "android",
                    target_arch = "x86_64",
                    debug_assertions
                )
            )
        ))]
        if matches!(end, End::Failed | End::UnverifiedRelease)
            && let Some(caller) = &self.voice
        {
            caller.record_join_failure();
        }
        end
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.request_stop();
    }
}

const MAX_RECORD: usize = 1280;

impl LocalProfile {
    /// Private coordinator input, with no field for an alternate host.
    pub fn parse(input: &[u8]) -> Option<Self> {
        Self::parse_for(LocalRoute::Loopback, input)
    }

    fn parse_for(route: LocalRoute, input: &[u8]) -> Option<Self> {
        Self::parse_framed(route, "muted-native-owner-v1\n", input)
    }

    fn parse_framed(route: LocalRoute, frame: &str, input: &[u8]) -> Option<Self> {
        if input.len() > MAX_RECORD {
            return None;
        }
        let mut fields = std::str::from_utf8(input)
            .ok()?
            .strip_prefix(route.header())?
            .strip_prefix(frame)?
            .splitn(4, '\n');
        let expected_server = Zeroizing::new(fields.next()?.to_owned());
        let room = fields.next()?.parse().ok()?;
        let raw = fields.next()?;
        let port = raw.parse::<NonZeroU16>().ok()?;
        if raw != port.to_string() {
            return None;
        }
        let password = Zeroizing::new(fields.next()?.to_owned());
        Some(Self {
            port,
            expected_server,
            room,
            password,
        })
    }
}

impl LocalRoute {
    fn header(self) -> &'static str {
        match self {
            Self::Loopback => "loopback-only-v1\n",
            Self::EmulatorHost => "emulator-host-only-v1\n",
        }
    }
}

// UniFFI lifts a byte vector by copying a serialized buffer before releasing
// that buffer without wiping it. Use scalar arguments and one fixed allocation.
#[cfg(feature = "local-ffi")]
#[derive(uniffi::Object)]
pub struct LocalInput {
    length: usize,
    bytes: Mutex<Option<Zeroizing<Vec<u8>>>>,
}

#[cfg(feature = "local-ffi")]
#[uniffi::export]
pub fn new_local_input(length: i32) -> Option<Arc<LocalInput>> {
    let length = usize::try_from(length).ok()?;
    (1..=MAX_RECORD).contains(&length).then(|| {
        Arc::new(LocalInput {
            length,
            bytes: Mutex::new(Some(Zeroizing::new(Vec::with_capacity(length)))),
        })
    })
}

#[cfg(feature = "local-ffi")]
#[uniffi::export]
impl LocalInput {
    pub fn append_byte(&self, index: i32, value: i8) -> bool {
        let Ok(mut guard) = self.bytes.lock() else {
            return false;
        };
        let Some(bytes) = guard.as_mut() else {
            return false;
        };
        if bytes.len() >= self.length || usize::try_from(index) != Ok(bytes.len()) {
            guard.take();
            return false;
        }
        bytes.push(value as u8);
        true
    }

    /// Consume once, including on rejection. The caller must wipe its own copy.
    pub fn open_muted(&self) -> Option<Arc<Attempt>> {
        Attempt::open_on(LocalRoute::FFI, self.consume_profile()?).map(Arc::new)
    }
}

#[cfg(feature = "retained-ffi")]
#[uniffi::export]
impl LocalInput {
    /// Consume once, including on rejection. The caller must wipe its own copy.
    pub fn open_retained(&self) -> Option<Arc<RetainedAttempt>> {
        RetainedAttempt::open_on(LocalRoute::FFI, self.consume_profile()?).map(Arc::new)
    }
}

#[cfg(feature = "local-ffi")]
impl LocalInput {
    fn consume_profile(&self) -> Option<LocalProfile> {
        let input = self.bytes.lock().ok()?.take()?;
        if input.len() != self.length {
            return None;
        }
        LocalProfile::parse_for(LocalRoute::FFI, &input)
    }
}

async fn run(
    route: LocalRoute,
    profile: LocalProfile,
    owner: Owner,
    mut stop: oneshot::Receiver<()>,
    lifetime: Lifetime,
) -> End {
    if !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return End::Stopped;
    }
    let endpoint = route.endpoint(profile.port);
    let Some((mut client, handle, mute)) =
        connection::disposable_local(route, endpoint, profile.password)
    else {
        return End::Failed;
    };
    // Locals drop in reverse order. Retire the feed and queued readiness before
    // the SDK client is dropped, including when the admitted worker unwinds.
    let (retirement, owner) = (lifetime, owner);
    let admission = async {
        let stage = match &owner {
            Owner::Interactive(_, stage) => stage.as_ref(),
            #[cfg(feature = "lab-speech")]
            Owner::Speech(_, stage) => stage.as_ref(),
            _ => None,
        };
        let report = |milestone| {
            if let Some(stage) = stage {
                stage.record(milestone);
            }
        };
        connection::welcome(&mut client, report).await?;
        let placement = Placement::local(
            &client,
            &profile.expected_server,
            profile.room,
            route,
            endpoint,
        )
        .await?;
        let slot = placement.current_local_slot().ok_or("lab_destination")?;
        if let Some(stage) = stage {
            stage.placement_verified();
        }
        mute.observe(&client, slot, profile.room, report).await?;
        // This SDK owner runs on one thread. Stamp the confirmed mute before
        // yielding to any later roster update.
        Ok::<_, &'static str>((placement, client.view_revision()))
    };
    let admitted = tokio::select! {
        biased;
        _ = &mut stop => Err(End::Stopped),
        welcome = timeout(Duration::from_secs(20), admission) => match welcome {
            Ok(Ok(placement)) => Ok(placement),
            _ => Err(End::Failed),
        }
    };
    let result = match admitted {
        Ok((placement, admission_revision)) => {
            let deadline = Instant::now() + Duration::from_secs(90);
            match owner {
                Owner::Muted(ready) => {
                    muted_end(admitted::run_muted(&placement, handle, deadline, ready, stop).await)
                }
                Owner::Retained(owner) => muted_end(
                    owner
                        .run(&placement, handle, admission_revision, deadline)
                        .await,
                ),
                Owner::Interactive(owner, _) => {
                    owner
                        .run(&placement, handle, admission_revision, deadline, stop)
                        .await
                }
                Owner::Paired(owner, side) => {
                    chat::run(
                        &placement,
                        handle,
                        deadline,
                        owner,
                        side,
                        stop,
                        &retirement.0,
                    )
                    .await
                }
                #[cfg(feature = "lab-speech")]
                Owner::Speech(owner, _) => {
                    speech::run(&placement, handle, &mute, deadline, *owner, stop).await
                }
            }
        }
        Err(end) => {
            drop(owner);
            end
        }
    };
    drop(retirement);
    finish(&client, result).await
}

async fn hold_muted(
    placement: &Placement<'_>,
    mut stop: oneshot::Receiver<()>,
    expiry: impl Future<Output = ()>,
) -> End {
    let mut checks = interval(Duration::from_millis(50));
    tokio::pin!(expiry);
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => return End::Stopped,
            _ = &mut expiry => return End::Stopped,
            _ = checks.tick() => {
                if !placement.current_muted_loopback() {
                    return End::Failed;
                }
            }
        }
    }
}

fn muted_end(result: Result<(), native::Error>) -> End {
    match result {
        Ok(()) => End::Stopped,
        Err(native::Error::Teardown) => End::UnverifiedRelease,
        Err(_) => End::Failed,
    }
}

async fn finish(client: &Client, result: End) -> End {
    verify_shutdown(result, client.disconnect(), || client.status()).await
}

async fn verify_shutdown(
    result: End,
    disconnect: impl Future<Output = Result<(), tsclient_rs::Error>>,
    status: impl FnOnce() -> ClientStatus,
) -> End {
    if matches!(
        timeout(Duration::from_secs(3), disconnect).await,
        Ok(Ok(()))
    ) && status() == ClientStatus::Disconnected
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
    fn admission_stage_reports_only_the_last_milestone_for_each_attempt() {
        let first = AdmissionStage::default();
        let first_worker = first.clone();
        let second = AdmissionStage::default();
        let read = |stage: &AdmissionStage| (stage.0.load(Ordering::Relaxed), stage.code());

        assert_eq!(read(&first), (0, "pre_worker"));
        first_worker.record(Milestone::Connecting);
        assert_eq!(read(&first), (1, "connecting"));
        first_worker.record(Milestone::Login { major: 6 });
        assert_eq!(read(&first), (2, "login"));
        first_worker.record(Milestone::Login { major: 3 });
        assert_eq!(read(&first), (2, "login"));
        first_worker.record(Milestone::Welcome);
        assert_eq!(read(&first), (3, "welcome"));
        first_worker.placement_verified();
        assert_eq!(read(&first), (4, "placement"));
        first_worker.record(Milestone::MuteUpdate);
        assert_eq!(read(&first), (5, "mute_update"));
        first_worker.record(Milestone::MuteSeen {
            update_event: false,
        });
        assert_eq!(read(&first), (6, "mute_seen"));
        first_worker.record(Milestone::MuteSeen { update_event: true });
        assert_eq!(read(&first), (6, "mute_seen"));

        drop(first_worker);
        assert_eq!(read(&second), (0, "pre_worker"));
        second.record(Milestone::Connecting);
        assert_eq!(read(&second), (1, "connecting"));
        assert_eq!(read(&first), (6, "mute_seen"));
    }

    #[test]
    fn local_records_require_the_selected_header_and_a_canonical_port() {
        let fields = "muted-native-owner-v1\nsynthetic\n1\n9987\nfixture";
        let loopback = format!("loopback-only-v1\n{fields}");
        let emulator = format!("emulator-host-only-v1\n{fields}");
        assert!(LocalProfile::parse(loopback.as_bytes()).is_some());
        assert!(LocalProfile::parse(emulator.as_bytes()).is_none());
        assert_eq!(
            LocalProfile::parse_for(LocalRoute::EmulatorHost, emulator.as_bytes())
                .unwrap()
                .port
                .get(),
            9987,
        );
        assert!(LocalProfile::parse_for(LocalRoute::EmulatorHost, loopback.as_bytes()).is_none());

        let (accepted, rejected) = if cfg!(all(
            feature = "local-ffi",
            target_os = "android",
            target_arch = "x86_64",
            debug_assertions,
        )) {
            (&emulator, &loopback)
        } else {
            (&loopback, &emulator)
        };
        assert!(LocalProfile::parse_for(LocalRoute::FFI, accepted.as_bytes()).is_some());
        assert!(LocalProfile::parse_for(LocalRoute::FFI, rejected.as_bytes()).is_none());

        for route in [LocalRoute::Loopback, LocalRoute::EmulatorHost] {
            for port in [
                "127.0.0.1:9987",
                "10.0.2.2:9987",
                "09987",
                "+9987",
                "0",
                "65536",
            ] {
                let input = format!(
                    "{}muted-native-owner-v1\nsynthetic\n1\n{port}\nfixture",
                    route.header(),
                );
                assert!(LocalProfile::parse_for(route, input.as_bytes()).is_none());
            }
        }
    }

    #[cfg(feature = "local-ffi")]
    #[test]
    fn binding_rejects_an_address_or_incomplete_reference_before_opening() {
        for fields in [
            "synthetic\n1\n127.0.0.1:9987\nsecret",
            "synthetic\n1\n9987\n",
            "\n1\n9987\nsecret",
            "synthetic\n0\n9987\nsecret",
            "synthetic\n1\n9987\nsecret\nextra",
        ] {
            let input = format!(
                "{}muted-native-owner-v1\n{fields}",
                LocalRoute::FFI.header()
            );
            let record = new_local_input(input.len() as i32).unwrap();
            for (index, byte) in input.bytes().enumerate() {
                assert!(record.append_byte(index as i32, byte as i8));
            }
            assert!(record.open_muted().is_none());
            assert!(record.bytes.lock().unwrap().is_none());
        }
    }

    #[cfg(feature = "local-ffi")]
    #[test]
    fn incomplete_or_out_of_order_input_is_consumed_without_retry() {
        for size in [-1, 0, 1281] {
            assert!(new_local_input(size).is_none());
        }
        let record = new_local_input(2).unwrap();
        assert!(record.append_byte(0, -1));
        assert!(record.open_muted().is_none());
        assert!(!record.append_byte(1, 42));
        let record = new_local_input(2).unwrap();
        assert!(!record.append_byte(1, 42));
        assert!(!record.append_byte(0, 42));
    }

    #[cfg(feature = "retained-ffi")]
    #[test]
    fn binding_open_methods_share_single_consumption() {
        let record = |fields: &str| {
            let input = format!(
                "{}muted-native-owner-v1\n{fields}",
                LocalRoute::FFI.header()
            );
            let record = new_local_input(input.len() as i32).unwrap();
            for (index, byte) in input.bytes().enumerate() {
                assert!(record.append_byte(index as i32, byte as i8));
            }
            record
        };

        // Exercise the successful parse without handing the profile to the SDK.
        let valid = record("synthetic\n1\n9987\nfixture");
        assert_eq!(valid.consume_profile().unwrap().port.get(), 9987);
        assert!(valid.open_muted().is_none());
        assert!(valid.open_retained().is_none());

        // The address fails parsing. The empty password fails owner validation.
        for fields in [
            "synthetic\n1\n127.0.0.1:9987\nfixture",
            "synthetic\n1\n9987\n",
        ] {
            for retained_first in [false, true] {
                let input = record(fields);
                if retained_first {
                    assert!(input.open_retained().is_none());
                } else {
                    assert!(input.open_muted().is_none());
                }
                assert!(input.bytes.lock().unwrap().is_none());
                assert!(!input.append_byte(0, 0));
                assert!(input.open_muted().is_none());
                assert!(input.open_retained().is_none());
            }
        }
    }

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
            ready_stopped: Notify::new(),
            chat: None,
            #[cfg(feature = "lab-speech")]
            voice: None,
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

    #[test]
    fn stop_wakes_in_flight_readiness_before_publisher_drops() {
        let (publish, ready) = oneshot::channel();
        let (stop, mut cancelled) = oneshot::channel();
        let attempt = Arc::new(Attempt {
            stop: Mutex::new(Some(stop)),
            ready: Mutex::new(Some(ready)),
            ready_stopped: Notify::new(),
            chat: None,
            #[cfg(feature = "lab-speech")]
            voice: None,
            worker: Mutex::new(None),
            retired: Arc::new(AtomicBool::new(false)),
        });
        let (completed, completion) = std::sync::mpsc::channel();
        let consumer = {
            let attempt = Arc::clone(&attempt);
            thread::spawn(move || {
                let _ = completed.send(attempt.await_ready().is_none());
            })
        };

        let limit = Duration::from_secs(3);
        let deadline = Instant::now() + limit;
        while !attempt.ready.try_lock().is_ok_and(|ready| ready.is_none()) {
            assert!(Instant::now() < deadline, "consumer did not take readiness");
            thread::sleep(Duration::from_millis(1));
        }

        attempt.request_stop();
        assert_eq!(
            completion.recv_timeout(limit),
            Ok(true),
            "readiness did not return without a view while the publisher was open",
        );
        drop(publish);
        assert!(cancelled.try_recv().is_ok());
        consumer.join().unwrap();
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
        let result = run(
            LocalRoute::Loopback,
            profile,
            Owner::Muted(publish),
            cancelled,
            Lifetime(retired.clone()),
        )
        .await;
        assert_eq!(result, End::Stopped);
        assert!(ready.await.is_err());
        assert!(retired.load(Ordering::Acquire));
    }
}
