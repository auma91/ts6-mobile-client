use std::future::Future;
use std::mem::size_of;
use std::num::NonZeroU64;
use std::pin::{pin, Pin};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Barrier, Mutex};
use std::task::{Context as TaskContext, Poll, Wake, Waker};
use std::thread;
use std::time::{Duration, Instant};
use ts6_bindings::{
    Batch, Change, Command, Context, Cursor, Error, ReceiptId, Room, Session, Update,
    MAX_BATCH_BYTES, MAX_BATCH_CHANGES, MAX_HISTORY_PAYLOAD_BYTES, SCHEMA,
};
use ts6_session::control::{
    AudioCapture, Capability, Control, Evidence, Intent, Outcome, Permissions, Phase, Target,
    HISTORY,
};
use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey, MockTransport};
use ts6_session::ports::{AudioSource, Transport};

#[path = "facade/driver.rs"]
mod driver;

#[cfg(feature = "native-audio")]
#[path = "facade/duplex.rs"]
mod duplex;

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

type Fixture = Session<MockTransport, MockAudio, FakeClock>;

fn candidate() -> Context {
    Context::new(id(1), id(2), id(3))
}

fn keys(context: Context) -> MockKey {
    MockKey {
        server: context.server,
        identity: context.identity,
        locked: false,
    }
}

fn fixture() -> Fixture {
    let context = candidate();
    Session::open(
        Control::ready(
            context,
            id(4),
            &keys(context),
            MockTransport::default(),
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap(),
    )
}

#[derive(Default)]
struct WakeCount(AtomicUsize);

impl Wake for WakeCount {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn poll<F: Future + Unpin>(future: &mut F, waker: &Waker) -> Poll<F::Output> {
    Pin::new(future).poll(&mut TaskContext::from_waker(waker))
}

fn ready<F: Future>(future: F) -> F::Output {
    let Poll::Ready(result) = pin!(future).poll(&mut TaskContext::from_waker(Waker::noop())) else {
        panic!("the operation must complete with the available state");
    };
    result
}

fn await_wake<F: Future>(future: F) -> F::Output {
    struct Signal(mpsc::Sender<()>);
    impl Wake for Signal {
        fn wake(self: Arc<Self>) {
            self.0.send(()).unwrap();
        }
    }

    let (signal, notified) = mpsc::channel();
    let waker = Waker::from(Arc::new(Signal(signal)));
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut TaskContext::from_waker(&waker)) {
            Poll::Ready(value) => return value,
            Poll::Pending => notified.recv_timeout(TIMEOUT).unwrap(),
        }
    }
}

fn command(context: Context, request: u64, intent: Intent) -> Command {
    Command {
        schema: SCHEMA,
        context,
        id: id(request),
        intent,
    }
}

fn send(context: Context, request: u64) -> Command {
    command(
        context,
        request,
        Intent::Send {
            target: Target::Server,
            draft: id(request),
        },
    )
}

#[test]
fn named_tree_preserves_unnamed_room_metadata() {
    let session = fixture();
    let initial = session.snapshot();
    assert!(session.named_tree(initial.cursor()).unwrap().is_empty());
    let room = Room {
        id: id(4),
        parent: None,
        locked: false,
        visible: Some(0),
    };
    session.replace_tree(initial.context, 1, &[room]).unwrap();
    let rows = session.named_tree(session.snapshot().cursor()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].room, room);
    assert!(rows[0].name.is_none());
}

#[test]
fn equal_epoch_sessions_isolate_commands_callbacks_cursors_and_receipts() {
    let first = fixture();
    let second = fixture();
    let old = first.snapshot();
    let current = second.snapshot();
    assert_eq!(old.context.epoch, current.context.epoch);
    assert_ne!(old.context, current.context);
    let mut subscriber = second.subscribe().unwrap();
    assert_eq!(
        ready(subscriber.next_batch(old.cursor(), 1)),
        Ok(Batch::Resync)
    );
    assert_eq!(second.tree(old.cursor()), Err(Error::Stale));
    first.submit(send(old.context, 1)).unwrap();
    for stale in [candidate(), old.context] {
        assert_eq!(second.submit(send(stale, 1)), Err(Error::Stale));
        assert_eq!(second.replace_tree(stale, 99, &[]), Err(Error::Stale));
        assert_eq!(second.update(stale, 99, Update::Lost), Err(Error::Stale));
    }
    assert_eq!(second.snapshot(), current);
    second.submit(send(current.context, 1)).unwrap();
    let ack = Update::Ack(id(1), true);
    first.update(old.context, 1, ack).unwrap();
    assert_eq!(second.update(old.context, 1, ack), Err(Error::Stale));
    second.update(current.context, 1, ack).unwrap();
    let foreign = first.recover().terminal_receipts[0].identity();
    let own = second.recover().terminal_receipts[0].identity();
    assert_eq!(
        subscriber.acknowledge_receipt(foreign),
        Err(Error::WrongTarget)
    );
    ready(second.close());
    assert_eq!(
        subscriber.acknowledge_receipt(foreign),
        Err(Error::WrongTarget)
    );
    subscriber.acknowledge_receipt(own).unwrap();
}

#[test]
fn one_subscriber_waits_until_the_authoritative_view_changes() {
    let session = fixture();
    let before = session.snapshot();
    let mut subscriber = session.subscribe().unwrap();
    assert!(matches!(session.subscribe(), Err(Error::Busy)));

    let wakes = Arc::new(WakeCount::default());
    let waker = Waker::from(wakes.clone());
    let mut wait = subscriber.next_batch(before.cursor(), 8);
    assert!(poll(&mut wait, &waker).is_pending());
    session
        .update(before.context, 1, Update::MicPermission(false))
        .unwrap();
    assert_eq!(wakes.0.load(Ordering::Relaxed), 0);
    session
        .update(before.context, 2, Update::MicPermission(true))
        .unwrap();
    assert_eq!(wakes.0.load(Ordering::Relaxed), 1);

    let Poll::Ready(Ok(Batch::Delta { from, to, changes })) = poll(&mut wait, &waker) else {
        panic!("the authoritative change must satisfy the wait");
    };
    let after = session.snapshot();
    assert_eq!(from, before.cursor());
    assert_eq!(to, after.cursor());
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].view, after.view);
    assert_eq!(changes[0].tree_revision, after.tree_revision);
    drop(wait);
    drop(subscriber);
    assert!(session.subscribe().is_ok());
}

#[test]
fn ten_thousand_real_changes_in_order_then_overflow_and_resume() {
    const CHANGES: u64 = 10_000;
    let session = fixture();
    let first = session.snapshot();
    let mut subscriber = session.subscribe().unwrap();
    let mut cursor = first.cursor();
    let mut highest_count = 0;
    let mut highest_bytes = 0;
    let mut batches = 0;
    let started = Instant::now();
    let mut read_cost = Duration::ZERO;

    for start in (1..=CHANGES).step_by(HISTORY) {
        let end = (start + HISTORY as u64 - 1).min(CHANGES);
        for sequence in start..=end {
            session
                .update(
                    first.context,
                    sequence,
                    Update::MicPermission(!sequence.is_multiple_of(2)),
                )
                .unwrap();
        }
        let published = session.snapshot().cursor();
        while cursor != published {
            let reading = Instant::now();
            let result = ready(subscriber.next_batch(cursor, usize::MAX)).unwrap();
            read_cost += reading.elapsed();
            let Batch::Delta { from, to, changes } = result else {
                panic!("the consumer is within the bounded history");
            };
            let count = changes.len();
            let bytes = size_of::<Batch>() + changes.capacity() * size_of::<Change>();
            assert_eq!(from, cursor);
            assert_eq!(
                to,
                Cursor {
                    revision: from.revision + count as u64,
                    ..from
                }
            );
            let available = (published.revision - from.revision) as usize;
            let byte_limit = (MAX_BATCH_BYTES - size_of::<Batch>()) / size_of::<Change>();
            assert_eq!(count, available.min(MAX_BATCH_CHANGES).min(byte_limit));
            assert!(bytes <= MAX_BATCH_BYTES);
            for (offset, change) in changes.iter().enumerate() {
                let sequence = from.revision - first.revision + 1 + offset as u64;
                assert_eq!(
                    change.view.mic_allowed,
                    !sequence.is_multiple_of(2),
                    "change {sequence}"
                );
                assert!(!change.view.microphone_open);
            }
            if to == published {
                assert_eq!(changes.last().unwrap().view, session.snapshot().view);
            }
            cursor = to;
            batches += 1;
            highest_count = highest_count.max(count);
            highest_bytes = highest_bytes.max(bytes);
        }
    }

    assert_eq!(cursor.revision, first.revision + CHANGES);
    eprintln!(
        "{CHANGES} updates and {batches} batches in {:?}, batch polling {:?} total, largest batch {highest_count} changes / {highest_bytes} B, retained history payload bound {MAX_HISTORY_PAYLOAD_BYTES} B",
        started.elapsed(),
        read_cost,
    );

    let accepted = send(first.context, 1);
    let pending = send(first.context, 2);
    session.submit(accepted).unwrap();
    session
        .update(first.context, CHANGES + 1, Update::Ack(accepted.id, true))
        .unwrap();
    session.submit(pending).unwrap();
    for sequence in CHANGES + 2..=CHANGES + HISTORY as u64 + 2 {
        session
            .update(
                first.context,
                sequence,
                Update::MicPermission(sequence.is_multiple_of(2)),
            )
            .unwrap();
    }
    assert_eq!(ready(subscriber.next_batch(cursor, 1)), Ok(Batch::Resync));

    let recovery = session.recover();
    let receipt = recovery.terminal_receipts[0];
    assert_eq!(recovery.terminal_receipts.len(), 1);
    assert_eq!(receipt.command, accepted);
    assert_eq!(receipt.outcome, Outcome::Accepted);
    assert_eq!(recovery.snapshot.view.message.unwrap().command, pending);
    assert_eq!(
        recovery.snapshot.view.message.unwrap().outcome,
        Outcome::Pending
    );
    assert_eq!(recovery.snapshot, session.snapshot());
    subscriber.acknowledge_receipt(receipt.identity()).unwrap();
    assert!(session.recover().terminal_receipts.is_empty());

    let Batch::Delta { from, to, changes } =
        ready(subscriber.next_batch(recovery.snapshot.cursor(), 1)).unwrap()
    else {
        panic!("the receipt acknowledgement must be ordered after the recovery snapshot");
    };
    assert_eq!(from, recovery.snapshot.cursor());
    assert_eq!(to, session.snapshot().cursor());
    assert_eq!(changes[0].view, session.snapshot().view);
}

#[test]
fn a_hundred_canceled_or_dropped_waits_release_the_waker_and_resync() {
    let session = fixture();
    let mut subscriber = session.subscribe().unwrap();
    let wakes = Arc::new(WakeCount::default());
    let waker = Waker::from(wakes.clone());

    for sequence in 1_u64..=100 {
        let before = session.snapshot();
        let mut wait = subscriber.next_batch(before.cursor(), 8);
        assert!(poll(&mut wait, &waker).is_pending());
        assert_eq!(Arc::strong_count(&wakes), 3);
        if sequence.is_multiple_of(2) {
            wait.cancel();
        } else {
            drop(wait);
        }
        assert_eq!(Arc::strong_count(&wakes), 2);
        session
            .update(
                before.context,
                sequence,
                Update::MicPermission(!sequence.is_multiple_of(2)),
            )
            .unwrap();
        assert_eq!(wakes.0.load(Ordering::Relaxed), 0);
        assert_eq!(
            ready(subscriber.next_batch(before.cursor(), 8)),
            Ok(Batch::Resync)
        );
    }

    ready(session.close());
    assert_eq!(wakes.0.load(Ordering::Relaxed), 0);
    assert_eq!(Arc::strong_count(&wakes), 2);
}

#[test]
fn invalid_cursor_and_epoch_resync_with_prior_epoch_receipts() {
    let session = fixture();
    let mut subscriber = session.subscribe().unwrap();
    let original = session.snapshot().cursor();
    let invalid = [
        (original, 0),
        (
            Cursor {
                schema: SCHEMA - 1,
                ..original
            },
            1,
        ),
        (
            Cursor {
                revision: original.revision + 1,
                ..original
            },
            1,
        ),
    ];
    for (cursor, limit) in invalid {
        assert_eq!(
            ready(subscriber.next_batch(cursor, limit)),
            Ok(Batch::Resync)
        );
    }

    let pending = send(original.context, 1);
    session.submit(pending).unwrap();
    session.update(original.context, 1, Update::Lost).unwrap();
    let old = session.snapshot().cursor();
    let wakes = Arc::new(WakeCount::default());
    let waker = Waker::from(wakes.clone());
    let mut wait = subscriber.next_batch(old, 1);
    assert!(poll(&mut wait, &waker).is_pending());
    let context = Context::new(
        old.context.server,
        old.context.identity,
        id(old.context.epoch.get() + 1),
    );
    session.reconnect(context, id(5), &keys(context)).unwrap();
    assert_eq!(wakes.0.load(Ordering::Relaxed), 1);
    assert_eq!(poll(&mut wait, &waker), Poll::Ready(Ok(Batch::Resync)));
    let recovery = session.recover();
    assert_eq!(recovery.snapshot.context, session.snapshot().context);
    assert_eq!(recovery.snapshot.context.epoch, context.epoch);
    assert_ne!(recovery.snapshot.context, context);
    assert_eq!(recovery.terminal_receipts.len(), 1);
    assert_eq!(recovery.terminal_receipts[0].command, pending);
    assert_eq!(recovery.terminal_receipts[0].outcome, Outcome::Uncertain);
}

#[derive(Default)]
struct PortCounts {
    disconnects: AtomicUsize,
    gates_closed: AtomicUsize,
}

struct TrackedTransport(Arc<PortCounts>, MockTransport);

impl Transport for TrackedTransport {
    fn enqueue(&mut self, command: Command) -> Result<(), Error> {
        self.1.enqueue(command)
    }

    fn complete(&mut self, context: Context, id: NonZeroU64) {
        self.1.complete(context, id);
    }

    fn cancel(&mut self, context: Context, id: NonZeroU64) {
        self.1.cancel(context, id);
    }

    fn disconnect(&mut self, context: Context) {
        self.0.disconnects.fetch_add(1, Ordering::Relaxed);
        assert_eq!(self.0.gates_closed.load(Ordering::Relaxed), 2);
        self.1.disconnect(context);
    }
}

struct TrackedAudio(Arc<PortCounts>, MockAudio);

impl AudioSource for TrackedAudio {
    fn start(&mut self, capture: AudioCapture) -> Result<(), Error> {
        self.1.start(capture)
    }

    fn stop_and_purge(&mut self) {
        self.1.stop_and_purge();
        self.0.gates_closed.fetch_add(1, Ordering::Relaxed);
    }
}

fn start_capture<T: Transport, A: AudioSource>(session: &Session<T, A, FakeClock>) {
    let snapshot = session.snapshot();
    let context = snapshot.context;
    let room = snapshot.view.channel.unwrap();
    session
        .update(
            context,
            1,
            Update::Permissions(
                room,
                Permissions {
                    talk: Capability::Available(Evidence::Synthetic),
                    ..Permissions::default()
                },
            ),
        )
        .unwrap();
    session
        .update(context, 2, Update::MicPermission(true))
        .unwrap();
    let generation = session.snapshot().view.capture_generation;
    session
        .submit(command(context, 1, Intent::Press(generation)))
        .unwrap();
    assert!(session.snapshot().view.microphone_open);
}

#[test]
fn competing_closes_wake_once_and_release_ports_while_session_is_retained() {
    let counts = Arc::new(PortCounts::default());
    let context = candidate();
    let session = Session::open(
        Control::ready(
            context,
            id(4),
            &keys(context),
            TrackedTransport(counts.clone(), MockTransport::default()),
            TrackedAudio(counts.clone(), MockAudio::default()),
            FakeClock::default(),
        )
        .unwrap(),
    );
    assert_eq!(Arc::strong_count(&counts), 3);
    start_capture(&session);
    let context = session.snapshot().context;
    let pending = send(context, 2);
    session.submit(pending).unwrap();

    let mut subscriber = session.subscribe().unwrap();
    let wakes = Arc::new(WakeCount::default());
    let waker = Waker::from(wakes.clone());
    let mut wait = subscriber.next_batch(session.snapshot().cursor(), 1);
    assert!(poll(&mut wait, &waker).is_pending());
    let gate = Barrier::new(3);
    let close = || {
        gate.wait();
        await_wake(session.close())
    };
    let (first, second) = thread::scope(|scope| {
        let first = scope.spawn(close);
        let second = scope.spawn(close);
        gate.wait();
        (first.join().unwrap(), second.join().unwrap())
    });

    assert_eq!(first, second);
    assert_eq!(ready(session.close()), first);
    assert_eq!(first.view.phase, Phase::Closed);
    assert!(!first.view.microphone_open);
    assert_eq!(counts.disconnects.load(Ordering::Relaxed), 1);
    assert_eq!(Arc::strong_count(&counts), 1);
    assert_eq!(poll(&mut wait, &waker), Poll::Ready(Err(Error::Closed)));
    assert_eq!(session.submit(pending), Err(Error::Closed));
    assert_eq!(
        session.update(context, 3, Update::Ack(pending.id, true)),
        Err(Error::Closed)
    );
    assert!(matches!(session.subscribe(), Err(Error::Closed)));
    assert_eq!(wakes.0.load(Ordering::Relaxed), 1);
    assert_eq!(Arc::strong_count(&wakes), 2);

    let recovery = session.recover();
    assert_eq!(recovery.snapshot, first);
    assert_eq!(recovery.terminal_receipts.len(), 1);
    assert_eq!(recovery.terminal_receipts[0].command, pending);
    assert_eq!(recovery.terminal_receipts[0].outcome, Outcome::Uncertain);
}

fn pausing_waker() -> (Waker, Receiver<()>, SyncSender<()>) {
    struct PausingWake {
        started: SyncSender<()>,
        resume: Mutex<Receiver<()>>,
    }

    impl Wake for PausingWake {
        fn wake(self: Arc<Self>) {
            self.started.send(()).unwrap();
            self.resume
                .lock()
                .unwrap()
                .recv_timeout(TIMEOUT)
                .expect("close must proceed while the executor wake is in flight");
        }
    }

    let (started, entered) = mpsc::sync_channel(1);
    let (release, resume) = mpsc::sync_channel(1);
    let waker = Waker::from(Arc::new(PausingWake {
        started,
        resume: Mutex::new(resume),
    }));
    (waker, entered, release)
}

#[test]
fn close_purges_capture_before_waking_the_subscriber() {
    #[derive(Default)]
    struct Buffer {
        active: Option<AudioCapture>,
        samples: Vec<i16>,
    }
    struct Audio(Arc<Mutex<Buffer>>);
    impl AudioSource for Audio {
        fn start(&mut self, capture: AudioCapture) -> Result<(), Error> {
            self.0.lock().unwrap().active = Some(capture);
            Ok(())
        }

        fn stop_and_purge(&mut self) {
            let mut buffer = self.0.lock().unwrap();
            buffer.active = None;
            buffer.samples.clear();
        }
    }

    bounded(|| {
        let buffer = Arc::new(Mutex::new(Buffer::default()));
        let session = Session::open(
            Control::ready(
                candidate(),
                id(4),
                &keys(candidate()),
                MockTransport::default(),
                Audio(buffer.clone()),
                FakeClock::default(),
            )
            .unwrap(),
        );
        start_capture(&session);
        {
            let mut buffer = buffer.lock().unwrap();
            assert!(buffer.active.is_some());
            buffer.samples.push(42);
        }
        let mut subscriber = session.subscribe().unwrap();
        let mut wait = subscriber.next_batch(session.snapshot().cursor(), 1);
        let (waker, entered, release) = pausing_waker();
        assert!(poll(&mut wait, &waker).is_pending());
        thread::scope(|scope| {
            let first = scope.spawn(|| ready(session.close()));
            entered.recv_timeout(TIMEOUT).unwrap();
            assert_eq!(poll(&mut wait, &waker), Poll::Ready(Err(Error::Closed)));
            assert_eq!(session.interrupt(), Err(Error::Closed));
            let (active, queued) = {
                let buffer = buffer.lock().unwrap();
                (buffer.active, buffer.samples.len())
            };
            let result = poll(&mut pin!(session.close()), Waker::noop());
            release.send(()).unwrap();
            let closed = first.join().unwrap();
            assert_eq!((active, queued), (None, 0));
            assert_eq!(result, Poll::Ready(closed));
        });
    });
}

#[test]
fn close_retires_a_wait_while_the_producers_wake_is_in_flight() {
    let session = fixture();
    let before = session.snapshot();
    let mut subscriber = session.subscribe().unwrap();
    let (waker, entered, release) = pausing_waker();
    let mut wait = subscriber.next_batch(before.cursor(), 1);
    assert!(poll(&mut wait, &waker).is_pending());

    thread::scope(|scope| {
        let producer = scope.spawn(|| {
            session
                .update(before.context, 1, Update::MicPermission(true))
                .unwrap();
        });
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(ready(session.close()).view.phase, Phase::Closed);
        assert_eq!(poll(&mut wait, &waker), Poll::Ready(Err(Error::Closed)));
        release.send(()).unwrap();
        producer.join().unwrap();
    });
}

#[test]
fn existing_subscriber_acknowledges_shutdown_receipts_by_exact_identity() {
    let session = fixture();
    let mut subscriber = session.subscribe().unwrap();
    let old = session.snapshot().context;
    let current = Context::new(old.server, old.identity, id(4));
    session.submit(send(old, 1)).unwrap();
    session.update(old, 1, Update::Lost).unwrap();
    session.reconnect(current, id(5), &keys(current)).unwrap();
    let current = session.snapshot().context;
    let pending = send(current, 1);
    session.submit(pending).unwrap();

    let closed = ready(session.close());
    let recovery = session.recover();
    let [prior, last] = recovery.terminal_receipts[..] else {
        panic!("both epochs must be recoverable");
    };
    assert_eq!(prior.command, send(old, 1));
    assert_eq!(last.command, pending);
    assert_eq!(last.outcome, Outcome::Uncertain);
    let identity = last.identity();
    assert_eq!(
        subscriber.acknowledge_receipt(ReceiptId {
            request: id(9),
            ..identity
        }),
        Err(Error::WrongTarget)
    );
    let mut wrong_server = current;
    wrong_server.server = id(9);
    let mut wrong_identity = current;
    wrong_identity.identity = id(9);
    let mut wrong_epoch = current;
    wrong_epoch.epoch = id(9);
    for wrong in [wrong_server, wrong_identity, wrong_epoch] {
        assert_eq!(
            subscriber.acknowledge_receipt(ReceiptId {
                context: wrong,
                ..identity
            }),
            Err(Error::WrongTarget)
        );
        assert_eq!(session.recover(), recovery);
    }
    subscriber.acknowledge_receipt(identity).unwrap();
    let after = session.recover();
    assert_eq!(after.terminal_receipts, [prior]);
    assert_eq!(after.snapshot.revision, closed.revision + 1);
    assert_eq!(after.snapshot.view, closed.view);
    assert_eq!(session.tree(closed.cursor()), Err(Error::Stale));
    assert_eq!(
        subscriber.acknowledge_receipt(identity),
        Err(Error::WrongTarget)
    );
    assert_eq!(session.recover(), after);
    subscriber.acknowledge_receipt(prior.identity()).unwrap();
    assert!(session.recover().terminal_receipts.is_empty());
    assert_eq!(
        ready(subscriber.next_batch(closed.cursor(), 1)),
        Err(Error::Closed)
    );
}

const TIMEOUT: Duration = Duration::from_secs(5);

// Keep even a regression that deadlocks a port callback bounded for the test runner.
fn bounded(test: impl FnOnce() + Send + 'static) {
    let (done, finished) = mpsc::channel();
    let runner = thread::spawn(move || {
        test();
        done.send(()).unwrap();
    });
    if finished.recv_timeout(TIMEOUT) == Err(mpsc::RecvTimeoutError::Timeout) {
        panic!("shutdown blocked a host operation");
    }
    runner.join().unwrap();
}

struct HostTransport {
    inner: MockTransport,
    on_disconnect: Option<Box<dyn FnOnce(Context) + Send>>,
    on_drop: Option<Box<dyn FnOnce() + Send>>,
    terminal_on_disconnect: bool,
}

impl Transport for HostTransport {
    fn enqueue(&mut self, command: Command) -> Result<(), Error> {
        self.inner.enqueue(command)
    }

    fn complete(&mut self, context: Context, id: NonZeroU64) {
        self.inner.complete(context, id);
    }

    fn cancel(&mut self, context: Context, id: NonZeroU64) {
        self.inner.cancel(context, id);
    }

    fn disconnect(&mut self, context: Context) {
        self.inner.disconnect(context);
        if let Some(callback) = self.on_disconnect.take() {
            callback(context);
        }
    }

    fn terminal_failure(&self, _: Context) -> bool {
        self.terminal_on_disconnect && self.inner.disconnects > 0
    }
}

impl Drop for HostTransport {
    fn drop(&mut self) {
        if let Some(callback) = self.on_drop.take() {
            callback();
        }
    }
}

type HostSession = Session<HostTransport, MockAudio, FakeClock>;

fn host_session(transport: HostTransport) -> HostSession {
    Session::open(
        Control::ready(
            candidate(),
            id(4),
            &keys(candidate()),
            transport,
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap(),
    )
}

#[test]
fn terminal_transport_loss_closes_the_facade_and_preserves_recovery() {
    bounded(|| {
        let (dropped, disposed) = mpsc::channel();
        let session = Arc::<HostSession>::new_cyclic(|weak| {
            let weak = weak.clone();
            host_session(HostTransport {
                inner: MockTransport::default(),
                on_disconnect: None,
                on_drop: Some(Box::new(move || {
                    if let Some(session) = weak.upgrade() {
                        dropped.send(session.recover()).unwrap();
                    }
                })),
                terminal_on_disconnect: true,
            })
        });
        start_capture(&session);
        let context = session.snapshot().context;
        let pending = send(context, 2);
        session.submit(pending).unwrap();

        let mut subscriber = session.subscribe().unwrap();
        let mut wait = subscriber.next_batch(session.snapshot().cursor(), 1);
        let (waker, waking, release) = pausing_waker();
        assert!(poll(&mut wait, &waker).is_pending());
        let (batch, admission, recovery, disposal) = thread::scope(|scope| {
            let producer = scope.spawn(|| session.update(context, 3, Update::Lost));
            waking.recv_timeout(TIMEOUT).unwrap();
            let batch = poll(&mut wait, &waker);
            let admission = session.subscribe().err();
            let recovery = session.recover();
            let disposal = disposed.try_recv();
            release.send(()).unwrap();
            assert_eq!(producer.join().unwrap(), Ok(()));
            (batch, admission, recovery, disposal)
        });

        let closed = recovery.snapshot;
        assert_eq!(closed.view.phase, Phase::Closed);
        assert!(!closed.view.microphone_open);
        assert_eq!(batch, Poll::Ready(Err(Error::Closed)));
        assert_eq!(admission, Some(Error::Closed));
        assert_eq!(disposal, Err(mpsc::TryRecvError::Empty));
        assert_eq!(disposed.try_recv().unwrap(), recovery);
        assert_eq!(ready(session.close()), closed);
        assert_eq!(session.tree(closed.cursor()).unwrap(), []);

        drop(wait);
        assert_eq!(
            ready(subscriber.next_batch(closed.cursor(), 1)),
            Err(Error::Closed)
        );
        let [receipt] = recovery.terminal_receipts[..] else {
            panic!("the pending write must have a terminal receipt");
        };
        assert_eq!(receipt.command, pending);
        assert_eq!(receipt.outcome, Outcome::Uncertain);
        subscriber.acknowledge_receipt(receipt.identity()).unwrap();
        assert!(session.recover().terminal_receipts.is_empty());
        drop(subscriber);
        assert!(matches!(session.subscribe(), Err(Error::Closed)));
    });
}

#[test]
fn transport_drop_joins_a_worker_reporting_a_late_update() {
    bounded(|| {
        let (registration, registered) = mpsc::channel();
        let (stop, stopping) = mpsc::channel::<Arc<HostSession>>();
        let worker = thread::spawn(move || {
            let context = registered.recv_timeout(TIMEOUT).unwrap();
            let session = stopping.recv_timeout(TIMEOUT).unwrap();
            assert_eq!(
                session.update(context, 1, Update::Ack(id(1), true)),
                Err(Error::Closed)
            );
            session.recover()
        });
        let (done, joined) = mpsc::channel();
        let session = Arc::<HostSession>::new_cyclic(|weak| {
            let weak = weak.clone();
            host_session(HostTransport {
                on_drop: Some(Box::new(move || {
                    stop.send(weak.upgrade().unwrap()).unwrap();
                    done.send(worker.join().unwrap()).unwrap();
                })),
                inner: MockTransport::default(),
                on_disconnect: None,
                terminal_on_disconnect: false,
            })
        });
        let context = session.snapshot().context;
        registration.send(context).unwrap();
        session.submit(send(context, 1)).unwrap();
        let closed = ready(session.close());
        let at_drop = joined.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(at_drop.snapshot, closed);
        assert_eq!(at_drop.terminal_receipts[0].outcome, Outcome::Uncertain);
        assert_eq!(at_drop, session.recover());
    });
}

#[test]
fn disconnect_can_reenter_while_a_competing_close_waits_for_the_final_snapshot() {
    bounded(|| {
        let (entered, paused) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        let (subscriber_done, subscriber_finished) = mpsc::channel();
        let competing = Arc::new(WakeCount::default());
        let session = Arc::<HostSession>::new_cyclic(|weak| {
            let weak = weak.clone();
            let notified = competing.clone();
            host_session(HostTransport {
                on_disconnect: Some(Box::new(move |context| {
                    let session = weak.upgrade().unwrap();
                    assert_eq!(session.update(context, 1, Update::Lost), Err(Error::Closed));
                    entered.send(()).unwrap();
                    release.recv_timeout(TIMEOUT).unwrap();
                })),
                inner: MockTransport::default(),
                on_drop: Some(Box::new(move || {
                    // Destructors may join workers driving either wait.
                    assert_eq!(notified.0.load(Ordering::Relaxed), 1);
                    subscriber_finished.recv_timeout(TIMEOUT).unwrap();
                })),
                terminal_on_disconnect: false,
            })
        });
        let context = session.snapshot().context;
        session.submit(send(context, 1)).unwrap();
        let before = session.recover();
        let mut subscriber = session.subscribe().unwrap();
        let mut wait = subscriber.next_batch(before.snapshot.cursor(), 1);
        let (waker, waking, release_wake) = pausing_waker();
        assert!(poll(&mut wait, &waker).is_pending());

        let owner = session.clone();
        let first = thread::spawn(move || ready(owner.close()));
        paused.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(session.recover(), before);
        assert_eq!(session.snapshot(), before.snapshot);
        assert_eq!(
            session.named_tree(before.snapshot.cursor()),
            Err(Error::Closed)
        );
        assert_eq!(waking.try_recv(), Err(mpsc::TryRecvError::Empty));
        assert_eq!(session.submit(send(context, 2)), Err(Error::Closed));
        assert!(matches!(session.subscribe(), Err(Error::Closed)));
        assert_eq!(poll(&mut wait, &waker), Poll::Ready(Err(Error::Closed)));
        drop(wait);
        let canceled = Arc::new(WakeCount::default());
        let cancel_waker = Waker::from(canceled.clone());
        {
            let mut cancel = pin!(session.close());
            assert!(cancel
                .as_mut()
                .poll(&mut TaskContext::from_waker(&cancel_waker))
                .is_pending());
        }
        assert_eq!(Arc::strong_count(&canceled), 2);
        let mut second = pin!(session.close());
        assert!(second
            .as_mut()
            .poll(&mut TaskContext::from_waker(&cancel_waker))
            .is_pending());
        let competing_waker = Waker::from(competing.clone());
        let mut cx = TaskContext::from_waker(&competing_waker);
        assert!(second.as_mut().poll(&mut cx).is_pending());
        assert_eq!(Arc::strong_count(&canceled), 2);
        resume.send(()).unwrap();
        waking.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(canceled.0.load(Ordering::Relaxed), 0);
        assert_eq!(competing.0.load(Ordering::Relaxed), 1);
        let closed = session.recover().snapshot;
        assert_eq!(closed.view.phase, Phase::Closed);
        assert_eq!(closed.view.message.unwrap().outcome, Outcome::Uncertain);
        subscriber
            .acknowledge_receipt(closed.view.message.unwrap().identity())
            .unwrap();
        assert_eq!(session.snapshot().revision, closed.revision + 1);
        assert_eq!(second.as_mut().poll(&mut cx), Poll::Ready(closed));
        subscriber_done.send(()).unwrap();
        release_wake.send(()).unwrap();
        assert_eq!(first.join().unwrap(), closed);
    });
}
