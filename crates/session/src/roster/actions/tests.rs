use super::*;
use crate::control::{self, DenialReason, Permissions, Room, Update as ControlUpdate};
use crate::ports::mock::{FakeClock, MockAudio, MockKey, MockTransport};
use crate::roster::{DisplayName, Member, TalkPower, Update};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const GRANTED: Capability = Capability::Available(Evidence::ServerPermissions);

#[derive(Clone, Default)]
struct TestClock(Rc<Cell<u64>>);

impl Clock for TestClock {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

#[derive(Default)]
struct PortState {
    evidence: Option<PermissionEvidence>,
    sent: Vec<Command>,
    retired: Vec<(ReceiptId, Outcome)>,
    fail_dispatch: bool,
}

#[derive(Clone, Default)]
struct FakePort(Rc<RefCell<PortState>>);

impl Port for FakePort {
    fn permission(&self, _: Scope) -> Option<PermissionEvidence> {
        self.0
            .borrow()
            .evidence
            .as_ref()
            .map(|evidence| PermissionEvidence {
                scope: evidence.scope,
                capability: evidence.capability,
                generation: evidence.generation,
            })
    }

    fn dispatch(&mut self, command: Command) -> Result<(), DispatchError> {
        let mut state = self.0.borrow_mut();
        let evidence = state.evidence.as_ref().unwrap();
        assert!(evidence.scope == command.scope());
        assert_eq!(evidence.generation, command.permission_generation());
        assert_eq!(evidence.capability, GRANTED);
        state.sent.push(command);
        if state.fail_dispatch {
            return Err(DispatchError);
        }
        Ok(())
    }

    fn invalidate_permission(&mut self, scope: Scope, generation: NonZeroU64) {
        let mut state = self.0.borrow_mut();
        if state
            .evidence
            .as_ref()
            .is_some_and(|evidence| evidence.scope == scope && evidence.generation == generation)
        {
            state.evidence = None;
        }
    }

    fn retire(&mut self, id: ReceiptId, outcome: Outcome) {
        self.0.borrow_mut().retired.push((id, outcome));
    }
}

type Client = Control<MockTransport, MockAudio, FakeClock>;

struct Fixture {
    control: Client,
    roster: Roster,
    actions: Actions<FakePort, TestClock>,
    port: FakePort,
    clock: TestClock,
    key: MockKey,
    control_sequence: u64,
    member_sequence: u64,
}

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn room(value: u64) -> Room {
    Room {
        id: id(value),
        parent: None,
        locked: false,
        visible: None,
    }
}

fn member(value: u64, channel: u64, talk_power: TalkPower) -> Member {
    Member {
        id: MemberId(id(value)),
        channel: id(channel),
        name: DisplayName::new("Synthetic participant").unwrap(),
        talk_power,
    }
}

impl Fixture {
    fn new() -> Self {
        let candidate = Context::new(id(91), id(92), id(93));
        let key = MockKey {
            server: candidate.server,
            identity: candidate.identity,
            locked: false,
        };
        let clock = TestClock::default();
        let mut control = Control::ready(
            candidate,
            id(10),
            &key,
            MockTransport::default(),
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap();
        control
            .replace_tree(
                control.snapshot().context,
                1,
                &[room(10), room(20), room(30)],
            )
            .unwrap();
        let mut roster = Roster::new(&control);
        let stamp = Stamp {
            cursor: control.snapshot().cursor(),
            sequence: id(1),
        };
        roster
            .replace(
                &control,
                stamp,
                MemberId(id(1)),
                &[
                    member(1, 10, TalkPower::Idle),
                    member(2, 10, TalkPower::Requested),
                    member(3, 20, TalkPower::Unknown),
                ],
            )
            .unwrap();
        let port = FakePort::default();
        let actions = Actions::new(&control, port.clone(), clock.clone()).unwrap();
        Self {
            control,
            roster,
            actions,
            port,
            clock,
            key,
            control_sequence: 1,
            member_sequence: 1,
        }
    }

    fn select(&self, target: u64, channel: u64, action: Action) -> Selection {
        Selection {
            stamp: Stamp {
                cursor: self.control.snapshot().cursor(),
                sequence: id(self.member_sequence),
            },
            member: MemberId(id(target)),
            channel: id(channel),
            action,
        }
    }

    fn evidence(&self, selection: Selection, capability: Capability, generation: u64) {
        self.port.0.borrow_mut().evidence = Some(PermissionEvidence {
            scope: Scope {
                selection,
                actor: MemberId(id(1)),
                actor_channel: self.control.snapshot().view.channel.unwrap(),
            },
            capability,
            generation: id(generation),
        });
    }

    fn submit(&mut self, request: u64, selection: Selection) -> Result<ReceiptId, Error> {
        self.actions
            .submit(&self.control, &mut self.roster, id(request), selection)
    }

    fn prepare(&mut self, request: u64, selection: Selection) -> Result<Confirmation, Error> {
        self.actions
            .prepare_confirmation(&self.control, &mut self.roster, id(request), selection)
    }

    fn confirm(&mut self, confirmation: Confirmation) -> Result<ReceiptId, Error> {
        self.actions
            .confirm(&self.control, &mut self.roster, confirmation)
    }

    fn acknowledge(&mut self, receipt: ReceiptId, result: Acknowledgement) -> Result<(), Error> {
        self.actions.acknowledge(&self.control, receipt, result)
    }

    fn outcome(&mut self) -> Outcome {
        self.actions.receipt(&self.control).unwrap().outcome
    }

    fn row(&mut self, target: u64) -> Option<Member> {
        self.roster
            .snapshot(&self.control)
            .unwrap()
            .membership
            .unwrap()
            .members
            .get(&MemberId(id(target)))
            .cloned()
    }

    fn observe(&mut self, update: Update) {
        self.member_sequence += 1;
        let stamp = Stamp {
            cursor: self.control.snapshot().cursor(),
            sequence: id(self.member_sequence),
        };
        self.roster.apply(&self.control, stamp, update).unwrap();
    }

    fn control_update(&mut self, update: ControlUpdate) {
        self.control_sequence += 1;
        self.control
            .update(
                self.control.snapshot().context,
                self.control_sequence,
                update,
            )
            .unwrap();
    }

    fn sent(&self) -> usize {
        self.port.0.borrow().sent.len()
    }
}

#[test]
fn explicit_talk_actions_leave_control_and_roster_to_server_observations() {
    let mut f = Fixture::new();
    let talk = Capability::Denied(
        DenialReason::InsufficientTalkPower,
        Evidence::ServerPermissions,
    );
    f.control_update(ControlUpdate::Permissions(
        id(10),
        Permissions {
            talk,
            ..Permissions::default()
        },
    ));
    let before = f.control.snapshot();

    for (request, target, action, old, new) in [
        (
            1,
            1,
            Action::RequestTalkPower,
            TalkPower::Idle,
            TalkPower::Requested,
        ),
        (
            2,
            2,
            Action::GrantTalkPower,
            TalkPower::Requested,
            TalkPower::Granted,
        ),
        (
            3,
            2,
            Action::RevokeTalkPower,
            TalkPower::Granted,
            TalkPower::Revoked,
        ),
    ] {
        let selection = f.select(target, 10, action);
        f.evidence(selection, GRANTED, request);
        let receipt = if action.requires_confirmation() {
            let prompt = f.prepare(request, selection).unwrap();
            f.confirm(prompt).unwrap()
        } else {
            f.submit(request, selection).unwrap()
        };
        assert_eq!(f.outcome(), Outcome::Pending);
        assert_eq!(f.row(target).unwrap().talk_power, old);
        let observation = Update::TalkPower {
            member: selection.member,
            channel: selection.channel,
            state: new,
        };
        if target == 1 {
            f.observe(observation.clone());
            assert_eq!(f.outcome(), Outcome::Pending);
        }
        f.acknowledge(receipt, Acknowledgement::Accepted).unwrap();
        assert_eq!(f.outcome(), Outcome::Accepted);
        if target != 1 {
            assert_eq!(f.row(target).unwrap().talk_power, old);
            f.observe(observation);
        }
        assert_eq!(f.row(target).unwrap().talk_power, new);
        assert_eq!(f.control.snapshot(), before);
        f.actions.dismiss(receipt).unwrap();
        assert_eq!(
            f.submit(request, f.select(1, 10, Action::RequestTalkPower)),
            Err(Error::Duplicate)
        );
    }
    assert_eq!(f.sent(), 3);
    assert_eq!(f.control.mock_transport().sent, 0);
}

#[test]
fn destructive_actions_use_the_displayed_member_source_and_destination() {
    let mut f = Fixture::new();
    let exact_move = f.select(
        3,
        20,
        Action::Move {
            destination: id(30),
        },
    );
    let other_move = f.select(
        3,
        20,
        Action::Move {
            destination: id(10),
        },
    );
    let remove = f.select(3, 20, Action::RemoveFromServer);
    for selection in [exact_move, remove, f.select(2, 10, Action::RevokeTalkPower)] {
        assert_eq!(f.submit(1, selection), Err(Error::ConfirmationRequired));
    }
    f.evidence(other_move, GRANTED, 1);
    assert_eq!(
        f.prepare(1, exact_move).err(),
        Some(Error::PermissionUnknown)
    );
    f.evidence(exact_move, GRANTED, 2);
    let prompt = f.prepare(1, exact_move).unwrap();
    let duplicate = f.prepare(1, exact_move).unwrap();
    assert!(prompt.scope().selection == exact_move);
    assert_eq!(prompt.scope().actor_channel, id(10));
    let moved = f.confirm(prompt).unwrap();
    f.acknowledge(moved, Acknowledgement::Accepted).unwrap();
    assert_eq!(f.row(3).unwrap().channel, id(20));
    f.actions.dismiss(moved).unwrap();
    assert_eq!(f.confirm(duplicate), Err(Error::Duplicate));
    f.observe(Update::Moved {
        member: MemberId(id(3)),
        from: id(20),
        to: id(30),
    });

    let remove = f.select(3, 30, Action::RemoveFromServer);
    f.evidence(remove, GRANTED, 3);
    let prompt = f.prepare(2, remove).unwrap();
    let removed = f.confirm(prompt).unwrap();
    f.acknowledge(removed, Acknowledgement::Accepted).unwrap();
    assert!(f.row(3).is_some());
    f.observe(Update::Left {
        member: MemberId(id(3)),
        channel: id(30),
    });
    assert!(f.row(3).is_none());
    assert_eq!(f.sent(), 2);
}

#[test]
fn stale_membership_tree_and_permissions_invalidate_confirmations() {
    let mut f = Fixture::new();
    let selection = f.select(2, 10, Action::RemoveFromServer);
    f.evidence(selection, GRANTED, 1);
    let prompt = f.prepare(1, selection).unwrap();
    f.observe(Update::Left {
        member: selection.member,
        channel: selection.channel,
    });
    f.observe(Update::Joined(member(2, 10, TalkPower::Requested)));
    assert_eq!(f.confirm(prompt), Err(Error::Stale));

    let selection = f.select(2, 10, Action::RemoveFromServer);
    f.evidence(selection, GRANTED, 2);
    let prompt = f.prepare(2, selection).unwrap();
    f.evidence(selection, GRANTED, 3);
    assert_eq!(f.confirm(prompt), Err(Error::Stale));

    let prompt = f.prepare(3, selection).unwrap();
    f.evidence(
        selection,
        Capability::Denied(DenialReason::PermissionMissing, Evidence::ServerPermissions),
        4,
    );
    assert_eq!(f.confirm(prompt), Err(Error::PermissionDenied));

    f.evidence(selection, GRANTED, 5);
    let prompt = f.prepare(4, selection).unwrap();
    f.control
        .replace_tree(f.control.snapshot().context, 2, &[room(10), room(30)])
        .unwrap();
    assert_eq!(f.confirm(prompt), Err(Error::Resync));
    assert_eq!(f.sent(), 0);
}

#[test]
fn local_moves_and_unconfirmed_placements_block_member_actions() {
    let mut f = Fixture::new();
    let selection = f.select(2, 10, Action::RemoveFromServer);
    f.evidence(selection, GRANTED, 1);
    let prompt = f.prepare(1, selection).unwrap();
    f.control
        .submit(control::Command {
            schema: control::SCHEMA,
            context: f.control.snapshot().context,
            id: id(1),
            intent: control::Intent::Move(id(20)),
        })
        .unwrap();
    assert_eq!(f.confirm(prompt), Err(Error::NotReady));
    f.control_update(ControlUpdate::Ack(id(1), true));
    f.control_update(ControlUpdate::Placement(id(20)));
    let selection = f.select(2, 10, Action::RemoveFromServer);
    assert_eq!(f.prepare(2, selection).err(), Some(Error::Resync));
    f.observe(Update::Moved {
        member: MemberId(id(1)),
        from: id(10),
        to: id(20),
    });
    let selection = f.select(2, 10, Action::RemoveFromServer);
    assert_eq!(
        f.prepare(2, selection).err(),
        Some(Error::PermissionUnknown)
    );
    assert_eq!(f.sent(), 0);
}

#[test]
fn invalid_and_unknown_targets_fail_before_dispatch() {
    let mut f = Fixture::new();
    let invalid = [
        f.select(2, 10, Action::RequestTalkPower),
        f.select(1, 10, Action::GrantTalkPower),
        f.select(3, 20, Action::GrantTalkPower),
        f.select(3, 20, Action::RevokeTalkPower),
        f.select(2, 20, Action::RemoveFromServer),
        f.select(1, 10, Action::RemoveFromServer),
        f.select(99, 10, Action::RemoveFromServer),
        f.select(
            1,
            10,
            Action::Move {
                destination: id(20),
            },
        ),
        f.select(
            2,
            10,
            Action::Move {
                destination: id(10),
            },
        ),
        f.select(
            2,
            10,
            Action::Move {
                destination: id(99),
            },
        ),
    ];
    for (index, selection) in invalid.into_iter().enumerate() {
        let request = index as u64 + 1;
        f.evidence(selection, GRANTED, request);
        let error = if selection.action.requires_confirmation() {
            f.prepare(request, selection).err()
        } else {
            f.submit(request, selection).err()
        };
        assert_eq!(error, Some(Error::WrongTarget));
    }
    assert_eq!(f.sent(), 0);
}

#[test]
fn only_current_server_granted_operation_evidence_can_authorize() {
    let mut f = Fixture::new();
    f.control_update(ControlUpdate::Permissions(
        id(10),
        Permissions {
            talk: GRANTED,
            ..Permissions::default()
        },
    ));
    let request = f.select(1, 10, Action::RequestTalkPower);
    assert_eq!(f.submit(1, request), Err(Error::PermissionUnknown));
    for (attempt, capability) in [
        (2, Capability::Unknown),
        (3, Capability::Available(Evidence::Synthetic)),
        (4, Capability::Available(Evidence::Negotiation)),
    ] {
        f.evidence(request, capability, attempt);
        assert_eq!(f.submit(attempt, request), Err(Error::PermissionUnknown));
    }
    f.evidence(
        request,
        Capability::Denied(DenialReason::PermissionMissing, Evidence::ServerPermissions),
        5,
    );
    assert_eq!(f.submit(5, request), Err(Error::PermissionDenied));
    f.evidence(request, GRANTED, 6);
    assert_eq!(f.submit(5, request), Err(Error::Duplicate));
    let mut foreign = request;
    foreign.stamp.cursor = Fixture::new().control.snapshot().cursor();
    f.evidence(foreign, GRANTED, 7);
    assert_eq!(f.submit(6, request), Err(Error::PermissionUnknown));
    assert_eq!(f.submit(7, foreign), Err(Error::Stale));
    f.control.interrupt();
    assert_eq!(f.submit(8, request), Err(Error::Stale));
    assert_eq!(f.sent(), 0);
}

#[test]
fn denial_is_terminal_redacted_and_does_not_change_membership() {
    let mut f = Fixture::new();
    let selection = f.select(2, 10, Action::RemoveFromServer);
    f.evidence(selection, GRANTED, 1);
    let prompt = f.prepare(1, selection).unwrap();
    let receipt = f.confirm(prompt).unwrap();
    assert_eq!(f.actions.dismiss(receipt), Err(Error::Busy));
    assert_eq!(f.prepare(2, selection).err(), Some(Error::Busy));
    let talk = f.select(1, 10, Action::RequestTalkPower);
    assert_eq!(f.submit(2, talk), Err(Error::Busy));
    f.acknowledge(receipt, Acknowledgement::Denied(Denial::PermissionMissing))
        .unwrap();
    let denied = Outcome::Denied(Denial::PermissionMissing);
    assert_eq!(f.outcome(), denied);
    assert_eq!(
        f.acknowledge(receipt, Acknowledgement::Accepted),
        Err(Error::Stale)
    );
    assert_eq!(f.row(2).unwrap().channel, id(10));
    assert_eq!(format!("{receipt:?}"), "ReceiptId(<redacted>)");
    assert_eq!(f.port.0.borrow().retired.as_slice(), &[(receipt, denied)]);
    assert_eq!(f.prepare(3, selection).err(), Some(Error::Busy));
    f.actions.dismiss(receipt).unwrap();
    assert_eq!(f.submit(2, talk), Err(Error::Duplicate));
    assert_eq!(
        f.prepare(3, selection).err(),
        Some(Error::PermissionUnknown)
    );
    assert_eq!(f.sent(), 1);
}

#[test]
fn permission_denial_blocks_retry_before_at_and_after_deadline() {
    let denial = Acknowledgement::Denied(Denial::PermissionMissing);
    for (elapsed, expected_ack, expected_outcome) in [
        (
            ACK_TIMEOUT_MS - 1,
            Ok(()),
            Outcome::Denied(Denial::PermissionMissing),
        ),
        (ACK_TIMEOUT_MS, Err(Error::Stale), Outcome::Uncertain),
        (ACK_TIMEOUT_MS + 1, Err(Error::Stale), Outcome::Uncertain),
    ] {
        for tick_first in [false, true] {
            let mut f = Fixture::new();
            let selection = f.select(2, 10, Action::RemoveFromServer);
            f.evidence(selection, GRANTED, 1);
            let prompt = f.prepare(1, selection).unwrap();
            let receipt = f.confirm(prompt).unwrap();

            f.clock.0.set(elapsed);
            if tick_first {
                f.actions.tick(&f.control);
            }
            assert_eq!(f.acknowledge(receipt, denial), expected_ack);
            assert_eq!(f.outcome(), expected_outcome);
            assert_eq!(
                f.port.0.borrow().retired.as_slice(),
                &[(receipt, expected_outcome)]
            );
            f.actions.dismiss(receipt).unwrap();
            assert_eq!(
                f.prepare(2, selection).err(),
                Some(Error::PermissionUnknown)
            );
            assert_eq!(f.sent(), 1);

            f.evidence(selection, GRANTED, 2);
            let retry = f.prepare(2, selection).unwrap();
            f.confirm(retry).unwrap();
            assert_eq!(f.sent(), 2);
        }
    }
}

#[test]
fn permission_denial_after_dismissal_blocks_prepared_retry() {
    let mut f = Fixture::new();
    let selection = f.select(2, 10, Action::RemoveFromServer);
    f.evidence(selection, GRANTED, 1);
    let prompt = f.prepare(1, selection).unwrap();
    let receipt = f.confirm(prompt).unwrap();

    f.clock.0.set(ACK_TIMEOUT_MS);
    assert_eq!(f.outcome(), Outcome::Uncertain);
    f.actions.dismiss(receipt).unwrap();
    let retry = f.prepare(2, selection).unwrap();

    assert_eq!(
        f.acknowledge(receipt, Acknowledgement::Denied(Denial::PermissionMissing)),
        Err(Error::Stale)
    );
    assert_eq!(f.confirm(retry), Err(Error::PermissionUnknown));
    assert_eq!(f.sent(), 1);
}

#[test]
fn permission_denial_preserves_replacement_generation_and_scope() {
    for elapsed in [ACK_TIMEOUT_MS - 1, ACK_TIMEOUT_MS] {
        for same_scope in [false, true] {
            let mut f = Fixture::new();
            let selection = f.select(2, 10, Action::RemoveFromServer);
            f.evidence(selection, GRANTED, 1);
            let prompt = f.prepare(1, selection).unwrap();
            let receipt = f.confirm(prompt).unwrap();

            let (replacement, generation) = if same_scope {
                (selection, 2)
            } else {
                (f.select(3, 20, Action::RemoveFromServer), 1)
            };
            f.evidence(replacement, GRANTED, generation);
            f.clock.0.set(elapsed);
            let result = if elapsed < ACK_TIMEOUT_MS {
                Ok(())
            } else {
                assert_eq!(f.outcome(), Outcome::Uncertain);
                Err(Error::Stale)
            };
            assert_eq!(
                f.acknowledge(receipt, Acknowledgement::Denied(Denial::PermissionMissing)),
                result
            );
            f.actions.dismiss(receipt).unwrap();
            let prompt = f.prepare(2, replacement).unwrap();
            let current = f.confirm(prompt).unwrap();
            assert_eq!(
                f.acknowledge(receipt, Acknowledgement::Denied(Denial::PermissionMissing)),
                Err(Error::Stale)
            );
            assert_eq!(
                f.actions.receipt(&f.control),
                Some(Receipt {
                    id: current,
                    outcome: Outcome::Pending,
                })
            );
            assert!(f.port.0.borrow().evidence.is_some());
            assert_eq!(f.sent(), 2);
        }
    }
}

#[test]
fn timeout_partial_dispatch_and_loss_never_replay_or_accept_late_acks() {
    let mut f = Fixture::new();
    let selection = f.select(1, 10, Action::RequestTalkPower);
    f.evidence(selection, GRANTED, 1);
    let first = f.submit(1, selection).unwrap();
    f.clock.0.set(ACK_TIMEOUT_MS - 1);
    assert_eq!(f.outcome(), Outcome::Pending);
    f.clock.0.set(ACK_TIMEOUT_MS);
    assert_eq!(
        f.acknowledge(first, Acknowledgement::Accepted),
        Err(Error::Stale)
    );
    assert_eq!(f.outcome(), Outcome::Uncertain);
    assert_eq!(f.sent(), 1);
    f.actions.dismiss(first).unwrap();
    assert_eq!(f.submit(1, selection), Err(Error::Duplicate));

    f.port.0.borrow_mut().fail_dispatch = true;
    let second = f.submit(2, selection).unwrap();
    assert_eq!(f.outcome(), Outcome::Uncertain);
    assert_eq!(
        f.acknowledge(second, Acknowledgement::Accepted),
        Err(Error::Stale)
    );
    f.actions.dismiss(second).unwrap();
    assert_eq!(f.submit(2, selection), Err(Error::Duplicate));
    f.port.0.borrow_mut().fail_dispatch = false;

    let third = f.submit(3, selection).unwrap();
    assert_eq!(
        f.acknowledge(first, Acknowledgement::Accepted),
        Err(Error::Stale)
    );
    assert_eq!(f.outcome(), Outcome::Pending);
    f.control_update(ControlUpdate::Lost);
    f.actions.tick(&f.control);
    assert_eq!(f.outcome(), Outcome::Uncertain);
    let prior = f.control.snapshot().context;
    let candidate = Context::new(prior.server, prior.identity, id(prior.epoch.get() + 1));
    f.control.reconnect(candidate, id(10), &f.key).unwrap();
    assert_eq!(
        f.acknowledge(third, Acknowledgement::Accepted),
        Err(Error::Stale)
    );
    assert_eq!(f.outcome(), Outcome::Uncertain);
    f.actions.dismiss(third).unwrap();
    assert_eq!(f.submit(4, selection), Err(Error::Stale));
    assert_eq!(f.sent(), 3);
    assert_eq!(
        f.port.0.borrow().retired.as_slice(),
        &[
            (first, Outcome::Uncertain),
            (second, Outcome::Uncertain),
            (third, Outcome::Uncertain)
        ]
    );
}

#[test]
fn replacement_owner_cannot_use_foreign_confirmation_or_receipt() {
    let mut f = Fixture::new();
    let remove = f.select(2, 10, Action::RemoveFromServer);
    f.evidence(remove, GRANTED, 1);
    let prompt = f.prepare(1, remove).unwrap();
    let old = {
        let selection = f.select(1, 10, Action::RequestTalkPower);
        f.evidence(selection, GRANTED, 2);
        f.submit(1, selection).unwrap()
    };
    f.actions = Actions::new(&f.control, f.port.clone(), f.clock.clone()).unwrap();
    assert_eq!(
        f.port.0.borrow().retired.as_slice(),
        &[(old, Outcome::Uncertain)]
    );
    assert_eq!(f.confirm(prompt), Err(Error::Stale));

    let selection = f.select(1, 10, Action::RequestTalkPower);
    let current = f.submit(1, selection).unwrap();
    assert_eq!(current.request(), old.request());
    assert_ne!(current, old);
    assert_eq!(
        f.acknowledge(old, Acknowledgement::Accepted),
        Err(Error::Stale)
    );
    assert_eq!(
        f.acknowledge(old, Acknowledgement::Denied(Denial::PermissionMissing)),
        Err(Error::Stale)
    );
    assert!(f.port.0.borrow().evidence.is_some());
    assert_eq!(f.outcome(), Outcome::Pending);
    f.control.close();
    assert_eq!(f.outcome(), Outcome::Uncertain);
    assert_eq!(f.sent(), 2);
}
