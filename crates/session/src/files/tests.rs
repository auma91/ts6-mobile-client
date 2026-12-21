use super::*;
use crate::control::{DenialReason, Evidence, ACK_TIMEOUT_MS};
use crate::ports::mock::{MockAudio, MockKey, MockTransport};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn id(value: u64) -> Id {
    Id::new(value).expect("a synthetic ID is nonzero")
}

fn selection(direction: Direction) -> Selection {
    Selection {
        direction,
        file: id(80),
        local: id(90),
    }
}

fn candidate(epoch: u64) -> Context {
    Context::new(id(10), id(20), id(epoch))
}

fn keys() -> MockKey {
    MockKey {
        server: id(10),
        identity: id(20),
        locked: false,
    }
}

#[derive(Default, Clone)]
struct TestClock(Rc<Cell<u64>>);

impl Clock for TestClock {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

struct Staging {
    id: ReceiptId,
    approved: Offer,
    cursor: usize,
    bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Callback {
    Inspect(Id),
    FinalInspect,
    Open,
    Read,
    Stage,
    Publish,
}

struct MemoryIo {
    transport: MockTransport,
    access: Access,
    source: Vec<u8>,
    staged: Vec<Staging>,
    revoked: Option<Id>,
    published: Option<(Target, Vec<u8>)>,
    cleanups: Vec<ReceiptId>,
    read_limit: usize,
    fail_open: bool,
    fail_stage: bool,
    publish_error: Option<PublishError>,
    expire: Option<(Callback, TestClock)>,
    calls: Vec<Callback>,
}

impl MemoryIo {
    fn new(source: Vec<u8>) -> Self {
        Self {
            transport: MockTransport::default(),
            access: Access {
                permission: Capability::Available(Evidence::Synthetic),
                bytes: source.len() as u64,
                max_bytes: 100_000,
                quota: Some(100_000),
                revision: 1,
            },
            source,
            staged: Vec::new(),
            revoked: None,
            published: None,
            cleanups: Vec::new(),
            read_limit: 0,
            fail_open: false,
            fail_stage: false,
            publish_error: None,
            expire: None,
            calls: Vec::new(),
        }
    }

    fn record(&mut self, callback: Callback) {
        self.calls.push(callback);
        if let Some((trigger, clock)) = &self.expire {
            if *trigger == callback {
                clock.0.set(IDLE_MS);
            }
        }
    }
}

#[derive(Clone)]
struct Port(Rc<RefCell<MemoryIo>>);

impl Transport for Port {
    fn enqueue(&mut self, command: Command) -> Result<(), control::Error> {
        self.0.borrow_mut().transport.enqueue(command)
    }

    fn complete(&mut self, context: Context, id: RequestId) {
        self.0.borrow_mut().transport.complete(context, id);
    }

    fn cancel(&mut self, context: Context, id: RequestId) {
        self.0.borrow_mut().transport.cancel(context, id);
    }

    fn disconnect(&mut self, context: Context) {
        self.0.borrow_mut().transport.disconnect(context);
    }
}

impl FileIo for Port {
    fn inspect(&self, target: Target) -> Result<Access, IoError> {
        assert_eq!(target.context.server, id(10));
        assert_eq!(target.context.identity, id(20));
        assert!([id(80), id(81)].contains(&target.selection.file));
        assert!([id(90), id(91)].contains(&target.selection.local));
        let mut io = self.0.borrow_mut();
        let callback = if io.calls.last() == Some(&Callback::Read) {
            Callback::FinalInspect
        } else {
            Callback::Inspect(target.selection.file)
        };
        io.record(callback);
        if io.revoked == Some(target.selection.local) {
            return Err(IoError);
        }
        Ok(io.access)
    }

    fn open(
        &mut self,
        id: ReceiptId,
        approved: Offer,
        deadline: IoDeadline<'_>,
    ) -> Result<(), IoError> {
        let mut io = self.0.borrow_mut();
        io.record(Callback::Open);
        assert_eq!(id.context, approved.target().context);
        assert_eq!(io.access.revision, approved.access().revision);
        assert!(io.staged.iter().all(|s| s.id != id));
        deadline.check()?;
        io.staged.push(Staging {
            id,
            approved,
            cursor: 0,
            bytes: Vec::new(),
        });
        if io.fail_open {
            return Err(IoError);
        }
        Ok(())
    }

    fn read(
        &mut self,
        id: ReceiptId,
        buffer: &mut [u8],
        deadline: IoDeadline<'_>,
    ) -> Result<usize, IoError> {
        let mut io = self.0.borrow_mut();
        io.record(Callback::Read);
        let io = &mut *io;
        let staged = io.staged.iter_mut().find(|s| s.id == id).ok_or(IoError)?;
        assert!((1..=CHUNK_BYTES).contains(&buffer.len()));
        let remaining = &io.source[staged.cursor..];
        let count = buffer.len().min(remaining.len());
        deadline.check()?;
        buffer[..count].copy_from_slice(&remaining[..count]);
        staged.cursor += count;
        io.read_limit = io.read_limit.max(buffer.len());
        Ok(count)
    }

    fn stage(
        &mut self,
        id: ReceiptId,
        bytes: &[u8],
        deadline: IoDeadline<'_>,
    ) -> Result<(), IoError> {
        let mut io = self.0.borrow_mut();
        io.record(Callback::Stage);
        let staged = io.staged.iter_mut().find(|s| s.id == id).ok_or(IoError)?;
        deadline.check()?;
        staged.bytes.extend_from_slice(bytes);
        if io.fail_stage {
            return Err(IoError);
        }
        Ok(())
    }

    fn publish(
        &mut self,
        id: ReceiptId,
        approved: Offer,
        deadline: IoDeadline<'_>,
    ) -> Result<(), PublishError> {
        let mut io = self.0.borrow_mut();
        let staged = io
            .staged
            .iter()
            .find(|s| s.id == id)
            .expect("publication requires staging");
        assert_eq!((staged.id, staged.approved), (id, approved));
        assert_eq!(io.access.revision, approved.access().revision);
        let bytes = staged.bytes.clone();
        deadline.check().map_err(|_| PublishError::Expired)?;
        if io.publish_error != Some(PublishError::Failed) {
            io.published = Some((approved.target(), bytes));
        }
        io.record(Callback::Publish);
        io.publish_error.map_or(Ok(()), Err)
    }

    fn cleanup(&mut self, id: ReceiptId) {
        let mut io = self.0.borrow_mut();
        if let Some(index) = io.staged.iter().position(|s| s.id == id) {
            io.staged.remove(index);
        }
        io.cleanups.push(id);
    }
}

type Client = Files<Port, MockAudio, TestClock, Port>;

const IDLE_MS: u64 = 100;
const STALE: Error = Error::Control(control::Error::Stale);
const NOT_READY: Error = Error::Control(control::Error::NotReady);

fn client(source: Vec<u8>) -> (Client, Port, TestClock) {
    let io = Port(Rc::new(RefCell::new(MemoryIo::new(source))));
    let clock = TestClock::default();
    let control = Control::ready(
        candidate(1),
        id(30),
        &keys(),
        io.clone(),
        MockAudio::default(),
        clock.clone(),
    )
    .unwrap();
    (
        Files::new(control, io.clone(), clock.clone(), id(IDLE_MS)),
        io,
        clock,
    )
}

fn approve(client: &mut Client, direction: Direction, request: u64) -> (Offer, ReceiptId) {
    let offer = client.offer(selection(direction)).unwrap();
    let receipt = client.approve(offer, id(request)).unwrap();
    (offer, receipt)
}

fn ack(client: &mut Client, receipt: ReceiptId, sequence: u64, accepted: bool) {
    client
        .update(
            receipt.context,
            sequence,
            Update::Ack(receipt.request, accepted),
        )
        .unwrap();
}

fn status(client: &Client) -> Status {
    client.progress().unwrap().status
}

fn control_outcome(client: &Client, id: ReceiptId) -> Outcome {
    let control = client.control();
    control
        .terminal_receipts(control.snapshot().cursor())
        .unwrap()
        .iter()
        .find(|receipt| receipt.identity() == id)
        .unwrap()
        .outcome
}

#[test]
fn upload_negotiation_distinguishes_the_approved_lengths() {
    fn queued_intent(size: usize) -> Intent {
        let (mut client, io, _) = client(vec![0; size]);
        approve(&mut client, Direction::Upload, 1);
        let queued = io.0.borrow().transport.queued.front().unwrap().intent;
        queued
    }
    assert_ne!(queued_intent(3), queued_intent(7));
}

#[test]
fn explicit_approval_ack_chunks_and_eof_gate_both_directions() {
    let bytes: Vec<_> = (0..CHUNK_BYTES + 19).map(|n| (n % 251) as u8).collect();
    for direction in [Direction::Upload, Direction::Download] {
        let (mut client, io, clock) = client(bytes.clone());
        let offer = client.offer(selection(direction)).unwrap();
        let target = offer.target();
        assert_ne!(target.context, candidate(1));
        assert_eq!(offer.access().quota, Some(100_000));
        assert_eq!(io.0.borrow().transport.sent, 0);
        assert!(io.0.borrow().staged.is_empty());

        let receipt = client.approve(offer, id(1)).unwrap();
        assert_eq!(
            io.0.borrow().transport.queued.front(),
            Some(&Command {
                schema: control::SCHEMA,
                context: target.context,
                id: id(1),
                intent: Intent::NegotiateTransfer {
                    channel: id(30),
                    file: target.selection.file,
                    direction,
                    bytes: bytes.len() as u64,
                },
            })
        );
        assert_eq!(client.pump(receipt, 0), Err(NOT_READY));
        assert_eq!(status(&client), Status::AwaitingAck);
        assert!(io.0.borrow().staged.is_empty());
        ack(&mut client, receipt, 1, true);
        assert_eq!(control_outcome(&client, receipt), Outcome::Accepted);
        assert_eq!(status(&client), Status::Transferring);
        client.acknowledge_receipt(receipt).unwrap();
        assert_eq!(
            client.update(receipt.context, 1, Update::Ack(receipt.request, true)),
            Err(control::Error::Duplicate)
        );
        assert_eq!(
            client.update(receipt.context, 2, Update::Ack(receipt.request, true)),
            Err(control::Error::WrongTarget)
        );

        clock.0.set(IDLE_MS - 1);
        client.pump(receipt, 0).unwrap();
        assert_eq!(client.progress().unwrap().bytes, CHUNK_BYTES as u64);
        assert_eq!(client.pump(receipt, 0), Err(STALE));
        clock.0.set(IDLE_MS);
        client.pump(receipt, CHUNK_BYTES as u64).unwrap();
        assert!(io.0.borrow().published.is_none());
        client.pump(receipt, bytes.len() as u64).unwrap();
        assert_eq!(status(&client), Status::Complete);
        assert_eq!(client.pump(receipt, bytes.len() as u64), Err(STALE));

        let io = io.0.borrow();
        assert_eq!(io.published, Some((target, bytes.clone())));
        assert_eq!(io.read_limit, CHUNK_BYTES);
        assert_eq!(io.cleanups, [receipt]);
        assert!(io.staged.is_empty());
    }
}

#[test]
fn offer_checks_permission_quota_size_and_both_revisions() {
    let (mut client, io, _) = client(vec![1, 2, 3]);
    let selection = selection(Direction::Upload);
    let allowed = io.0.borrow().access;
    let first = client.offer(selection).unwrap();
    for (access, error) in [
        (
            Access {
                permission: Capability::Unknown,
                ..allowed
            },
            control::Error::Unverified.into(),
        ),
        (
            Access {
                permission: Capability::Denied(
                    DenialReason::PermissionMissing,
                    Evidence::Synthetic,
                ),
                ..allowed
            },
            control::Error::Denied.into(),
        ),
        (
            Access {
                max_bytes: 2,
                ..allowed
            },
            Error::Size,
        ),
        (
            Access {
                quota: Some(2),
                ..allowed
            },
            Error::Quota,
        ),
        (
            Access {
                quota: None,
                ..allowed
            },
            Error::Quota,
        ),
    ] {
        io.0.borrow_mut().access = access;
        assert_eq!(client.offer(selection), Err(error));
        assert_eq!(client.approve(first, id(1)), Err(error));
    }
    io.0.borrow_mut().access = Access {
        revision: 2,
        ..allowed
    };
    assert_eq!(client.approve(first, id(1)), Err(STALE));
    let second = client.offer(selection).unwrap();
    client
        .update(second.target().context, 1, Update::MicPermission(true))
        .unwrap();
    assert_eq!(client.approve(second, id(1)), Err(STALE));
    assert_eq!(io.0.borrow().transport.sent, 0);
    assert!(io.0.borrow().staged.is_empty());
}

#[test]
fn denial_and_pre_ack_cancel_never_open_io() {
    let (mut client, io, _) = client(vec![1]);
    let (_, denied) = approve(&mut client, Direction::Upload, 1);
    ack(&mut client, denied, 1, false);
    assert_eq!(control_outcome(&client, denied), Outcome::Denied);
    assert_eq!(
        status(&client),
        Status::Failed(control::Error::Denied.into())
    );

    let (_, canceled) = approve(&mut client, Direction::Download, 2);
    assert_eq!(
        client.cancel(canceled, id(2)),
        Err(control::Error::Duplicate.into())
    );
    assert_eq!(status(&client), Status::AwaitingAck);
    client.cancel(canceled, id(3)).unwrap();
    assert_eq!(control_outcome(&client, canceled), Outcome::Aborted);
    assert_eq!(status(&client), Status::Canceled);
    assert_eq!(client.cancel(canceled, id(4)), Err(STALE));
    assert_eq!(
        client.update(canceled.context, 2, Update::Ack(canceled.request, true)),
        Err(control::Error::WrongTarget)
    );
    assert_eq!(io.0.borrow().transport.cancellations, 1);
    assert!(io.0.borrow().staged.is_empty());
    assert!(io.0.borrow().cleanups.is_empty());
}

#[test]
fn restored_permission_and_delayed_ack_cannot_revive_a_retired_offer() {
    let (mut client, io, _) = client(vec![1]);
    let (offer, receipt) = approve(&mut client, Direction::Upload, 1);
    io.0.borrow_mut().access.permission = Capability::Unknown;
    client.tick();
    assert_eq!(
        status(&client),
        Status::Failed(control::Error::Unverified.into())
    );
    assert!(io.0.borrow().transport.queued.is_empty());
    assert_eq!(io.0.borrow().transport.cancellations, 1);
    assert_eq!(control_outcome(&client, receipt), Outcome::Aborted);
    io.0.borrow_mut().access = offer.access();
    assert_eq!(
        client.update(receipt.context, 1, Update::Ack(receipt.request, true)),
        Err(control::Error::WrongTarget)
    );
    assert_eq!(
        status(&client),
        Status::Failed(control::Error::Unverified.into())
    );
    assert_eq!(client.pump(receipt, 0), Err(STALE));
    assert!(io.0.borrow().staged.is_empty());
    let (_, next) = approve(&mut client, Direction::Upload, 2);
    ack(&mut client, next, 2, true);
    assert_eq!(status(&client), Status::Transferring);
    assert_eq!(io.0.borrow().transport.cancellations, 1);
}

#[test]
fn transport_can_distinguish_directions_for_the_same_object() {
    let (mut client, io, _) = client(vec![1]);
    let (_, upload) = approve(&mut client, Direction::Upload, 1);
    let first = io.0.borrow().transport.queued[0].intent;
    client.cancel(upload, id(2)).unwrap();
    approve(&mut client, Direction::Download, 3);
    let second = io.0.borrow().transport.queued[0].intent;
    assert_ne!(first, second);
}

#[test]
fn legacy_transfers_remain_exclusive_and_neither_action_bypasses_approval() {
    let (mut client, io, _) = client(vec![1]);
    let context = client.control().snapshot().context;
    let command = |n, intent| Command {
        schema: control::SCHEMA,
        context,
        id: id(n),
        intent,
    };
    let legacy = Intent::Transfer {
        channel: id(30),
        file: id(80),
    };
    let directed = Intent::NegotiateTransfer {
        channel: id(30),
        file: id(81),
        direction: Direction::Upload,
        bytes: 3,
    };
    for intent in [legacy, directed] {
        assert_eq!(
            client.submit(command(1, intent)),
            Err(control::Error::WrongTarget)
        );
    }
    assert_eq!(io.0.borrow().transport.sent, 0);

    // Exercise the standalone Control API directly, outside the Files workflow.
    client.control.submit(command(1, legacy)).unwrap();
    for intent in [legacy, directed] {
        assert_eq!(
            client.control.submit(command(2, intent)),
            Err(control::Error::Busy)
        );
    }
    client
        .control
        .submit(command(2, Intent::Abort(id(1))))
        .unwrap();
    client.control.submit(command(3, directed)).unwrap();
    assert_eq!(
        client.control.submit(command(4, legacy)),
        Err(control::Error::Busy)
    );
}

fn other_selection() -> Selection {
    Selection {
        direction: Direction::Download,
        file: id(81),
        local: id(91),
    }
}

fn results(client: &Client) -> &[Progress] {
    client
        .terminal_results(client.control().snapshot().cursor())
        .unwrap()
}

#[test]
fn interleaved_data_survives_reverse_acks_and_sibling_cancellation() {
    let (mut client, io, _) = client(vec![1, 2]);
    let (_, first) = approve(&mut client, Direction::Upload, 1);
    let offer = client.offer(other_selection()).unwrap();
    let second = client.approve(offer, id(2)).unwrap();
    ack(&mut client, second, 1, true);
    client.acknowledge_receipt(second).unwrap();
    client.pump(second, 0).unwrap();
    assert_eq!(client.pump(first, 0), Err(NOT_READY));
    ack(&mut client, first, 2, true);
    client.pump(first, 0).unwrap();
    assert_eq!(io.0.borrow().staged.len(), 2);
    assert_eq!(
        client
            .active_progress()
            .map(|p| (p.id, p.bytes))
            .collect::<Vec<_>>(),
        [(first, 2), (second, 2)]
    );
    let cursor = client.control().snapshot().cursor();
    let upload = TransferRow {
        direction: Direction::Upload,
        channel: id(30),
        progress: Progress {
            id: first,
            bytes: 2,
            total: 2,
            status: Status::Transferring,
        },
    };
    let download = TransferRow {
        direction: Direction::Download,
        progress: Progress {
            id: second,
            ..upload.progress
        },
        ..upload
    };
    let rows = client.transfer_rows(cursor).unwrap();
    assert_eq!(rows.active, [upload, download]);
    assert!(rows.terminal.is_empty());

    client.cancel(first, id(3)).unwrap();
    assert_eq!(client.pump(first, 2), Err(STALE));
    assert_eq!(client.transfer_rows(cursor), Err(control::Error::Stale));
    let rows = client
        .transfer_rows(client.control().snapshot().cursor())
        .unwrap();
    assert_eq!(rows.active, [download]);
    let canceled = TransferRow {
        progress: Progress {
            status: Status::Canceled,
            ..upload.progress
        },
        ..upload
    };
    assert_eq!(rows.terminal, [canceled]);

    client.pump(second, 2).unwrap();
    assert_eq!(io.0.borrow().published, Some((offer.target(), vec![1, 2])));
    assert_eq!(io.0.borrow().cleanups, [first, second]);
    assert_eq!(
        results(&client)
            .iter()
            .map(|p| (p.id, p.status))
            .collect::<Vec<_>>(),
        [(first, Status::Canceled), (second, Status::Complete)]
    );
    let rows = client
        .transfer_rows(client.control().snapshot().cursor())
        .unwrap();
    assert!(rows.active.is_empty());
    assert_eq!(
        rows.terminal,
        [
            canceled,
            TransferRow {
                progress: Progress {
                    status: Status::Complete,
                    ..download.progress
                },
                ..download
            },
        ]
    );
}

#[test]
fn local_failure_and_timeout_retire_only_the_due_negotiation() {
    for revoked in [true, false] {
        let (mut client, io, clock) = client(vec![1]);
        let (_, first) = approve(&mut client, Direction::Download, 1);
        clock.0.set(10);
        let second = client
            .approve(client.offer(other_selection()).unwrap(), id(2))
            .unwrap();
        let expected = if revoked {
            io.0.borrow_mut().revoked = Some(id(90));
            (Outcome::Aborted, Status::Failed(Error::Io))
        } else {
            clock.0.set(ACK_TIMEOUT_MS);
            (Outcome::Uncertain, Status::Uncertain)
        };
        client.tick();
        assert_eq!(
            (control_outcome(&client, first), results(&client)[0].status),
            expected
        );
        assert_eq!(client.active_progress().next().unwrap().id, second);
        assert_eq!(io.0.borrow().transport.queued.len(), 1);
        assert_eq!(io.0.borrow().transport.queued[0].id, second.request);
        ack(&mut client, second, 1, true);
        assert_eq!(status(&client), Status::Transferring);
    }
}

#[test]
fn disconnect_retires_all_pending_and_results_survive_request_reuse() {
    let (mut client, io, _) = client(vec![1]);
    let (_, first) = approve(&mut client, Direction::Upload, 1);
    let second = client
        .approve(client.offer(other_selection()).unwrap(), id(2))
        .unwrap();
    client.update(first.context, 1, Update::Lost).unwrap();
    assert_eq!(io.0.borrow().transport.cancellations, 2);
    assert_eq!(control_outcome(&client, first), Outcome::Aborted);
    assert_eq!(control_outcome(&client, second), Outcome::Aborted);
    let old_cursor = client.control().snapshot().cursor();
    client.reconnect(candidate(2), id(31), &keys()).unwrap();
    assert_eq!(client.transfer_rows(old_cursor), Err(control::Error::Stale));
    let (_, next) = approve(&mut client, Direction::Download, 1);
    assert_eq!(next.request, first.request);
    assert_ne!(next.context, first.context);
    assert_eq!(client.cancel(first, id(2)), Err(STALE));
    let cursor = client.control().snapshot().cursor();
    let rows = client.transfer_rows(cursor).unwrap();
    assert_eq!(
        rows.active,
        [TransferRow {
            direction: Direction::Download,
            channel: id(31),
            progress: Progress {
                id: next,
                bytes: 0,
                total: 1,
                status: Status::AwaitingAck,
            },
        }]
    );
    assert_eq!(
        rows.terminal
            .iter()
            .map(|r| (r.progress.id, r.direction, r.channel, r.progress.status))
            .collect::<Vec<_>>(),
        [
            (first, Direction::Upload, id(30), Status::Canceled),
            (second, Direction::Download, id(30), Status::Canceled),
        ]
    );
    assert_eq!(
        client.acknowledge_result(next),
        Err(control::Error::WrongTarget)
    );
    client.acknowledge_result(first).unwrap();
    assert_eq!(client.transfer_rows(cursor), Err(control::Error::Stale));
    let refreshed = client
        .transfer_rows(client.control().snapshot().cursor())
        .unwrap();
    assert_eq!(refreshed.active, rows.active);
    assert_eq!(refreshed.terminal.as_slice(), &rows.terminal[1..]);

    ack(&mut client, next, 1, false);
    client.close();
    assert_eq!(
        results(&client)
            .iter()
            .map(|p| (p.id, p.status))
            .collect::<Vec<_>>(),
        [
            (second, Status::Canceled),
            (next, Status::Failed(control::Error::Denied.into()))
        ]
    );
}

#[test]
fn full_result_journal_reserves_pending_slots_and_recovers_after_resync() {
    let (mut client, io, _) = client(Vec::new());
    let before = client.control().snapshot().cursor();
    let capacity = control::RECEIPT_CAPACITY as u64;
    for n in 1..capacity {
        let (_, receipt) = approve(&mut client, Direction::Upload, n);
        ack(&mut client, receipt, n, true);
        client.acknowledge_receipt(receipt).unwrap();
        client.pump(receipt, 0).unwrap();
    }
    let (_, last) = approve(&mut client, Direction::Upload, capacity);
    let extra = client.offer(other_selection()).unwrap();
    assert_eq!(
        client.approve(extra, id(capacity + 1)),
        Err(control::Error::Busy.into())
    );
    let rows = client
        .transfer_rows(client.control().snapshot().cursor())
        .unwrap();
    assert_eq!(rows.active.len(), 1);
    assert_eq!(
        rows.active.len() + rows.terminal.len(),
        control::RECEIPT_CAPACITY
    );
    client.cancel(last, id(capacity + 1)).unwrap();
    assert_eq!(
        client.control().next_batch(before, 1),
        control::Batch::Resync
    );
    assert_eq!(results(&client).len(), control::RECEIPT_CAPACITY);
    let first = results(&client)[0];
    assert_eq!((first.id.request, first.status), (id(1), Status::Complete));
    assert_eq!(results(&client).last().unwrap().status, Status::Canceled);
    assert_eq!(io.0.borrow().transport.sent, capacity);
    client.acknowledge_result(first.id).unwrap();
    approve(&mut client, Direction::Upload, capacity + 2);
}

#[test]
fn cancel_one_negotiation_while_another_is_pending() {
    let (mut client, io, _) = client(vec![1]);
    let (_, first) = approve(&mut client, Direction::Upload, 1);
    let second = client
        .approve(client.offer(other_selection()).unwrap(), id(2))
        .unwrap();
    client.cancel(first, id(3)).unwrap();
    assert_eq!(io.0.borrow().transport.queued.len(), 1);
    assert_eq!(io.0.borrow().transport.queued[0].id, second.request);
    assert_eq!(
        client.update(first.context, 1, Update::Ack(first.request, true)),
        Err(control::Error::WrongTarget)
    );
    ack(&mut client, second, 2, true);
    assert_eq!(control_outcome(&client, first), Outcome::Aborted);
    assert_eq!(control_outcome(&client, second), Outcome::Accepted);
}

#[test]
fn displayed_transfer_receipt_stays_bound_across_owner_rebuilds() {
    let (mut original, _, _) = client(vec![1]);
    let (_, original_id) = approve(&mut original, Direction::Upload, 1);
    let cursor = original.control().snapshot().cursor();
    let old_row = original.transfer_rows(cursor).unwrap().active.remove(0);
    original.cancel(original_id, id(2)).unwrap();
    let cursor = original.control().snapshot().cursor();
    let terminal_row = original.transfer_rows(cursor).unwrap().terminal.remove(0);
    drop(original);

    let (mut replacement, io, _) = client(vec![1]);
    let (_, current_id) = approve(&mut replacement, Direction::Upload, 1);
    let cursor = replacement.control().snapshot().cursor();
    let current_row = replacement.transfer_rows(cursor).unwrap().active.remove(0);
    assert_eq!(original_id.request, current_id.request);
    assert_eq!(old_row.direction, current_row.direction);
    assert_eq!(old_row.channel, current_row.channel);
    assert_eq!(original_id.context.epoch, current_id.context.epoch);
    assert_ne!(original_id.context, current_id.context);
    assert_eq!(terminal_row.progress.id, original_id);
    assert_eq!(replacement.cancel(old_row.progress.id, id(2)), Err(STALE));
    assert_eq!(
        replacement.cancel(terminal_row.progress.id, id(2)),
        Err(STALE)
    );
    assert_eq!(io.0.borrow().transport.cancellations, 0);
    assert_eq!(
        replacement.transfer_rows(cursor).unwrap().active,
        [current_row]
    );

    ack(&mut replacement, current_id, 1, true);
    let cursor = replacement.control().snapshot().cursor();
    let displayed = replacement.transfer_rows(cursor).unwrap().active.remove(0);
    replacement.pump(current_id, 0).unwrap();
    let rows = replacement.transfer_rows(cursor).unwrap();
    assert!(rows.active[0].progress.bytes > displayed.progress.bytes);

    replacement.cancel(displayed.progress.id, id(2)).unwrap();
    assert_eq!(replacement.active_progress().count(), 0);
    assert_eq!(results(&replacement)[0].status, Status::Canceled);
    assert_eq!(io.0.borrow().cleanups, [current_id]);
    assert_eq!(replacement.cancel(displayed.progress.id, id(3)), Err(STALE));
}

#[test]
fn failed_publication_survives_the_next_transfer() {
    let (mut client, io, _) = client(Vec::new());
    let (_, first) = approve(&mut client, Direction::Upload, 1);
    ack(&mut client, first, 1, true);
    io.0.borrow_mut().publish_error = Some(PublishError::Failed);
    let before = client.control().snapshot().cursor();
    client.pump(first, 0).unwrap();
    assert_eq!(status(&client), Status::Failed(Error::Io));
    assert_eq!(control_outcome(&client, first), Outcome::Accepted);
    assert!(matches!(client.control().next_batch(before, 1),
        control::Batch::Delta { to, changes, .. } if to.revision > before.revision && changes.len() == 1));
    let failed = client.progress().unwrap();
    client.acknowledge_receipt(first).unwrap();
    let (_, second) = approve(&mut client, Direction::Download, 2);
    assert_eq!(client.terminal_results(before), Err(control::Error::Stale));
    let now = client.control().snapshot().cursor();
    assert_eq!(client.terminal_results(now).unwrap(), &[failed]);
    assert_eq!(
        client.acknowledge_result(second),
        Err(control::Error::WrongTarget)
    );
    client.acknowledge_result(first).unwrap();
    assert_eq!(client.terminal_results(now), Err(control::Error::Stale));
    assert_eq!(
        client.acknowledge_result(first),
        Err(control::Error::WrongTarget)
    );
    assert!(client
        .terminal_results(client.control().snapshot().cursor())
        .unwrap()
        .is_empty());
}

#[test]
fn ordered_tree_refresh_and_immediate_interrupt_remain_available_during_transfer() {
    let (mut client, _, clock) = client(vec![1]);
    let (_, first) = approve(&mut client, Direction::Upload, 1);
    let context = first.context;
    let rooms = [control::Room {
        id: id(30),
        parent: None,
        locked: false,
        visible: Some(1),
    }];
    client.replace_tree(context, 1, &rooms).unwrap();
    let snapshot = client.control().snapshot();
    assert_eq!(client.control().tree(snapshot.cursor()).unwrap(), &rooms);
    assert_eq!(
        client.update(context, 1, Update::Ack(first.request, true)),
        Err(control::Error::Duplicate)
    );
    client.interrupt();
    assert_ne!(
        client.control().snapshot().view.capture_generation,
        snapshot.view.capture_generation
    );
    assert_eq!(status(&client), Status::AwaitingAck);
    ack(&mut client, first, 2, true);
    client.pump(first, 0).unwrap();
    clock.0.set(IDLE_MS);
    assert_eq!(
        client.replace_tree(context, 3, &[rooms[0], rooms[0]]),
        Err(control::Error::InvalidTree)
    );
    assert_eq!(status(&client), Status::Failed(Error::IdleTimeout));
    assert_eq!(
        client.replace_tree(context, 3, &[]),
        Err(control::Error::Duplicate)
    );
    assert_eq!(
        client
            .control()
            .tree(client.control().snapshot().cursor())
            .unwrap(),
        &rooms
    );
}

#[test]
fn missing_ack_and_uncertain_publication_require_fresh_approval() {
    let (mut client, io, clock) = client(vec![8]);
    let (offer, timed_out) = approve(&mut client, Direction::Upload, 1);
    clock.0.set(ACK_TIMEOUT_MS);
    assert_eq!(
        client.update(timed_out.context, 1, Update::Ack(timed_out.request, true)),
        Err(control::Error::WrongTarget)
    );
    assert_eq!(control_outcome(&client, timed_out), Outcome::Uncertain);
    assert_eq!(status(&client), Status::Uncertain);
    assert_eq!(client.approve(offer, id(2)), Err(STALE));
    assert_eq!(io.0.borrow().transport.sent, 1);

    let (offer, next) = approve(&mut client, Direction::Upload, 2);
    ack(&mut client, next, 2, true);
    assert_eq!(client.pump(timed_out, 0), Err(STALE));
    io.0.borrow_mut().publish_error = Some(PublishError::Uncertain);
    client.pump(next, 0).unwrap();
    client.pump(next, 1).unwrap();
    assert_eq!(status(&client), Status::Uncertain);
    assert_eq!(client.approve(offer, id(3)), Err(STALE));
    assert_eq!(client.pump(next, 1), Err(STALE));
    for _ in 0..3 {
        client.tick();
    }
    assert_eq!(io.0.borrow().transport.sent, 2);
    let io = io.0.borrow();
    assert_eq!(io.cleanups, [next]);
    assert_eq!(io.published, Some((offer.target(), vec![8])));
}

#[test]
fn early_eof_extra_bytes_partial_io_and_failed_publish_discard_staging() {
    for (size, fail_open, fail_stage, fail_publish, expected) in [
        (4, false, false, false, Error::Size),
        (2, false, false, false, Error::Size),
        (3, true, false, false, Error::Io),
        (3, false, true, false, Error::Io),
        (3, false, false, true, Error::Io),
    ] {
        let (mut client, io, _) = client(vec![1, 2, 3]);
        {
            let mut io = io.0.borrow_mut();
            io.access.bytes = size;
            io.fail_open = fail_open;
            io.fail_stage = fail_stage;
            io.publish_error = fail_publish.then_some(PublishError::Failed);
        }
        let (_, receipt) = approve(&mut client, Direction::Download, 1);
        ack(&mut client, receipt, 1, true);
        client.pump(receipt, 0).unwrap();
        if status(&client) == Status::Transferring {
            client
                .pump(receipt, client.progress().unwrap().bytes)
                .unwrap();
        }
        assert_eq!(status(&client), Status::Failed(expected));
        let io = io.0.borrow();
        assert_eq!(io.cleanups, [receipt]);
        assert!(io.staged.is_empty());
        assert!(io.published.is_none());
    }
}

#[test]
fn data_callbacks_cannot_renew_an_expired_idle_budget_or_publish_late_eof() {
    use Callback::*;
    for (callback, bytes) in [
        (Read, vec![]),
        (FinalInspect, vec![]),
        (Read, vec![1]),
        (Open, vec![1]),
        (Stage, vec![1]),
    ] {
        let (mut client, io, clock) = client(bytes);
        let (_, receipt) = approve(&mut client, Direction::Download, 1);
        ack(&mut client, receipt, 1, true);
        clock.0.set(IDLE_MS - 1);
        io.0.borrow_mut().expire = Some((callback, clock));
        client.pump(receipt, 0).unwrap();
        assert_eq!(
            status(&client),
            Status::Failed(Error::IdleTimeout),
            "{callback:?}"
        );
        assert_eq!(client.progress().unwrap().bytes, 0);
        let io = io.0.borrow();
        assert_eq!(io.calls.last(), Some(&callback));
        assert_eq!(io.cleanups, [receipt]);
        assert!(io.published.is_none());
    }
}

#[test]
fn inspecting_a_sibling_can_expire_the_first_transfer_before_open() {
    let (mut client, io, clock) = client(vec![1]);
    let (_, first) = approve(&mut client, Direction::Download, 1);
    ack(&mut client, first, 1, true);
    clock.0.set(10);
    let offer = client.offer(other_selection()).unwrap();
    let second = client.approve(offer, id(2)).unwrap();
    ack(&mut client, second, 2, true);
    io.0.borrow_mut().expire = Some((Callback::Inspect(other_selection().file), clock));
    client.pump(first, 0).unwrap();
    assert_eq!(
        results(&client)[0].status,
        Status::Failed(Error::IdleTimeout)
    );
    assert!(!io.0.borrow().calls.contains(&Callback::Open));
    client.pump(second, 0).unwrap();
    assert_eq!(client.progress().unwrap().bytes, 1);
}

#[test]
fn publication_crossing_deadline_never_claims_rollback_or_timely_success() {
    for error in [
        None,
        Some(PublishError::Uncertain),
        Some(PublishError::Failed),
    ] {
        let (mut client, io, clock) = client(vec![]);
        let (_, receipt) = approve(&mut client, Direction::Upload, 1);
        ack(&mut client, receipt, 1, true);
        io.0.borrow_mut().expire = Some((Callback::Publish, clock));
        io.0.borrow_mut().publish_error = error;
        client.pump(receipt, 0).unwrap();
        let expected = if error == Some(PublishError::Failed) {
            Status::Failed(Error::Io)
        } else {
            Status::Uncertain
        };
        assert_eq!(status(&client), expected);
        assert_eq!(io.0.borrow().cleanups, [receipt]);
        assert_eq!(client.pump(receipt, 0), Err(STALE));
    }
}

#[test]
fn a_verified_empty_download_can_commit() {
    let (mut client, io, _) = client(Vec::new());
    io.0.borrow_mut().access.quota = Some(0);
    let (offer, receipt) = approve(&mut client, Direction::Download, 1);
    ack(&mut client, receipt, 1, true);
    client.pump(receipt, 0).unwrap();
    assert_eq!(status(&client), Status::Complete);
    assert_eq!(io.0.borrow().published, Some((offer.target(), Vec::new())));
}

#[test]
fn post_ack_invalidation_cleans_once_without_publishing() {
    #[derive(Clone, Copy, Debug)]
    enum Action {
        Cancel,
        Move,
        Placement,
        Lost,
        Close,
        Drop,
        Permission,
        Quota,
        Revision,
        Idle,
    }
    use Action::*;
    for action in [
        Cancel, Move, Placement, Lost, Close, Drop, Permission, Quota, Revision, Idle,
    ] {
        let (mut client, io, clock) = client(vec![1, 2, 3]);
        let (_, receipt) = approve(&mut client, Direction::Download, 1);
        ack(&mut client, receipt, 1, true);
        client.pump(receipt, 0).unwrap();
        let expected = match action {
            Cancel => {
                client.cancel(receipt, id(2)).unwrap();
                Status::Canceled
            }
            Move => {
                client
                    .submit(Command {
                        schema: control::SCHEMA,
                        context: receipt.context,
                        id: id(2),
                        intent: Intent::Move(id(31)),
                    })
                    .unwrap();
                Status::Canceled
            }
            Placement => {
                client
                    .update(receipt.context, 2, Update::Placement(id(31)))
                    .unwrap();
                client
                    .update(receipt.context, 3, Update::Placement(id(30)))
                    .unwrap();
                Status::Canceled
            }
            Lost => {
                client.update(receipt.context, 2, Update::Lost).unwrap();
                client.reconnect(candidate(2), id(30), &keys()).unwrap();
                Status::Canceled
            }
            Close => {
                client.close();
                client.close();
                Status::Canceled
            }
            Drop => {
                drop(client);
                assert_eq!(io.0.borrow().cleanups, [receipt]);
                assert!(io.0.borrow().published.is_none());
                continue;
            }
            Permission => {
                io.0.borrow_mut().access.permission = Capability::Unknown;
                client.tick();
                Status::Failed(control::Error::Unverified.into())
            }
            Quota => {
                io.0.borrow_mut().access.quota = Some(2);
                client.tick();
                Status::Failed(Error::Quota)
            }
            Revision => {
                io.0.borrow_mut().access.revision += 1;
                client.pump(receipt, 3).unwrap();
                Status::Failed(STALE)
            }
            Idle => {
                clock.0.set(IDLE_MS);
                client.tick();
                Status::Failed(Error::IdleTimeout)
            }
        };
        assert_eq!(status(&client), expected, "{action:?}");
        assert_eq!(client.pump(receipt, 3), Err(STALE), "{action:?}");
        client.close();
        assert_eq!(io.0.borrow().cleanups, [receipt], "{action:?}");
        assert!(io.0.borrow().published.is_none(), "{action:?}");
    }
}

#[test]
fn admitted_instance_and_conflicting_handles_isolate_receipts() {
    let (mut first, _, _) = client(vec![1]);
    let (mut other, io, _) = client(vec![1]);
    let (offer, first_id) = approve(&mut first, Direction::Upload, 1);
    assert_eq!(other.approve(offer, id(1)), Err(STALE));
    let (_, other_id) = approve(&mut other, Direction::Download, 1);
    let extra = other.offer(selection(Direction::Upload)).unwrap();
    assert_eq!(
        other.approve(extra, id(2)),
        Err(control::Error::Busy.into())
    );
    assert_eq!(other.cancel(first_id, id(2)), Err(STALE));
    assert_eq!(
        other.update(first_id.context, 1, Update::Ack(first_id.request, true)),
        Err(control::Error::Stale)
    );
    ack(&mut other, other_id, 1, true);
    assert_eq!(other.pump(first_id, 0), Err(STALE));
    assert!(io.0.borrow().staged.is_empty());
}
