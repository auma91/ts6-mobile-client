use super::*;
use crate::control::{DenialReason, ReceiptId, RECEIPT_CAPACITY};
use crate::files::{
    Access, Direction, FileIo, Files, IoDeadline, IoError, Offer, PublishError, Selection, Status,
    Target as FileTarget,
};

#[derive(Default)]
struct Memory {
    denied: Cell<Option<Direction>>,
    staged: Cell<Option<(ReceiptId, Option<u8>)>>,
    published: Cell<Option<ReceiptId>>,
}

impl FileIo for &Memory {
    fn inspect(&self, target: FileTarget) -> Result<Access, IoError> {
        let permission = if self.denied.get() == Some(target.selection.direction) {
            Capability::Denied(DenialReason::PermissionMissing, Evidence::Synthetic)
        } else {
            Capability::Available(Evidence::Synthetic)
        };
        Ok(Access {
            permission,
            bytes: 1,
            max_bytes: 1,
            quota: Some(1),
            revision: 1,
        })
    }

    fn open(
        &mut self,
        id: ReceiptId,
        offer: Offer,
        deadline: IoDeadline<'_>,
    ) -> Result<(), IoError> {
        assert_eq!(offer.target().context, id.context);
        deadline.check()?;
        assert_eq!(self.staged.replace(Some((id, None))), None);
        Ok(())
    }

    fn read(
        &mut self,
        id: ReceiptId,
        buffer: &mut [u8],
        deadline: IoDeadline<'_>,
    ) -> Result<usize, IoError> {
        let (active, byte) = self.staged.get().unwrap();
        assert_eq!(active, id);
        deadline.check()?;
        buffer[0] = 42;
        Ok(usize::from(byte.is_none()))
    }

    fn stage(
        &mut self,
        id: ReceiptId,
        bytes: &[u8],
        deadline: IoDeadline<'_>,
    ) -> Result<(), IoError> {
        assert_eq!(bytes, &[42]);
        deadline.check()?;
        assert_eq!(
            self.staged.replace(Some((id, Some(bytes[0])))),
            Some((id, None))
        );
        Ok(())
    }

    fn publish(
        &mut self,
        id: ReceiptId,
        _: Offer,
        deadline: IoDeadline<'_>,
    ) -> Result<(), PublishError> {
        assert_eq!(self.staged.get(), Some((id, Some(42))));
        deadline.check().map_err(|_| PublishError::Expired)?;
        self.published.set(Some(id));
        Ok(())
    }

    fn cleanup(&mut self, id: ReceiptId) {
        if self.staged.get().is_some_and(|(owner, _)| owner == id) {
            self.staged.set(None);
        }
    }
}

#[test]
fn cleanup_only_releases_the_staging_owner() {
    let memory = Memory::default();
    let mut io = &memory;
    let owner = ReceiptId {
        context: context(),
        request: id(1),
    };
    let unopened = ReceiptId {
        request: id(2),
        ..owner
    };
    let staged = Some((owner, Some(42)));
    memory.staged.set(staged);

    io.cleanup(unopened);
    assert_eq!(memory.staged.get(), staged);
    io.cleanup(owner);
    assert_eq!(memory.staged.get(), None);
}

type Client<'a> = Files<&'a RefCell<TestDriver>, MockAudio, Time, &'a Memory>;

fn file_client<'a>(driver: &'a RefCell<TestDriver>, io: &'a Memory, time: Time) -> Client<'a> {
    Files::new(client(driver, time.clone()), io, time, id(100))
}

fn selection(direction: Direction, n: u64) -> Selection {
    Selection {
        direction,
        file: id(n),
        local: id(100 + n),
    }
}

fn deliver(
    driver: &RefCell<TestDriver>,
    lab: &Lab,
    files: &mut Client<'_>,
    seq: u64,
    update: Update,
) {
    let (origin, sequence, received) = poll_update(driver, lab, seq, update);
    assert_eq!(origin, files.control().snapshot().context);
    files.update(origin, sequence, received).unwrap();
}

#[test]
fn approved_directions_reach_backend_and_publish_only_after_matching_ack() {
    let (driver, lab, time) = connected();
    let io = Memory::default();
    let mut files = file_client(&driver, &io, time);
    let scope = files.control().snapshot().context;
    let mut receipts = Vec::new();
    for (n, direction) in [(1, Direction::Upload), (2, Direction::Download)] {
        let selected = selection(direction, n);
        let offer = files.offer(selected).unwrap();
        let expected = command(
            scope,
            n,
            Intent::NegotiateTransfer {
                channel: id(4),
                file: selected.file,
                direction,
                bytes: 1,
            },
        );
        assert_eq!(files.submit(expected), Err(Error::WrongTarget));
        assert_eq!(
            driver.borrow_mut().enqueue(expected),
            Err(Error::Unsupported)
        );
        io.denied.set(Some(direction));
        assert_eq!(files.approve(offer, id(n)), Err(Error::Denied.into()));
        io.denied.set(None);
        assert_eq!(lab.sent.get(), None);
        let receipt = files.approve(offer, id(n)).unwrap();
        assert_eq!(lab.sent.take(), Some(expected));
        assert_eq!(files.pump(receipt, 0), Err(Error::NotReady.into()));
        assert_eq!(io.staged.get(), None);
        receipts.push(receipt);
    }
    files.submit(send(scope, 3)).unwrap();
    assert_eq!(lab.sent.take(), Some(send(scope, 3)));
    assert_eq!(lab.live.get(), 4);
    for (seq, receipt) in (3..).zip(receipts.into_iter().rev()) {
        deliver(
            &driver,
            &lab,
            &mut files,
            seq,
            Update::Ack(receipt.request, true),
        );
        files.pump(receipt, 0).unwrap();
        assert_eq!(io.published.get(), None);
        files.pump(receipt, 1).unwrap();
        assert_eq!(io.published.take(), Some(receipt));
        assert_eq!(io.staged.get(), None);
    }
    assert_eq!(lab.live.get(), 2);
    deliver(&driver, &lab, &mut files, 5, Update::Ack(id(3), true));
    assert_eq!(lab.live.get(), 1);
}

#[test]
fn reconnect_rejects_a_superseded_room_before_file_negotiation() {
    let (driver, lab, time) = connected();
    let io = Memory::default();
    let mut files = file_client(&driver, &io, time);
    let old = files.control().snapshot().context;
    let offer = files.offer(selection(Direction::Upload, 1)).unwrap();
    deliver(&driver, &lab, &mut files, 3, Update::Lost);
    let before = files.control().snapshot();
    lab.identity.take();
    let next = Context::new(old.server, old.identity, id(4));
    start_next(&mut driver.borrow_mut(), &lab, old, next);
    frame(&lab, next, 3, Incoming::Update(Update::Placement(id(5))));
    assert_eq!(
        files.reconnect(next, id(4), &keys()),
        Err(Error::WrongTarget)
    );
    assert_eq!(files.control().snapshot(), before);
    assert_eq!(files.approve(offer, id(1)), Err(Error::Stale.into()));
    assert_eq!(
        files.offer(offer.target().selection),
        Err(Error::NotReady.into())
    );
    assert_eq!(lab.sent.get(), None);
    assert_eq!(driver.borrow().phase(), Phase::Closing);
    assert_eq!(driver.borrow_mut().poll(), None);
    lab.drained.set(Some(Ok(())));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert!(lab.peer_released.get());
    assert_eq!(lab.quits.get(), 1);
    assert_eq!(lab.live.get(), 0);
}

#[test]
fn files_reconnect_rejects_a_denial_from_the_new_registration() {
    let (driver, lab, time) = connected();
    let io = Memory::default();
    let mut files = file_client(&driver, &io, time);
    let old = files.control().snapshot().context;
    deliver(&driver, &lab, &mut files, 3, Update::Lost);
    lab.identity.take();
    let candidate = Context::new(old.server, old.identity, id(4));
    start_next(&mut driver.borrow_mut(), &lab, old, candidate);
    lab.failure_on_bind.set(Some(Failure::Kicked));
    assert_eq!(
        files.reconnect(candidate, id(4), &keys()),
        Err(Error::Closed)
    );
    let snapshot = files.control().snapshot();
    assert_eq!(snapshot.context, old);
    assert_eq!(snapshot.view.phase, ControlPhase::Closed);
    assert_eq!(snapshot.view.channel, None);
    assert_eq!(
        driver.borrow_mut().poll(),
        Some((candidate, Event::Failed(Failure::Kicked)))
    );
    assert_eq!(lab.live.get(), 0);
    assert_eq!(lab.quits.get(), 0);
}

#[test]
fn files_reconnect_binds_fresh_scope_before_chat_and_retry() {
    let (driver, lab, time) = connected();
    let io = Memory::default();
    let mut files = file_client(&driver, &io, time);
    let old = files.control().snapshot().context;
    let selected = selection(Direction::Download, 1);
    let offer = files.offer(selected).unwrap();
    deliver(&driver, &lab, &mut files, 3, Update::Lost);
    lab.identity.take();
    let candidate = Context::new(old.server, old.identity, id(4));
    start_next(&mut driver.borrow_mut(), &lab, old, candidate);
    files.reconnect(candidate, id(4), &keys()).unwrap();
    let fresh = files.control().snapshot().context;
    assert_ne!(fresh, candidate);
    files.submit(send(fresh, 1)).unwrap();
    assert_eq!(lab.sent.take(), Some(send(fresh, 1)));
    assert_eq!(driver.borrow().phase(), Phase::Ready);
    assert_eq!(lab.registration.get(), Some(fresh));
    assert_eq!(files.approve(offer, id(2)), Err(Error::Stale.into()));
    for stale in [old, candidate] {
        frame(&lab, stale, 99, Incoming::Update(Update::Ack(id(1), true)));
        assert_eq!(driver.borrow_mut().poll(), None);
    }
    deliver(&driver, &lab, &mut files, 3, Update::Ack(id(1), true));
    assert_eq!(
        files.control().snapshot().view.message.unwrap().outcome,
        Outcome::Accepted
    );
    let retry = files
        .approve(files.offer(selected).unwrap(), id(2))
        .unwrap();
    assert_eq!(lab.sent.take().unwrap().context, fresh);
    deliver(
        &driver,
        &lab,
        &mut files,
        4,
        Update::Ack(retry.request, false),
    );
    assert_eq!(
        files.progress().unwrap().status,
        Status::Failed(Error::Denied.into())
    );
    assert_eq!(io.staged.get(), None);
}

struct AttemptKey {
    expected: Context,
    used: Cell<bool>,
    result: Result<NonZeroU64, Error>,
}

impl KeyPort for AttemptKey {
    fn unlock_for_connection(&self, request: &KeyRequest) -> Result<NonZeroU64, Error> {
        self.unlock_for_attempt(request.context())
    }

    fn unlock(&self, _: NonZeroU64, _: NonZeroU64) -> Result<NonZeroU64, Error> {
        panic!("an unscoped lookup cannot authorize a handoff")
    }

    fn unlock_for_attempt(&self, candidate: Context) -> Result<NonZeroU64, Error> {
        assert_eq!(candidate, self.expected);
        assert!(!self.used.replace(true));
        self.result
    }
}

#[test]
fn initial_admission_cannot_unlock_or_retire_an_owned_reconnect() {
    for result in [Err(Error::KeyUnavailable), Ok(context().identity)] {
        let (driver, lab, time) = connected();
        let mut owner = client(&driver, time.clone());
        let candidate = handoff::retry(&driver, &lab, &mut owner);
        let before = owner.snapshot();
        let key = AttemptKey {
            expected: candidate,
            used: Cell::new(false),
            result,
        };
        assert!(matches!(
            Driver::ready(&driver, candidate, &key, MockAudio::default(), time.clone()),
            Err(Error::Stale)
        ));
        let rejected = Control::ready(candidate, id(4), &key, &driver, MockAudio::default(), time);
        assert!(matches!(rejected, Err(error) if error.error == Error::Stale));
        assert!(!key.used.get());
        assert_eq!(owner.snapshot(), before);
        assert_eq!(driver.borrow().phase(), Phase::AwaitingControl);
        assert_eq!(lab.quits.get(), 0);
        assert_eq!(lab.live.get(), 1);
        Driver::reconnect(&driver, candidate, &keys(), &mut owner).unwrap();
        assert_eq!(lab.registration.get(), Some(owner.snapshot().context));
    }
}

#[test]
fn only_the_owner_can_expire_a_candidate_before_key_lookup() {
    let (driver, lab, time) = connected();
    let mut owner = client(&driver, time.clone());
    let candidate = handoff::retry(&driver, &lab, &mut owner);
    let key = AttemptKey {
        expected: candidate,
        used: Cell::new(false),
        result: Err(Error::KeyUnavailable),
    };
    time.0.set(SETUP_TIMEOUT_MS);
    assert!(matches!(
        Driver::ready(&driver, candidate, &key, MockAudio::default(), time),
        Err(Error::Stale)
    ));
    assert_eq!(driver.borrow().phase(), Phase::AwaitingControl);
    assert_eq!(lab.quits.get(), 0);
    assert_eq!(
        Driver::reconnect(&driver, candidate, &key, &mut owner),
        Err(Error::Closed)
    );
    assert!(!key.used.get());
    assert_eq!(lab.quits.get(), 1);
    assert_eq!(lab.live.get(), 0);
}

#[test]
fn rejected_handoff_keeps_snapshot_and_only_a_fresh_attempt_can_retry_unlock() {
    let (driver, lab, time) = connected();
    let io = Memory::default();
    let mut files = file_client(&driver, &io, time);
    let old = files.control().snapshot().context;
    deliver(&driver, &lab, &mut files, 3, Update::Lost);
    let before = files.control().snapshot();
    lab.identity.take();
    let candidate = Context::new(old.server, old.identity, id(4));
    let locked = AttemptKey {
        expected: candidate,
        used: Cell::new(false),
        result: Err(Error::KeyUnavailable),
    };
    assert_eq!(
        files.reconnect(candidate, id(4), &locked),
        Err(Error::Stale)
    );
    start_next(&mut driver.borrow_mut(), &lab, old, candidate);
    // Even the same synchronized candidate on another driver has no claim
    // to this Control's previous callback registration.
    let other_lab = Rc::new(Lab::default());
    let mut other = TestDriver::new(other_lab.clone(), Time::default());
    start_next(&mut other, &other_lab, old, candidate);
    std::mem::swap(&mut other, &mut *driver.borrow_mut());
    assert_eq!(
        files.reconnect(candidate, id(4), &locked),
        Err(Error::Stale)
    );
    std::mem::swap(&mut other, &mut *driver.borrow_mut());
    assert_eq!(other_lab.registration.get(), None);
    let mut copied = old;
    copied.epoch = candidate.epoch;
    for stale in [
        copied,
        Context::new(old.server, id(99), id(4)),
        Context::new(id(99), old.identity, id(4)),
    ] {
        assert_eq!(files.reconnect(stale, id(4), &locked), Err(Error::Stale));
    }
    assert_eq!(
        files.reconnect(candidate, id(9), &locked),
        Err(Error::WrongTarget)
    );
    assert!(!locked.used.get());
    assert_eq!(driver.borrow().phase(), Phase::AwaitingControl);
    assert_eq!(
        files.reconnect(candidate, id(4), &locked),
        Err(Error::KeyUnavailable)
    );
    assert!(locked.used.get());
    assert_eq!(lab.registration.get(), Some(old));
    assert_eq!(files.control().snapshot(), before);
    assert_eq!(driver.borrow().phase(), Phase::Closing);
    lab.drained.set(Some(Ok(())));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(lab.live.get(), 0);
    assert_eq!(
        files.reconnect(candidate, id(4), &locked),
        Err(Error::Stale)
    );

    let next = Context::new(old.server, old.identity, id(5));
    start_next(&mut driver.borrow_mut(), &lab, candidate, next);
    let unlocked = AttemptKey {
        expected: next,
        used: Cell::new(false),
        result: Ok(next.identity),
    };
    files.reconnect(next, id(4), &unlocked).unwrap();
    assert!(unlocked.used.get());
    let fresh = files.control().snapshot().context;
    assert_eq!(lab.registration.get(), Some(fresh));
    files.submit(send(fresh, 1)).unwrap();
    assert_eq!(lab.sent.take(), Some(send(fresh, 1)));
}

#[test]
fn backend_rejection_cancel_and_timeout_release_only_matching_operations() {
    let (driver, lab, time) = connected();
    let io = Memory::default();
    let mut files = file_client(&driver, &io, time.clone());
    let scope = files.control().snapshot().context;
    let selected = selection(Direction::Upload, 1);
    lab.reject.set(Some(Error::Busy));
    assert_eq!(
        files.approve(files.offer(selected).unwrap(), id(1)),
        Err(Error::Busy.into())
    );
    assert_eq!(files.progress(), None);
    assert_eq!(lab.live.get(), 1);
    let first = files
        .approve(files.offer(selected).unwrap(), id(1))
        .unwrap();
    lab.sent.take();
    let second = files
        .approve(
            files.offer(selection(Direction::Download, 2)).unwrap(),
            id(2),
        )
        .unwrap();
    lab.sent.take();
    files.cancel(first, id(3)).unwrap();
    assert_eq!(lab.live.get(), 2);
    frame(
        &lab,
        scope,
        3,
        Incoming::Update(Update::Ack(first.request, true)),
    );
    assert_eq!(driver.borrow_mut().poll(), None);
    time.0.set(ACK_TIMEOUT_MS);
    files.tick();
    assert_eq!(lab.live.get(), 1);
    let results = files
        .terminal_results(files.control().snapshot().cursor())
        .unwrap();
    assert_eq!(
        (results[0].id, results[0].status),
        (first, Status::Canceled)
    );
    assert_eq!(
        (results[1].id, results[1].status),
        (second, Status::Uncertain)
    );
    let retry = files
        .approve(files.offer(selected).unwrap(), id(4))
        .unwrap();
    assert_eq!(lab.sent.take().unwrap().id, retry.request);
    frame(
        &lab,
        scope,
        4,
        Incoming::Update(Update::Ack(second.request, true)),
    );
    assert_eq!(driver.borrow_mut().poll(), None);
    deliver(
        &driver,
        &lab,
        &mut files,
        5,
        Update::Ack(retry.request, true),
    );
    assert_eq!(files.progress().unwrap().status, Status::Transferring);
}

#[test]
fn full_driver_releases_all_negotiations_on_loss_and_retains_both_journals() {
    let (driver, lab, time) = connected();
    let io = Memory::default();
    let mut files = file_client(&driver, &io, time);
    let scope = files.control().snapshot().context;
    for n in 1..=RECEIPT_CAPACITY as u64 {
        let offer = files.offer(selection(Direction::Upload, n)).unwrap();
        files.approve(offer, id(n)).unwrap();
        assert_eq!(lab.sent.take().unwrap().id, id(n));
    }
    assert_eq!(lab.live.get(), RECEIPT_CAPACITY + 1);
    assert_eq!(
        driver.borrow_mut().enqueue(send(scope, 100)),
        Err(Error::Busy)
    );
    deliver(&driver, &lab, &mut files, 3, Update::Lost);
    assert_eq!(lab.live.get(), 0);
    lab.identity.take();
    let next = Context::new(scope.server, scope.identity, id(4));
    start_next(&mut driver.borrow_mut(), &lab, scope, next);
    files.reconnect(next, id(4), &keys()).unwrap();
    let cursor = files.control().snapshot().cursor();
    let results = files.terminal_results(cursor).unwrap();
    assert_eq!(results.len(), RECEIPT_CAPACITY);
    assert!(results.iter().all(|p| p.status == Status::Canceled));
    assert_eq!(
        files.control().terminal_receipts(cursor).unwrap().len(),
        RECEIPT_CAPACITY
    );
    let first = results[0].id;
    let selected = selection(Direction::Upload, 1);
    files.acknowledge_receipt(first).unwrap();
    assert_eq!(
        files.approve(files.offer(selected).unwrap(), id(1)),
        Err(Error::Busy.into())
    );
    files.acknowledge_result(first).unwrap();
    let fresh = files
        .approve(files.offer(selected).unwrap(), id(1))
        .unwrap();
    assert_ne!(fresh.context, first.context);
    assert_eq!(lab.sent.take().unwrap().context, fresh.context);
    frame(
        &lab,
        scope,
        99,
        Incoming::Update(Update::Ack(first.request, true)),
    );
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(files.progress().unwrap().status, Status::AwaitingAck);
}
