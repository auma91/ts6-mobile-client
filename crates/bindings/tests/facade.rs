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
    Batch, Change, Command, Context, Cursor, Error, Session, Update, MAX_BATCH_BYTES,
    MAX_BATCH_CHANGES, MAX_HISTORY_PAYLOAD_BYTES, SCHEMA,
};
use ts6_session::control::{
    AudioCapture, Capability, Control, Evidence, Intent, Outcome, Permissions, Phase, Target,
    HISTORY,
};
use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey, MockTransport};
use ts6_session::ports::{AudioSource, Transport};

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

type Fixture = Session<MockTransport, MockAudio, FakeClock>;

fn context() -> Context {
    Context {
        server: id(1),
        identity: id(2),
        epoch: id(3),
    }
}

fn keys(context: Context) -> MockKey {
    MockKey {
        server: context.server,
        identity: context.identity,
        locked: false,
    }
}

fn fixture() -> Fixture {
    let context = context();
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
    let context = Context {
        epoch: id(old.context.epoch.get() + 1),
        ..old.context
    };
    session.reconnect(context, id(5), &keys(context)).unwrap();
    assert_eq!(wakes.0.load(Ordering::Relaxed), 1);
    assert_eq!(poll(&mut wait, &waker), Poll::Ready(Ok(Batch::Resync)));
    let recovery = session.recover();
    assert_eq!(recovery.snapshot.context, context);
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

#[test]
fn competing_closes_wake_once_and_release_ports_while_session_is_retained() {
    let counts = Arc::new(PortCounts::default());
    let context = context();
    let room = id(4);
    let session = Session::open(
        Control::ready(
            context,
            room,
            &keys(context),
            TrackedTransport(counts.clone(), MockTransport::default()),
            TrackedAudio(counts.clone(), MockAudio::default()),
            FakeClock::default(),
        )
        .unwrap(),
    );
    assert_eq!(Arc::strong_count(&counts), 3);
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
        ready(session.close())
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

#[test]
fn close_retires_a_wait_while_the_producers_wake_is_in_flight() {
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
                .recv_timeout(Duration::from_secs(5))
                .expect("close must proceed while the executor wake is in flight");
        }
    }

    let session = fixture();
    let before = session.snapshot();
    let mut subscriber = session.subscribe().unwrap();
    let (started, entered) = mpsc::sync_channel(1);
    let (release, resume) = mpsc::sync_channel(1);
    let waker = Waker::from(Arc::new(PausingWake {
        started,
        resume: Mutex::new(resume),
    }));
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
