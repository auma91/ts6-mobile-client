use super::*;
use crate::control::{DenialReason, Evidence};
use crate::ports::mock::{MockAudio, MockKey};
use crate::transport::{self, Backend, Driver, Event, Failure, Frame, Incoming};
use std::cell::RefCell;
use std::sync::{Mutex, MutexGuard};

fn id(n: u64) -> Id {
    Id::new(n).unwrap()
}

fn keys() -> MockKey {
    MockKey {
        server: id(1),
        identity: id(2),
        locked: false,
    }
}

fn endpoint(n: u8) -> SocketAddr {
    SocketAddr::from(([192, 0, 2, n], 12345))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Register,
    RegisteredInspect,
    AfterClockRead,
    Submit,
    Cancel,
    Inspect,
    Dial,
    Poll,
    Write,
    AfterWrite,
    PrepareOpen,
    Open,
    PrepareRead,
    Read,
    PrepareStage,
    Stage,
    PreparePublish,
    Publish,
    Cleanup,
}

#[derive(Default)]
struct Record {
    now: u64,
    denied: bool,
    revision: u64,
    deny_on: Option<Step>,
    revise_on: Option<Step>,
    sends: usize,
    registrations: Vec<(ReceiptId, Proof)>,
    negotiations: Vec<Negotiation>,
    tokens: Vec<(Proof, Token)>,
    fail_register: bool,
    reject: bool,
    rejected_callback: Option<Negotiation>,
    frame: Option<Frame>,
    opens: Vec<Route>,
    writes: Vec<ReceiptId>,
    drops: Vec<ReceiptId>,
    file_opens: Vec<ReceiptId>,
    reads: Vec<ReceiptId>,
    staged: Vec<ReceiptId>,
    published: Vec<ReceiptId>,
    cleaned: Vec<ReceiptId>,
    pending: bool,
    peer: Option<SocketAddr>,
    swapped: Option<Proof>,
    fail_open: bool,
    fail_write: bool,
    revoke_on_poll: bool,
    expire: Option<(Step, Id, u64)>,
}

impl Record {
    fn advance(&mut self, step: Step, file: Id) {
        if self.deny_on == Some(step) {
            self.denied = true;
        }
        if self.revise_on == Some(step) {
            self.revision += 1;
        }
        if let Some((at, target, deadline)) = self.expire {
            if at == step && target == file {
                self.now = deadline;
                self.expire = None;
            }
        }
    }
}

#[derive(Default, Clone)]
struct Lab(Arc<Mutex<Record>>);

impl Lab {
    fn record(&self) -> MutexGuard<'_, Record> {
        self.0.lock().unwrap()
    }

    fn proof(&self, id: ReceiptId) -> Proof {
        self.record()
            .registrations
            .iter()
            .find(|(key, _)| *key == id)
            .unwrap()
            .1
            .clone()
    }

    fn submit(&self, command: Command, negotiation: Negotiation) -> Result<(), control::Error> {
        let mut log = self.record();
        log.sends += 1;
        log.advance(Step::Submit, command.id);
        assert!(log.registrations.iter().any(|(id, proof)| {
            id.context == command.context
                && id.request == command.id
                && proof == negotiation.proof()
        }));
        if log.reject {
            // Simulate a delayed callback that escaped the rejected send.
            log.rejected_callback = Some(negotiation);
            return Err(control::Error::Busy);
        }
        log.negotiations.push(negotiation);
        Ok(())
    }

    fn take(&self, id: ReceiptId) -> Negotiation {
        let proof = self.proof(id);
        let mut log = self.record();
        let slot = log
            .negotiations
            .iter()
            .position(|n| n.proof() == &proof)
            .unwrap();
        log.negotiations.swap_remove(slot)
    }

    fn respond(&self, receipt: ReceiptId, observed: Route) {
        let callback = self.take(receipt);
        let proof = callback.proof().clone();
        // Even when the backend reuses its opaque handle, bindings differ.
        let token = callback.respond(observed, id(77)).unwrap();
        self.record().tokens.push((proof, token));
    }

    fn no_attempts(&self) {
        let log = self.record();
        assert!(log.opens.is_empty());
        assert!(log.writes.is_empty());
        assert!(log.staged.is_empty());
    }
}

impl Transport for Lab {
    fn enqueue(&mut self, _: Command) -> Result<(), control::Error> {
        panic!("classic transfers must preserve the negotiation")
    }

    fn enqueue_transfer(&mut self, approved: ApprovedTransfer) -> Result<(), control::Error> {
        self.submit(approved.command(), approved.into_negotiation().unwrap())
    }

    fn complete(&mut self, _: Context, _: RequestId) {}
    fn cancel(&mut self, _: Context, request: RequestId) {
        self.record().advance(Step::Cancel, request);
    }
    fn disconnect(&mut self, _: Context) {}
}

impl Clock for Lab {
    fn now_ms(&self) -> u64 {
        let mut log = self.record();
        let now = log.now;
        if let Some(request) = log.registrations.last().map(|(id, _)| id.request) {
            log.advance(Step::AfterClockRead, request);
        }
        now
    }
}

impl FileIo for Lab {
    fn inspect(&self, target: Target) -> Result<Access, IoError> {
        let mut log = self.record();
        log.advance(Step::Inspect, target.selection.file);
        if log
            .registrations
            .iter()
            .any(|(id, _)| id.request == target.selection.file)
        {
            log.advance(Step::RegisteredInspect, target.selection.file);
        }
        let permission = if log.denied {
            Capability::Denied(DenialReason::PermissionMissing, Evidence::Synthetic)
        } else {
            Capability::Available(Evidence::Synthetic)
        };
        Ok(Access {
            permission,
            bytes: 1,
            max_bytes: 1,
            quota: Some(1),
            revision: log.revision,
        })
    }

    fn open(&mut self, id: ReceiptId, _: Offer, deadline: IoDeadline<'_>) -> Result<(), IoError> {
        {
            let mut log = self.record();
            assert!(log.writes.contains(&id) && !log.drops.contains(&id));
            log.advance(Step::PrepareOpen, id.request);
        }
        deadline.check()?;
        let mut log = self.record();
        log.file_opens.push(id);
        log.advance(Step::Open, id.request);
        Ok(())
    }

    fn read(
        &mut self,
        id: ReceiptId,
        _: &mut [u8],
        deadline: IoDeadline<'_>,
    ) -> Result<usize, IoError> {
        self.record().advance(Step::PrepareRead, id.request);
        deadline.check()?;
        let mut log = self.record();
        log.reads.push(id);
        log.advance(Step::Read, id.request);
        Ok(usize::from(!log.staged.contains(&id)))
    }

    fn stage(&mut self, id: ReceiptId, _: &[u8], deadline: IoDeadline<'_>) -> Result<(), IoError> {
        self.record().advance(Step::PrepareStage, id.request);
        deadline.check()?;
        let mut log = self.record();
        log.staged.push(id);
        log.advance(Step::Stage, id.request);
        Ok(())
    }

    fn publish(
        &mut self,
        id: ReceiptId,
        _: Offer,
        deadline: IoDeadline<'_>,
    ) -> Result<(), PublishError> {
        assert!(self.record().staged.contains(&id));
        self.record().advance(Step::PreparePublish, id.request);
        deadline.check().map_err(|_| PublishError::Expired)?;
        let mut log = self.record();
        log.published.push(id);
        log.advance(Step::Publish, id.request);
        Ok(())
    }

    fn cleanup(&mut self, id: ReceiptId) {
        let mut log = self.record();
        assert!(log.drops.contains(&id));
        log.cleaned.push(id);
        log.advance(Step::Cleanup, id.request);
    }
}

impl Port for Lab {
    fn register(&mut self, id: ReceiptId, proof: Proof) -> Result<(), IoError> {
        let mut log = self.record();
        log.registrations.push((id, proof));
        log.advance(Step::Register, id.request);
        if log.fail_register {
            return Err(IoError);
        }
        Ok(())
    }

    fn open(&mut self, permit: Open<'_>) -> Result<Box<dyn Connection>, IoError> {
        let route = permit.route();
        let proof = permit.proof().clone();
        self.record().opens.push(route);
        self.record().advance(Step::Dial, route.file);
        assert!(self.proof(route.id) == proof);
        if self.record().fail_open {
            return Err(IoError);
        }
        Ok(Box::new(Socket {
            lab: self.clone(),
            proof,
            route,
        }))
    }

    fn retire(&mut self, proof: Proof) {
        let mut log = self.record();
        let slot = log
            .registrations
            .iter()
            .position(|(_, p)| *p == proof)
            .unwrap();
        log.registrations.swap_remove(slot);
        log.negotiations.retain(|n| n.proof() != &proof);
        log.tokens.retain(|(p, _)| *p != proof);
    }
}

struct Socket {
    lab: Lab,
    proof: Proof,
    route: Route,
}

impl Connection for Socket {
    fn poll_connected(&mut self) -> Poll<Result<(Proof, SocketAddr), IoError>> {
        let mut log = self.lab.record();
        log.advance(Step::Poll, self.route.file);
        if log.pending {
            return Poll::Pending;
        }
        if log.revoke_on_poll {
            log.denied = true;
        }
        Poll::Ready(Ok((
            log.swapped.clone().unwrap_or_else(|| self.proof.clone()),
            log.peer.unwrap_or(self.route.endpoint),
        )))
    }

    fn write_token(&mut self, permit: WriteToken<'_>) -> Result<(), IoError> {
        let mut log = self.lab.record();
        assert!(permit.proof() == &self.proof && permit.route() == self.route);
        let slot = log
            .tokens
            .iter()
            .position(|(p, t)| p == permit.proof() && t == permit.token())
            .unwrap();
        log.advance(Step::Write, self.route.file);
        if log.now >= permit.deadline_ms() {
            return Err(IoError);
        }
        log.writes.push(self.route.id);
        log.advance(Step::AfterWrite, self.route.file);
        log.tokens.swap_remove(slot);
        if log.fail_write {
            Err(IoError)
        } else {
            Ok(())
        }
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.lab.record().drops.push(self.route.id);
    }
}

type Client = Files<Lab, MockAudio, Lab, Lab>;

fn client() -> (Client, Lab) {
    let lab = Lab::default();
    let control = Control::ready(
        Context::new(id(1), id(2), id(3)),
        id(4),
        &keys(),
        lab.clone(),
        MockAudio::default(),
        lab.clone(),
    )
    .unwrap();
    (
        Files::with_egress(control, lab.clone(), lab.clone(), id(100), lab.clone()),
        lab,
    )
}

fn admit<T: Transport>(
    files: &mut Files<T, MockAudio, Lab, Lab>,
    n: u8,
    direction: Direction,
) -> Route {
    let selection = Selection {
        file: id(n.into()),
        local: id(100 + u64::from(n)),
        direction,
    };
    let offer = files.offer(selection).unwrap();
    Route {
        id: files.approve(offer, id(n.into())).unwrap(),
        channel: offer.target().channel,
        file: selection.file,
        direction,
        bytes: offer.access().bytes,
        endpoint: endpoint(n),
        deadline_ms: 50,
    }
}

fn ack(files: &mut Client, route: Route, seq: u64) {
    files.io.respond(route.id, route);
    files
        .update(route.id.context, seq, Update::Ack(route.id.request, true))
        .unwrap();
}

fn approved(files: &mut Client) -> Route {
    let route = admit(files, 1, Direction::Download);
    ack(files, route, 1);
    files.approve_endpoint(route).unwrap();
    route
}

#[test]
fn registration_changes_reject_the_offer_before_any_send_and_release_both_handles() {
    for denied in [true, false] {
        let (mut files, lab) = client();
        let selection = Selection {
            file: id(1),
            local: id(101),
            direction: Direction::Upload,
        };
        let offer = files.offer(selection).unwrap();
        let expected = if denied {
            lab.record().deny_on = Some(Step::Register);
            control::Error::Denied
        } else {
            lab.record().revise_on = Some(Step::Register);
            control::Error::Stale
        };
        assert_eq!(files.approve(offer, id(1)), Err(expected.into()));
        assert_eq!(lab.record().sends, 0);
        assert!(lab.record().registrations.is_empty());
        assert!(files.progress().is_none());
        assert!(files.control().snapshot().view.transfer.is_none());
        lab.no_attempts();

        lab.record().deny_on = None;
        lab.record().revise_on = None;
        lab.record().denied = false;
        let fresh = files.offer(selection).unwrap();
        files.approve(fresh, id(1)).unwrap();
        assert_eq!(lab.record().sends, 1);
    }
}

#[test]
fn a_timeout_due_during_final_inspection_can_invalidate_the_offer_before_send() {
    let (mut files, lab) = client();
    let first = admit(&mut files, 1, Direction::Download);
    let offer = files
        .offer(Selection {
            direction: Direction::Upload,
            file: id(2),
            local: id(102),
        })
        .unwrap();
    lab.record().expire = Some((Step::RegisteredInspect, id(2), control::ACK_TIMEOUT_MS));
    lab.record().revise_on = Some(Step::Cancel);
    assert_eq!(
        files.approve(offer, id(2)),
        Err(control::Error::Stale.into())
    );
    assert_eq!(
        files.control().transfer_outcome(first.id),
        Some(Outcome::Uncertain)
    );
    assert_eq!(lab.record().revision, 1);
    assert_eq!(lab.record().sends, 1);
    assert!(lab.record().registrations.is_empty());
    assert!(files.active_progress().next().is_none());
    lab.no_attempts();
}

#[test]
fn cancellation_during_control_admission_cannot_submit_a_revoked_offer() {
    for denied in [true, false] {
        let (mut files, lab) = client();
        let first = admit(&mut files, 1, Direction::Download);
        let offer = files
            .offer(Selection {
                direction: Direction::Upload,
                file: id(2),
                local: id(102),
            })
            .unwrap();
        // Files samples just before the first ACK expires. Control sees it due.
        lab.record().now = control::ACK_TIMEOUT_MS - 1;
        lab.record().expire = Some((Step::AfterClockRead, id(2), control::ACK_TIMEOUT_MS));
        if denied {
            lab.record().deny_on = Some(Step::Cancel);
        } else {
            lab.record().revise_on = Some(Step::Cancel);
        }
        let sends = lab.record().sends;
        let result = files.approve(offer, id(2));
        let submitted = lab.record().sends - sends;
        assert_eq!(submitted, 0);
        assert_eq!(result, Err(control::Error::Stale.into()));
        assert_eq!(lab.record().denied, denied);
        assert_eq!(lab.record().revision, u64::from(!denied));
        assert_eq!(
            files.control().transfer_outcome(first.id),
            Some(Outcome::Uncertain)
        );
        assert_eq!(files.progress().unwrap().id, first.id);
        assert!(files.active_progress().next().is_none());
        assert!(lab.record().registrations.is_empty());
        assert!(lab.record().negotiations.is_empty());
        lab.no_attempts();
    }
}

#[test]
fn submit_changes_retire_the_new_negotiation_before_returning_its_receipt() {
    for denied in [true, false] {
        let (mut files, lab) = client();
        let expected = if denied {
            lab.record().deny_on = Some(Step::Submit);
            control::Error::Denied
        } else {
            lab.record().revise_on = Some(Step::Submit);
            control::Error::Stale
        };
        let route = admit(&mut files, 1, Direction::Upload);
        assert_eq!(lab.record().sends, 1);
        assert_eq!(
            files.progress().unwrap().status,
            Status::Failed(expected.into())
        );
        assert_eq!(
            files.control().transfer_outcome(route.id),
            Some(Outcome::Aborted)
        );
        assert!(files.active_progress().next().is_none());
        assert!(lab.record().registrations.is_empty());
        assert!(lab.record().negotiations.is_empty());
        lab.no_attempts();
    }
}

#[test]
fn consent_and_connection_waits_do_not_spend_the_data_idle_budget() {
    let (mut files, lab) = client();
    let route = Route {
        deadline_ms: 500,
        ..admit(&mut files, 1, Direction::Download)
    };
    ack(&mut files, route, 1);
    assert_eq!(
        files.progress().unwrap().status,
        Status::AwaitingEndpointApproval
    );
    lab.record().now = 100;
    files.tick();
    assert!(files.connect_transfer(route.id).is_err());
    lab.no_attempts();
    files.approve_endpoint(route).unwrap();
    assert_eq!(files.progress().unwrap().status, Status::EndpointApproved);
    assert!(files.approve_endpoint(route).is_err());
    assert!(files.pump(route.id, 0).is_err());
    lab.record().now = 200;
    files.connect_transfer(route.id).unwrap();
    lab.record().pending = true;
    lab.record().now = 300;
    assert!(files.poll_transfer(route.id).is_pending());
    assert_eq!(files.progress().unwrap().status, Status::Connecting);
    assert!(files.pump(route.id, 0).is_err());
    assert!(lab.record().writes.is_empty());
    lab.record().pending = false;
    assert_eq!(files.poll_transfer(route.id), Poll::Ready(Ok(())));
    assert_eq!(files.progress().unwrap().status, Status::Transferring);
    lab.record().now = 399;
    files.tick();
    assert_eq!(files.progress().unwrap().status, Status::Transferring);
    lab.record().now = 400;
    files.tick();
    assert_eq!(
        files.progress().unwrap().status,
        Status::Failed(Error::IdleTimeout)
    );
    assert_eq!(lab.record().drops, [route.id]);
}

#[test]
fn cancellation_or_absolute_expiry_while_deciding_revokes_approval() {
    for cancel in [true, false] {
        let (mut files, lab) = client();
        let route = Route {
            deadline_ms: 200,
            ..admit(&mut files, 1, Direction::Upload)
        };
        ack(&mut files, route, 1);
        lab.record().now = 199;
        files.tick();
        let expected = if cancel {
            files.cancel(route.id, id(2)).unwrap();
            Status::Canceled
        } else {
            lab.record().now = 200;
            files.tick();
            Status::Failed(control::Error::Stale.into())
        };
        assert_eq!(files.progress().unwrap().status, expected);
        assert!(files.approve_endpoint(route).is_err());
        assert!(files.connect_transfer(route.id).is_err());
        assert!(lab.record().tokens.is_empty());
        assert!(lab.record().registrations.is_empty());
        lab.no_attempts();
    }
}

#[test]
fn timely_token_handoff_starts_a_fresh_data_budget_with_the_same_absolute_limit() {
    for (absolute, boundary, error) in [
        (300, 199, Error::IdleTimeout),
        (150, 150, control::Error::Stale.into()),
    ] {
        let (mut files, lab) = client();
        let route = Route {
            deadline_ms: absolute,
            ..admit(&mut files, 1, Direction::Download)
        };
        ack(&mut files, route, 1);
        files.approve_endpoint(route).unwrap();
        files.connect_transfer(route.id).unwrap();
        lab.record().expire = Some((Step::Write, route.file, 99));
        assert_eq!(files.poll_transfer(route.id), Poll::Ready(Ok(())));
        assert_eq!(lab.record().writes, [route.id]);
        lab.record().now = boundary - 1;
        files.tick();
        assert_eq!(files.progress().unwrap().status, Status::Transferring);
        lab.record().now = boundary;
        files.pump(route.id, 0).unwrap();
        assert_eq!(files.progress().unwrap().status, Status::Failed(error));
        assert!(lab.record().reads.is_empty());
        assert_eq!(lab.record().drops, [route.id]);
    }
}

#[test]
fn token_write_rechecks_the_earlier_deadline_inside_the_callback() {
    for (absolute, boundary, error) in [
        (200, 100, Error::IdleTimeout),
        (50, 50, control::Error::Stale.into()),
    ] {
        let (mut files, lab) = client();
        let route = Route {
            deadline_ms: absolute,
            ..admit(&mut files, 1, Direction::Upload)
        };
        ack(&mut files, route, 1);
        files.approve_endpoint(route).unwrap();
        files.connect_transfer(route.id).unwrap();
        lab.record().expire = Some((Step::Write, route.file, boundary));
        assert!(matches!(files.poll_transfer(route.id), Poll::Ready(Err(_))));
        assert!(lab.record().writes.is_empty());
        assert_eq!(files.progress().unwrap().status, Status::Failed(error));
        assert!(matches!(files.poll_transfer(route.id), Poll::Ready(Err(_))));
        assert!(files.pump(route.id, 0).is_err());
        let log = lab.record();
        assert_eq!(log.drops, [route.id]);
        assert!(log.registrations.is_empty() && log.tokens.is_empty());
        assert!(log.writes.is_empty() && log.staged.is_empty());
    }
}

#[test]
fn receive_preparation_cannot_read_at_the_effective_deadline() {
    for offset in [0, 1] {
        check_preparation(Step::PrepareRead, Direction::Download, offset);
    }
}

#[test]
fn file_open_preparation_cannot_open_at_the_effective_deadline() {
    check_preparation(Step::PrepareOpen, Direction::Download, 0);
}

#[test]
fn data_preparation_cannot_send_at_the_effective_deadline() {
    check_preparation(Step::PrepareStage, Direction::Upload, 0);
}

#[test]
fn data_preparation_cannot_publish_at_the_effective_deadline() {
    check_preparation(Step::PreparePublish, Direction::Download, 1);
}

fn check_preparation(step: Step, direction: Direction, offset: u64) {
    // The EOF read and publication get the renewed idle interval.
    let idle = if offset == 1 { 120 } else { 100 };
    for (absolute, boundary, error) in [
        (50, 50, control::Error::Stale.into()),
        (200, idle, Error::IdleTimeout),
        (idle, idle, Error::IdleTimeout),
    ] {
        let (mut files, lab) = client();
        let route = Route {
            deadline_ms: absolute,
            ..admit(&mut files, 1, direction)
        };
        ack(&mut files, route, 1);
        files.approve_endpoint(route).unwrap();
        files.connect_transfer(route.id).unwrap();
        assert_eq!(files.poll_transfer(route.id), Poll::Ready(Ok(())));
        if offset == 1 {
            lab.record().now = 20;
            files.pump(route.id, 0).unwrap();
        }
        lab.record().now = boundary - 1;
        lab.record().expire = Some((step, route.file, boundary));
        files.pump(route.id, offset).unwrap();
        let progress = files.progress().unwrap();
        assert_eq!(progress.bytes, offset);
        assert_eq!(progress.status, Status::Failed(error));
        let (opens, reads) = {
            let log = lab.record();
            (log.file_opens.len(), log.reads.len() as u64)
        };
        let expected_reads =
            offset + u64::from(matches!(step, Step::PrepareStage | Step::PreparePublish));
        assert_eq!(
            opens,
            usize::from(step != Step::PrepareOpen),
            "file opened at {boundary} ms"
        );
        assert_eq!(reads, expected_reads, "data received at {boundary} ms");
        let log = lab.record();
        assert!(log.expire.is_none());
        assert_eq!(log.staged.len() as u64, offset);
        assert!(log.published.is_empty());
        assert_eq!(log.cleaned, [route.id]);
        assert_eq!(log.drops, [route.id]);
        assert!(log.registrations.is_empty() && log.tokens.is_empty());
    }
}

#[test]
fn no_implicit_approval_or_data_path_before_both_decisions() {
    let (mut files, lab) = client();
    let route = admit(&mut files, 1, Direction::Upload);
    assert!(files.approve_endpoint(route).is_err());
    assert!(files.connect_transfer(route.id).is_err());
    files
        .update(route.id.context, 1, Update::Ack(route.id.request, false))
        .unwrap();
    assert!(files.approve_endpoint(route).is_err());
    assert!(files.connect_transfer(route.id).is_err());
    assert!(lab.record().registrations.is_empty());

    let next = admit(&mut files, 2, Direction::Download);
    ack(&mut files, next, 2);
    assert!(files.connect_transfer(next.id).is_err());
    assert!(files.pump(next.id, 0).is_err());
    assert!(matches!(files.poll_transfer(next.id), Poll::Ready(Err(_))));
    for addr in [
        "192.0.2.1:0",
        "0.0.0.0:12",
        "255.255.255.255:12",
        "[::]:12",
        "[ff02::1]:12",
        "[::ffff:224.0.0.1]:12",
    ] {
        assert!(files
            .approve_endpoint(Route {
                endpoint: addr.parse().unwrap(),
                ..next
            })
            .is_err());
    }
    assert!(files
        .approve_endpoint(Route {
            deadline_ms: 0,
            ..next
        })
        .is_err());
    lab.no_attempts();
}

#[test]
fn all_route_fields_and_the_admitted_instance_must_match() {
    let (mut files, lab) = client();
    let (mut other, _) = client();
    let foreign = approved(&mut other);
    let route = admit(&mut files, 1, Direction::Download);
    ack(&mut files, route, 1);
    let changed = [
        foreign,
        Route {
            id: ReceiptId {
                request: id(2),
                ..route.id
            },
            ..route
        },
        Route {
            channel: id(9),
            ..route
        },
        Route {
            direction: Direction::Upload,
            ..route
        },
        Route {
            file: id(9),
            ..route
        },
        Route { bytes: 2, ..route },
    ];
    let mut port = route.endpoint;
    port.set_port(12346);
    for bad in changed.into_iter().chain([
        Route {
            endpoint: endpoint(2),
            ..route
        },
        Route {
            endpoint: port,
            ..route
        },
        Route {
            deadline_ms: 51,
            ..route
        },
    ]) {
        assert!(files.connect_transfer(route.id).is_err());
        assert!(files.approve_endpoint(bad).is_err());
    }
    assert!(files.connect_transfer(foreign.id).is_err());
    lab.no_attempts();
}

#[test]
fn parallel_reverse_acks_and_one_use_data_handoff() {
    let (mut files, lab) = client();
    let a = admit(&mut files, 1, Direction::Upload);
    let b = Route {
        endpoint: "[2001:db8::1]:12345".parse().unwrap(),
        ..admit(&mut files, 2, Direction::Download)
    };
    ack(&mut files, b, 1);
    ack(&mut files, a, 2);
    {
        let log = lab.record();
        assert!(log.tokens[0].1 != log.tokens[1].1);
    }
    for route in [a, b] {
        files.acknowledge_receipt(route.id).unwrap();
        files.approve_endpoint(route).unwrap();
        assert!(files.pump(route.id, 0).is_err());
    }
    lab.no_attempts();
    files.connect_transfer(a.id).unwrap();
    files.connect_transfer(b.id).unwrap();
    lab.record().pending = true;
    assert!(files.poll_transfer(a.id).is_pending());
    assert!(files.pump(a.id, 0).is_err());
    assert!(files.connect_transfer(a.id).is_err());
    files.cancel(a.id, id(3)).unwrap();
    assert!(matches!(files.poll_transfer(a.id), Poll::Ready(Err(_))));
    assert!(lab.record().writes.is_empty());
    lab.record().pending = false;
    assert_eq!(files.poll_transfer(b.id), Poll::Ready(Ok(())));
    assert!(matches!(files.poll_transfer(b.id), Poll::Ready(Err(_))));
    assert!(files.connect_transfer(b.id).is_err());
    assert!(files.approve_endpoint(b).is_err());
    lab.record().now = b.deadline_ms - 1;
    files.pump(b.id, 0).unwrap();
    files.pump(b.id, 1).unwrap();
    assert_eq!(files.progress().unwrap().status, Status::Complete);
    assert!(files.connect_transfer(b.id).is_err());
    let log = lab.record();
    assert!(log.opens == [a, b]);
    assert_eq!(log.writes, [b.id]);
    assert_eq!(log.file_opens, [b.id]);
    assert_eq!(log.reads, [b.id, b.id]);
    assert_eq!(log.cleaned, [b.id]);
    assert_eq!(log.drops, [a.id, b.id]);
    assert!(log.registrations.is_empty());
}

#[test]
fn invalidated_grants_never_reach_open_even_after_access_returns() {
    for action in [
        "expired", "idle", "denied", "revision", "cancel", "lost", "move", "close",
    ] {
        let (mut files, lab) = client();
        let route = approved(&mut files);
        match action {
            "expired" => lab.record().now = route.deadline_ms,
            "idle" => lab.record().now = 100,
            "denied" => lab.record().denied = true,
            "revision" => lab.record().revision += 1,
            "cancel" => files.cancel(route.id, id(2)).unwrap(),
            "lost" => files.update(route.id.context, 2, Update::Lost).unwrap(),
            "move" => files
                .update(route.id.context, 2, Update::Placement(id(7)))
                .unwrap(),
            _ => files.close(),
        }
        assert!(files.connect_transfer(route.id).is_err(), "{action}");
        lab.record().denied = false;
        assert!(files.approve_endpoint(route).is_err());
        assert!(files.connect_transfer(route.id).is_err());
        assert!(lab.record().registrations.is_empty());
        lab.no_attempts();
    }
}

#[test]
fn check_actual_peer_proof_access_and_time_after_poll_before_writing() {
    for action in ["peer", "proof", "permission", "expired"] {
        let (mut files, lab) = client();
        let route = approved(&mut files);
        files.connect_transfer(route.id).unwrap();
        match action {
            "peer" => lab.record().peer = Some(endpoint(2)),
            "proof" => {
                let other = admit(&mut files, 2, Direction::Upload);
                let other_proof = lab.proof(other.id);
                lab.record().swapped = Some(other_proof);
            }
            "permission" => lab.record().revoke_on_poll = true,
            _ => lab.record().expire = Some((Step::Poll, route.file, route.deadline_ms)),
        }
        assert!(
            matches!(files.poll_transfer(route.id), Poll::Ready(Err(_))),
            "{action}"
        );
        assert!(files.connect_transfer(route.id).is_err());
        assert!(files.pump(route.id, 0).is_err());
        let log = lab.record();
        assert!(log.opens == [route]);
        assert!(log.writes.is_empty());
        assert_eq!(log.drops, [route.id]);
    }
}

#[test]
fn link_loss_cancels_sockets_and_new_epoch_cannot_reuse_old_proof() {
    let (mut files, lab) = client();
    let old = approved(&mut files);
    let proof = lab.proof(old.id);
    files.connect_transfer(old.id).unwrap();
    files.update(old.id.context, 2, Update::Lost).unwrap();
    assert_eq!(lab.record().drops, [old.id]);
    files
        .reconnect(Context::new(id(1), id(2), id(4)), old.channel, &keys())
        .unwrap();
    let fresh = approved(&mut files);
    let current = lab.proof(fresh.id);
    assert!(proof != current);
    assert!(files.connect_transfer(old.id).is_err());
    assert!(matches!(files.poll_transfer(old.id), Poll::Ready(Err(_))));
    assert!(lab.record().opens == [old]);
    files.connect_transfer(fresh.id).unwrap();
    assert_eq!(files.poll_transfer(fresh.id), Poll::Ready(Ok(())));
    files.close();
    files.close();
    let log = lab.record();
    assert_eq!(log.drops, [old.id, fresh.id]);
    assert_eq!(log.writes, [fresh.id]);
    assert!(log.registrations.is_empty());
}

#[test]
fn failed_side_effects_cannot_be_retried() {
    for fail_open in [true, false] {
        let (mut files, lab) = client();
        let route = approved(&mut files);
        lab.record().fail_open = fail_open;
        lab.record().fail_write = !fail_open;
        let result = files.connect_transfer(route.id);
        if fail_open {
            assert_eq!(result, Err(Error::Io));
        } else {
            result.unwrap();
            assert_eq!(files.poll_transfer(route.id), Poll::Ready(Err(Error::Io)));
        }
        assert!(files.connect_transfer(route.id).is_err());
        assert!(matches!(files.poll_transfer(route.id), Poll::Ready(Err(_))));
        assert!(files.pump(route.id, 0).is_err());
        let log = lab.record();
        assert!(log.opens == [route]);
        assert_eq!(log.writes.len(), usize::from(!fail_open));
        assert_eq!(log.drops.len(), usize::from(!fail_open));
        assert!(log.registrations.is_empty());
    }
}

#[test]
fn active_streams_close_on_revocation_stop_drop_and_absolute_deadline() {
    for action in ["permission", "cancel", "drop", "expire", "close", "lost"] {
        let (mut files, lab) = client();
        let route = approved(&mut files);
        files.connect_transfer(route.id).unwrap();
        assert_eq!(files.poll_transfer(route.id), Poll::Ready(Ok(())));
        lab.record().now = 40;
        files.pump(route.id, 0).unwrap();
        match action {
            "permission" => {
                lab.record().denied = true;
                files.tick();
            }
            "cancel" => files.cancel(route.id, id(2)).unwrap(),
            "drop" => drop(files),
            "expire" => {
                lab.record().now = route.deadline_ms;
                files.tick();
            }
            "lost" => files.update(route.id.context, 2, Update::Lost).unwrap(),
            _ => files.close(),
        }
        let log = lab.record();
        assert_eq!(log.drops, [route.id], "{action}");
        assert_eq!(log.writes, [route.id]);
        assert!(log.registrations.is_empty());
    }
}

#[test]
fn expiry_during_a_read_prevents_staging_or_publication() {
    for eof in [false, true] {
        let (mut files, lab) = client();
        let route = approved(&mut files);
        files.connect_transfer(route.id).unwrap();
        assert_eq!(files.poll_transfer(route.id), Poll::Ready(Ok(())));
        if eof {
            files.pump(route.id, 0).unwrap();
        }
        lab.record().expire = Some((Step::Read, route.file, route.deadline_ms));
        files.pump(route.id, u64::from(eof)).unwrap();
        assert_eq!(
            files.progress().unwrap().status,
            Status::Failed(control::Error::Stale.into())
        );
        let log = lab.record();
        assert_eq!(log.staged.len(), usize::from(eof));
        assert_eq!(log.drops, [route.id]);
    }
}

#[test]
fn registration_is_bounded_by_the_existing_result_budget() {
    let (mut files, lab) = client();
    for n in 1..=control::RECEIPT_CAPACITY as u8 {
        let route = admit(&mut files, n, Direction::Upload);
        ack(&mut files, route, n.into());
        files.acknowledge_receipt(route.id).unwrap();
        files.approve_endpoint(route).unwrap();
        files.connect_transfer(route.id).unwrap();
    }
    let extra = files
        .offer(Selection {
            direction: Direction::Download,
            file: id(900),
            local: id(901),
        })
        .unwrap();
    assert_eq!(
        files.approve(extra, id(902)),
        Err(control::Error::Busy.into())
    );
    assert_eq!(lab.record().registrations.len(), control::RECEIPT_CAPACITY);
    files.close();
    let log = lab.record();
    assert!(log.registrations.is_empty());
    assert_eq!(log.drops.len(), control::RECEIPT_CAPACITY);
    assert!(log.writes.is_empty());
}

#[test]
fn registration_and_copied_route_without_a_backend_response_cannot_dial() {
    let (mut files, lab) = client();
    let route = admit(&mut files, 1, Direction::Upload);
    let proof = lab.proof(route.id);
    let late = lab.take(route.id);
    assert!(late.proof() == &proof);
    files
        .update(route.id.context, 1, Update::Ack(route.id.request, true))
        .unwrap();
    assert_eq!(
        files.progress().unwrap().status,
        Status::Failed(control::Error::NotReady.into())
    );
    assert!(late.respond(route, id(77)).is_err());
    assert!(files.approve_endpoint(route).is_err());
    assert!(files.connect_transfer(route.id).is_err());
    assert!(lab.record().registrations.is_empty());
    lab.no_attempts();
}

#[test]
fn an_observed_response_cannot_change_scope_or_be_repaired_by_local_approval() {
    let (mut other, _) = client();
    let foreign = approved(&mut other);
    for field in [
        "owner",
        "request",
        "channel",
        "file",
        "direction",
        "bytes",
        "endpoint",
        "deadline",
    ] {
        let (mut files, lab) = client();
        let route = admit(&mut files, 1, Direction::Download);
        let mut observed = route;
        match field {
            "owner" => observed.id = foreign.id,
            "request" => observed.id.request = id(90),
            "channel" => observed.channel = id(90),
            "file" => observed.file = id(90),
            "direction" => observed.direction = Direction::Upload,
            "bytes" => observed.bytes = 2,
            "endpoint" => observed.endpoint = endpoint(9),
            _ => observed.deadline_ms += 1,
        }
        lab.respond(route.id, observed);
        files
            .update(route.id.context, 1, Update::Ack(route.id.request, true))
            .unwrap();
        assert!(files.approve_endpoint(route).is_err(), "{field}");
        assert!(files.connect_transfer(route.id).is_err(), "{field}");
        files.close();
        assert!(lab.record().tokens.is_empty());
        lab.no_attempts();
    }
}

#[test]
fn failed_admission_and_late_or_cancelled_responses_leave_no_registration() {
    let (mut files, lab) = client();
    let offer = files
        .offer(Selection {
            file: id(1),
            local: id(101),
            direction: Direction::Download,
        })
        .unwrap();
    lab.record().fail_register = true;
    assert_eq!(files.approve(offer, id(1)), Err(Error::Io));
    assert!(lab.record().registrations.is_empty());
    assert!(lab.record().negotiations.is_empty());
    lab.record().fail_register = false;
    lab.record().reject = true;
    assert_eq!(
        files.approve(offer, id(1)),
        Err(control::Error::Busy.into())
    );
    assert!(lab.record().registrations.is_empty());
    assert!(lab.record().negotiations.is_empty());
    lab.record().reject = false;
    let first = admit(&mut files, 1, Direction::Download);
    let rejected = lab.record().rejected_callback.take().unwrap();
    assert!(rejected.respond(first, id(77)).is_err());
    let duplicate = files
        .offer(Selection {
            file: id(2),
            local: id(102),
            direction: Direction::Upload,
        })
        .unwrap();
    assert_eq!(
        files.approve(duplicate, first.id.request),
        Err(control::Error::Duplicate.into())
    );
    assert_eq!(lab.record().registrations.len(), 1);
    let delayed = lab.take(first.id);
    files.cancel(first.id, id(2)).unwrap();
    let next = admit(&mut files, 3, Direction::Download);
    assert!(delayed.respond(next, id(77)).is_err());
    lab.respond(next.id, next);
    files.cancel(next.id, id(4)).unwrap();
    assert!(files.connect_transfer(next.id).is_err());
    assert!(lab.record().tokens.is_empty());
    assert!(lab.record().registrations.is_empty());
    lab.no_attempts();
}

#[test]
fn pending_response_expires_before_ack_and_cannot_unlock_another_transfer() {
    let (mut files, lab) = client();
    let first = admit(&mut files, 1, Direction::Upload);
    let second = admit(&mut files, 2, Direction::Download);
    lab.respond(first.id, second);
    files
        .update(second.id.context, 1, Update::Ack(second.id.request, true))
        .unwrap();
    assert!(files.approve_endpoint(second).is_err());
    assert!(files.connect_transfer(second.id).is_err());
    assert_eq!(lab.record().tokens.len(), 1);
    lab.record().now = second.deadline_ms;
    files.tick();
    assert!(lab.record().tokens.is_empty());
    assert!(lab.record().registrations.is_empty());
    assert!(files.active_progress().next().is_none());
    lab.no_attempts();
}

#[test]
fn sibling_inspection_or_cleanup_expires_an_already_open_handle_before_read() {
    for step in [Step::Inspect, Step::Cleanup] {
        let (mut files, lab) = client();
        let first = approved(&mut files);
        let second = Route {
            deadline_ms: 90,
            ..admit(&mut files, 2, Direction::Upload)
        };
        ack(&mut files, second, 2);
        files.approve_endpoint(second).unwrap();
        for route in [first, second] {
            files.connect_transfer(route.id).unwrap();
            assert_eq!(files.poll_transfer(route.id), Poll::Ready(Ok(())));
            files.pump(route.id, 0).unwrap();
        }
        lab.record().expire = Some((step, second.file, first.deadline_ms));
        if step == Step::Inspect {
            files.pump(first.id, 1).unwrap();
        } else {
            files.cancel(second.id, id(3)).unwrap();
        }
        let log = lab.record();
        assert_eq!(log.reads, [first.id, second.id]);
        assert!(log.published.is_empty());
        assert!(log.drops.contains(&first.id));
        assert!(log.cleaned.contains(&first.id));
        assert_eq!(
            files.terminal.last().unwrap().status,
            Status::Failed(control::Error::Stale.into())
        );
    }
}

#[test]
fn no_callback_retains_an_expired_socket_or_renews_an_expired_idle_budget() {
    for step in [
        Step::Dial,
        Step::Poll,
        Step::Write,
        Step::AfterWrite,
        Step::Open,
        Step::Stage,
        Step::Publish,
    ] {
        let (mut files, lab) = client();
        let route = approved(&mut files);
        lab.record().expire = Some((step, route.file, route.deadline_ms));
        lab.record().pending = step == Step::Poll;
        let dial = files.connect_transfer(route.id);
        if step == Step::Dial {
            assert!(dial.is_err());
        } else {
            dial.unwrap();
            let poll = files.poll_transfer(route.id);
            if matches!(step, Step::Poll | Step::Write | Step::AfterWrite) {
                assert!(matches!(poll, Poll::Ready(Err(_))));
            } else {
                assert_eq!(poll, Poll::Ready(Ok(())));
                files.pump(route.id, 0).unwrap();
                if step == Step::Publish {
                    files.pump(route.id, 1).unwrap();
                }
            }
        }
        let log = lab.record();
        assert_eq!(log.drops, [route.id]);
        assert!(log.registrations.is_empty() && log.tokens.is_empty());
        if step == Step::Write {
            assert!(log.writes.is_empty());
        }
        if step == Step::AfterWrite {
            assert_eq!(log.writes, [route.id]);
        }
        if step == Step::Publish {
            assert_eq!(log.published, [route.id]);
            assert_eq!(files.progress().unwrap().status, Status::Uncertain);
        } else {
            assert_eq!(
                files.progress().unwrap().status,
                Status::Failed(control::Error::Stale.into())
            );
            assert!(log.published.is_empty());
        }
        if step == Step::Open {
            assert!(log.reads.is_empty());
        }
        if step == Step::Stage {
            assert_eq!(log.staged, [route.id]);
            assert_eq!(log.cleaned, [route.id]);
            assert_eq!(files.progress().unwrap().bytes, 0);
        }
    }
    let (mut files, lab) = client();
    let route = Route {
        deadline_ms: 200,
        ..admit(&mut files, 1, Direction::Upload)
    };
    ack(&mut files, route, 1);
    files.approve_endpoint(route).unwrap();
    files.connect_transfer(route.id).unwrap();
    assert_eq!(files.poll_transfer(route.id), Poll::Ready(Ok(())));
    lab.record().expire = Some((Step::Stage, route.file, 100));
    files.pump(route.id, 0).unwrap();
    assert_eq!(
        files.progress().unwrap().status,
        Status::Failed(Error::IdleTimeout)
    );
    assert_eq!(lab.record().drops, [route.id]);
}

impl Backend for Lab {
    type Resolution = transport::Attempt;
    type Connection = ();
    type Request = ();

    fn resolve(
        &mut self,
        attempt: transport::Attempt,
        _: u64,
    ) -> Result<Self::Resolution, Failure> {
        Ok(attempt)
    }
    fn poll_resolution(
        &mut self,
        op: &mut Self::Resolution,
    ) -> Poll<Result<(transport::Attempt, SocketAddr), Failure>> {
        Poll::Ready(Ok((*op, endpoint(1))))
    }
    fn acquire(&mut self, _: Id, _: SocketAddr) -> Result<(), Failure> {
        Ok(())
    }
    fn poll_peer(&mut self, _: &mut ()) -> Poll<Result<transport::AuthenticatedPeer, Failure>> {
        Poll::Ready(Ok(transport::AuthenticatedPeer {
            server: id(1),
            epoch: id(3),
            endpoint: endpoint(1),
            fingerprint: transport::PeerFingerprint::new([1; 32]),
        }))
    }
    fn authenticate(
        &mut self,
        _: &mut (),
        authentication: &transport::Authentication,
    ) -> Result<(), Failure> {
        assert_eq!(authentication.context(), Context::new(id(1), id(2), id(3)));
        assert_eq!(authentication.handle(), id(2));
        Ok(())
    }
    fn bind_context(&mut self, _: &mut (), _: Context) {}
    fn poll_frame(
        &mut self,
        _: &mut (),
    ) -> Poll<Result<Frame, (transport::FailureOrigin, Failure)>> {
        self.record()
            .frame
            .take()
            .map_or(Poll::Pending, |frame| Poll::Ready(Ok(frame)))
    }
    fn send(&mut self, _: &mut (), _: Command) -> Result<(), control::Error> {
        panic!("must not discard the response callback")
    }
    fn send_transfer(
        &mut self,
        _: &mut (),
        command: Command,
        negotiation: Negotiation,
    ) -> Result<(), control::Error> {
        self.submit(command, negotiation)
    }
    fn quit(&mut self, _: &mut (), _: u64) -> Result<(), Failure> {
        Ok(())
    }
    fn poll_quit(&mut self, _: &mut ()) -> Poll<Result<(), Failure>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn driver_binds_before_send_and_cannot_retarget_a_cancelled_callback_or_ack() {
    let lab = Lab::default();
    let candidate = Context::new(id(1), id(2), id(3));
    let mut driver = Driver::new(lab.clone(), lab.clone());
    driver.start(candidate, None).unwrap();
    assert_eq!(
        driver.poll(),
        Some((candidate, Event::Resolved(endpoint(1))))
    );
    driver.approve(candidate, endpoint(1)).unwrap();
    assert_eq!(driver.poll(), Some((candidate, Event::Verified)));
    driver.authenticate(candidate, &keys()).unwrap();
    let frame = |context, sequence, incoming| {
        lab.record().frame = Some(Frame {
            context,
            sequence,
            incoming,
        });
    };
    frame(candidate, 1, Incoming::Admitted);
    assert_eq!(driver.poll(), Some((candidate, Event::Admitted)));
    frame(candidate, 2, Incoming::Synchronized(id(4)));
    assert_eq!(driver.poll(), Some((candidate, Event::Ready(id(4)))));
    let driver = RefCell::new(driver);
    let control = Driver::ready(
        &driver,
        candidate,
        &keys(),
        MockAudio::default(),
        lab.clone(),
    )
    .unwrap();
    let mut files = Files::with_egress(control, lab.clone(), lab.clone(), id(100), lab.clone());
    let first = admit(&mut files, 1, Direction::Upload);
    let old = lab.take(first.id);
    files.cancel(first.id, id(2)).unwrap();
    let next = admit(&mut files, 3, Direction::Download);
    assert!(old.respond(next, id(77)).is_err());
    frame(
        first.id.context,
        3,
        Incoming::Update(Update::Ack(first.id.request, true)),
    );
    assert_eq!(driver.borrow_mut().poll(), None);
    lab.no_attempts();
    lab.respond(next.id, next);
    let ack = || Incoming::Update(Update::Ack(next.id.request, true));
    frame(candidate, 4, ack());
    assert_eq!(driver.borrow_mut().poll(), None);
    assert!(files.approve_endpoint(next).is_err());
    frame(next.id.context, 4, ack());
    let Some((scope, Event::Update(seq, update))) = driver.borrow_mut().poll() else {
        panic!("missing scoped acknowledgement")
    };
    files.update(scope, seq, update).unwrap();
    assert!(files.connect_transfer(next.id).is_err());
    files.approve_endpoint(next).unwrap();
    files.connect_transfer(next.id).unwrap();
    assert_eq!(files.poll_transfer(next.id), Poll::Ready(Ok(())));
    frame(scope, 5, ack());
    assert_eq!(driver.borrow_mut().poll(), None);
    assert!(files.connect_transfer(next.id).is_err());
    files.close();
    let log = lab.record();
    assert!(log.opens == [next]);
    assert_eq!(log.writes, [next.id]);
    assert_eq!(log.drops, [next.id]);
    assert!(log.tokens.is_empty() && log.registrations.is_empty());
}
