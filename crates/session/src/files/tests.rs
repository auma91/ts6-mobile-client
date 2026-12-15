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

struct MemoryIo {
    transport: MockTransport,
    access: Access,
    source: Vec<u8>,
    staged: Option<Staging>,
    published: Option<(Target, Vec<u8>)>,
    cleanups: Vec<ReceiptId>,
    read_limit: usize,
    fail_open: bool,
    fail_stage: bool,
    publish_error: Option<PublishError>,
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
            staged: None,
            published: None,
            cleanups: Vec::new(),
            read_limit: 0,
            fail_open: false,
            fail_stage: false,
            publish_error: None,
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
        assert_eq!(target.selection.file, id(80));
        assert_eq!(target.selection.local, id(90));
        Ok(self.0.borrow().access)
    }

    fn open(&mut self, id: ReceiptId, approved: Offer) -> Result<(), IoError> {
        let mut io = self.0.borrow_mut();
        assert_eq!(id.context, approved.target().context);
        assert_eq!(io.access.revision, approved.access().revision);
        assert!(io.staged.is_none());
        io.staged = Some(Staging {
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

    fn read(&mut self, id: ReceiptId, buffer: &mut [u8]) -> Result<usize, IoError> {
        let mut io = self.0.borrow_mut();
        let io = &mut *io;
        let staged = io.staged.as_mut().ok_or(IoError)?;
        assert_eq!(staged.id, id);
        assert!((1..=CHUNK_BYTES).contains(&buffer.len()));
        io.read_limit = io.read_limit.max(buffer.len());
        let remaining = &io.source[staged.cursor..];
        let count = buffer.len().min(remaining.len());
        buffer[..count].copy_from_slice(&remaining[..count]);
        staged.cursor += count;
        Ok(count)
    }

    fn stage(&mut self, id: ReceiptId, bytes: &[u8]) -> Result<(), IoError> {
        let mut io = self.0.borrow_mut();
        let staged = io.staged.as_mut().ok_or(IoError)?;
        assert_eq!(staged.id, id);
        staged.bytes.extend_from_slice(bytes);
        if io.fail_stage {
            return Err(IoError);
        }
        Ok(())
    }

    fn publish(&mut self, id: ReceiptId, approved: Offer) -> Result<(), PublishError> {
        let mut io = self.0.borrow_mut();
        let staged = io.staged.as_ref().expect("publication requires staging");
        assert_eq!((staged.id, staged.approved), (id, approved));
        assert_eq!(io.access.revision, approved.access().revision);
        if io.publish_error == Some(PublishError::Failed) {
            return Err(PublishError::Failed);
        }
        io.published = Some((approved.target(), staged.bytes.clone()));
        io.publish_error.map_or(Ok(()), Err)
    }

    fn cleanup(&mut self, id: ReceiptId) {
        let mut io = self.0.borrow_mut();
        assert_eq!(io.staged.take().expect("staging allocated on open").id, id);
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
fn explicit_approval_ack_chunks_and_eof_gate_both_directions() {
    let bytes: Vec<_> = (0..CHUNK_BYTES + 19).map(|n| (n % 251) as u8).collect();
    for direction in [Direction::Upload, Direction::Download] {
        let (mut client, io, clock) = client(bytes.clone());
        let offer = client.offer(selection(direction)).unwrap();
        let target = offer.target();
        assert_ne!(target.context, candidate(1));
        assert_eq!(offer.access().quota, Some(100_000));
        assert_eq!(io.0.borrow().transport.sent, 0);
        assert!(io.0.borrow().staged.is_none());

        let receipt = client.approve(offer, id(1)).unwrap();
        assert_eq!(
            io.0.borrow().transport.queued.front(),
            Some(&Command {
                schema: control::SCHEMA,
                context: target.context,
                id: id(1),
                intent: Intent::Transfer {
                    channel: id(30),
                    file: target.selection.file,
                },
            })
        );
        assert_eq!(client.pump(receipt, 0), Err(NOT_READY));
        assert_eq!(status(&client), Status::AwaitingAck);
        assert!(io.0.borrow().staged.is_none());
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
        assert!(io.staged.is_none());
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
    assert!(io.0.borrow().staged.is_none());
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
    assert!(io.0.borrow().staged.is_none());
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
    io.0.borrow_mut().access = offer.access();
    ack(&mut client, receipt, 1, true);
    assert_eq!(control_outcome(&client, receipt), Outcome::Accepted);
    assert_eq!(
        status(&client),
        Status::Failed(control::Error::Unverified.into())
    );
    assert_eq!(client.pump(receipt, 0), Err(STALE));
    assert!(io.0.borrow().staged.is_none());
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
        assert!(io.staged.is_none());
        assert!(io.published.is_none());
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
fn admitted_instance_and_one_slot_isolate_receipts() {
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
    assert!(io.0.borrow().staged.is_none());
}
