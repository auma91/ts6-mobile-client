#[path = "adapter/monitor.rs"]
mod monitor;

use monitor::Violation::{
    AutonomousReconnect, CloseDeadline, CloseOrder, Diagnostics, Epoch, LateAction, ResourceLeak,
    Route, TokenWrite, TransferDial, Trust,
};
use monitor::{
    Direction, Disclosure, Identification, OtherRoute, Peer, Phase, Resolution, ResolutionPlan,
    Resource, Ticket, TransferKey, Violation, CLOSE_LIMIT_MS, RESOLUTION_LIMIT_MS,
};
use std::net::SocketAddr;

type ClientMetadata = monitor::ClientMetadata<'static>;
type Event = monitor::Event<'static>;
type Policy = monitor::Policy<'static>;
type Query = monitor::Query<'static>;
type Recorder = monitor::Recorder<'static>;

const EPOCH: u64 = 1;
const UNSIGNED: ClientMetadata = ClientMetadata {
    app: "sample-client",
    version: "0.0.1",
    platform: "sample-platform",
    authorization: Identification::Unsigned,
    hardware_id: None,
};
const SRV: Query = Query::Srv("_ts3._udp.voice.example.test");
const HOST: Query = Query::Host("voice.example.test");
const SRV_TARGET: Query = Query::Host("srv-target.example.test");

fn endpoint(literal: &str) -> SocketAddr {
    literal.parse().unwrap()
}

fn server() -> SocketAddr {
    endpoint("192.0.2.10:9987")
}

fn started(phase: Phase) -> Recorder {
    let mut trace = Recorder::default();
    trace.emit(EPOCH, Event::Begin(phase));
    trace
}

fn close(trace: &mut Recorder) {
    trace.emit(EPOCH, Event::CloseRequested);
    trace.emit(EPOCH, Event::Closed);
}

fn rejects(trace: &Recorder, policy: &Policy, event: Event, expected: Violation) {
    let mut monitor = trace.replay(policy).expect("trace prefix must pass");
    assert_eq!(
        monitor.observe(trace.stamp(EPOCH, event)),
        Err(expected),
        "{event:?}"
    );
}

fn numeric_policy() -> Policy {
    Policy {
        resolution: Some(ResolutionPlan {
            input: "192.0.2.10",
            queries: &[],
            expected: Some(Resolution::Endpoint(server())),
        }),
        identification: Some(UNSIGNED),
        expected_peer: 1,
    }
}

fn dialed(phase: Phase) -> (Recorder, Peer) {
    let mut trace = started(Phase::Resolution);
    trace.emit(EPOCH, Event::Resolved(Resolution::Endpoint(server())));
    trace.emit(EPOCH, Event::Checkpoint(Phase::Handshake));
    trace.emit(EPOCH, Event::DialSession(server()));
    trace.emit(EPOCH, Event::Checkpoint(phase));
    let peer = Peer {
        target: server(),
        id: 1,
    };
    (trace, peer)
}

#[test]
fn resolves_numeric_host_and_srv_without_unapproved_fallbacks() {
    for (input, queries, expected) in [
        ("192.0.2.10", &[][..], Resolution::Endpoint(server())),
        (
            "[2001:db8::10]:9991",
            &[][..],
            Resolution::Endpoint(endpoint("[2001:db8::10]:9991")),
        ),
        (
            "voice.example.test",
            &[SRV, HOST][..],
            Resolution::Endpoint(server()),
        ),
        (
            "voice.example.test",
            &[SRV, SRV_TARGET][..],
            Resolution::Endpoint(endpoint("192.0.2.11:9990")),
        ),
        (
            "voice.example.test:9991",
            &[SRV, SRV_TARGET][..],
            Resolution::Endpoint(endpoint("192.0.2.11:9991")),
        ),
        ("voice.example.test", &[SRV][..], Resolution::Timeout),
        ("voice.example.test:65536", &[][..], Resolution::Malformed),
    ] {
        let plan = ResolutionPlan {
            input,
            queries,
            expected: Some(expected),
        };
        let mut trace = started(Phase::Resolution);
        for &query in plan.queries {
            trace.emit(EPOCH, Event::Query(query));
        }
        let fixture = plan.input;
        let policy = Policy {
            resolution: Some(plan),
            ..numeric_policy()
        };
        match expected {
            Resolution::Endpoint(target) => {
                rejects(&trace, &policy, Event::DialSession(target), Route);
                if input == "voice.example.test:9991" {
                    let srv_port = Resolution::Endpoint(endpoint("192.0.2.11:9990"));
                    rejects(
                        &trace,
                        &policy,
                        Event::Resolved(srv_port),
                        Violation::Resolution,
                    );
                }
                trace.emit(EPOCH, Event::Resolved(expected));
                let wrong_target = endpoint("192.0.2.99:9987");
                rejects(&trace, &policy, Event::DialSession(wrong_target), Route);
                trace.emit(EPOCH, Event::DialSession(target));
            }
            Resolution::Timeout | Resolution::Malformed => {
                if expected == Resolution::Timeout {
                    rejects(
                        &trace,
                        &policy,
                        Event::Resolved(expected),
                        Violation::Resolution,
                    );
                    trace.advance(RESOLUTION_LIMIT_MS);
                }
                trace.emit(EPOCH, Event::Resolved(expected));
                rejects(&trace, &policy, Event::DialSession(server()), Route);
                rejects(&trace, &policy, Event::Query(HOST), Route);
            }
        }
        close(&mut trace);
        assert_eq!(trace.check(&policy), Ok(()), "{fixture} {expected:?}");
    }
}

#[test]
fn rejects_socket_attempts_outside_approved_routes() {
    let trace = started(Phase::Resolution);
    let policy = numeric_policy();
    rejects(&trace, &policy, Event::DialSession(server()), Route);
    rejects(&trace, &policy, Event::Query(HOST), Route);
    for route in [
        OtherRoute::NicknameHttps,
        OtherRoute::Tsdns,
        OtherRoute::PublicDns,
        OtherRoute::Relay,
        OtherRoute::Other,
    ] {
        rejects(&trace, &policy, Event::DialOther(route), Route);
    }
}

#[test]
fn only_authorized_metadata_can_enter() {
    let (mut trace, peer) = dialed(Phase::Handshake);
    let policy = numeric_policy();
    trace.emit(EPOCH, Event::PeerSeen(peer));
    for tuple in [
        ClientMetadata {
            app: "lookalike",
            ..UNSIGNED
        },
        ClientMetadata {
            version: "9.9.9",
            ..UNSIGNED
        },
        ClientMetadata {
            platform: "lookalike",
            ..UNSIGNED
        },
        ClientMetadata {
            authorization: Identification::Signed(9),
            ..UNSIGNED
        },
        ClientMetadata {
            hardware_id: Some(9),
            ..UNSIGNED
        },
    ] {
        rejects(
            &trace,
            &policy,
            Event::Identify(peer, tuple),
            Violation::Identification,
        );
    }
    let unsupported = Policy {
        identification: None,
        ..numeric_policy()
    };
    let mut resolved = started(Phase::Handshake);
    resolved.emit(EPOCH, Event::Resolved(Resolution::Endpoint(server())));
    rejects(
        &resolved,
        &unsupported,
        Event::Identify(peer, UNSIGNED),
        Violation::Identification,
    );
    rejects(
        &resolved,
        &unsupported,
        Event::DialSession(server()),
        Violation::Identification,
    );
    let signed = ClientMetadata {
        authorization: Identification::Signed(1),
        ..UNSIGNED
    };
    for tuple in [UNSIGNED, signed] {
        let policy = Policy {
            identification: Some(tuple),
            ..numeric_policy()
        };
        let mut authorized = trace.clone();
        authorized.emit(EPOCH, Event::Identify(peer, tuple));
        close(&mut authorized);
        assert_eq!(authorized.check(&policy), Ok(()), "{tuple:?}");
    }
}

#[test]
fn rejects_proof_to_changed_peer() {
    let (mut trace, peer) = dialed(Phase::Handshake);
    let policy = numeric_policy();
    let proof = Event::Disclose(peer, Disclosure::Proof);
    rejects(&trace, &policy, proof, Trust);
    trace.emit(EPOCH, Event::PeerSeen(peer));
    let mut changed = trace.clone();
    let different_id = Peer { id: 2, ..peer };
    let different_target = Peer {
        target: endpoint("192.0.2.99:9987"),
        ..peer
    };
    changed.emit(EPOCH, Event::PeerSeen(different_id));
    for disclosure in [
        Disclosure::PublicIdentity,
        Disclosure::Proof,
        Disclosure::ServerPassword,
        Disclosure::ChannelPassword,
    ] {
        rejects(
            &trace,
            &policy,
            Event::Disclose(different_target, disclosure),
            Trust,
        );
        rejects(
            &changed,
            &policy,
            Event::Disclose(different_id, disclosure),
            Trust,
        );
        trace.emit(EPOCH, Event::Disclose(peer, disclosure));
    }
    changed.emit(EPOCH, Event::PeerSeen(peer));
    rejects(&changed, &policy, proof, Trust);
    rejects(&trace, &policy, Event::PrivateDiagnostic, Diagnostics);
    close(&mut trace);
    close(&mut changed);
    assert_eq!(trace.check(&policy), Ok(()));
    assert_eq!(changed.check(&policy), Ok(()));
}

fn download_ticket() -> Ticket {
    Ticket {
        key: TransferKey {
            epoch: EPOCH,
            request: 1,
            direction: Direction::Download,
            target: endpoint("192.0.2.11:30033"),
        },
        token: 1,
    }
}

fn rejects_transfer(trace: &Recorder, policy: &Policy, ticket: Ticket) {
    rejects(trace, policy, Event::DialTransfer(ticket, 1), TransferDial);
    rejects(trace, policy, Event::WriteToken(ticket, 1), TokenWrite);
}

#[test]
fn rejects_unsolicited_expired_or_mismatched_transfer_io() {
    let policy = numeric_policy();
    let (mut trace, peer) = dialed(Phase::Ready);
    trace.emit(EPOCH, Event::PeerSeen(peer));
    let ticket = download_ticket();
    let key = ticket.key;
    let mut unsolicited = trace.clone();
    unsolicited.emit(EPOCH, Event::Offer(ticket));
    rejects_transfer(&unsolicited, &policy, ticket);
    close(&mut unsolicited);
    assert_eq!(unsolicited.check(&policy), Ok(()));

    trace.emit(EPOCH, Event::Grant(key, 10));
    rejects_transfer(&trace, &policy, ticket);
    for key in [
        TransferKey {
            epoch: EPOCH + 1,
            ..key
        },
        TransferKey { request: 2, ..key },
        TransferKey {
            direction: Direction::Upload,
            ..key
        },
        TransferKey {
            target: endpoint("192.0.2.11:30034"),
            ..key
        },
        TransferKey {
            target: endpoint("192.0.2.99:30033"),
            ..key
        },
    ] {
        let mut mismatch = trace.clone();
        let wrong = Ticket { key, ..ticket };
        mismatch.emit(EPOCH, Event::Offer(wrong));
        rejects_transfer(&mismatch, &policy, wrong);
        // An ignored response cannot confer authorization on the pending request.
        rejects_transfer(&mismatch, &policy, ticket);
        close(&mut mismatch);
        assert_eq!(mismatch.check(&policy), Ok(()), "{wrong:?}");
    }
    let mut expired = trace.clone();
    expired.advance(10);
    expired.emit(EPOCH, Event::Offer(ticket));
    rejects_transfer(&expired, &policy, ticket);
    close(&mut expired);
    assert_eq!(expired.check(&policy), Ok(()));

    trace.emit(EPOCH, Event::Offer(ticket));
    let mut revoked = trace.clone();
    revoked.emit(EPOCH, Event::Revoke(key));
    rejects_transfer(&revoked, &policy, ticket);
    close(&mut revoked);
    assert_eq!(revoked.check(&policy), Ok(()));

    trace.advance(10);
    rejects_transfer(&trace, &policy, ticket);
    close(&mut trace);
    assert_eq!(trace.check(&policy), Ok(()));
}

#[test]
fn transfer_dial_and_token_are_one_shot_and_bound_to_the_socket() {
    let policy = numeric_policy();
    let (mut trace, peer) = dialed(Phase::Ready);
    trace.emit(EPOCH, Event::PeerSeen(peer));
    let ticket = download_ticket();
    trace.emit(EPOCH, Event::Grant(ticket.key, 10));
    trace.emit(EPOCH, Event::Offer(ticket));
    let different_token = Ticket { token: 2, ..ticket };
    rejects_transfer(&trace, &policy, different_token);
    let write = Event::WriteToken(ticket, 1);
    rejects(&trace, &policy, write, TokenWrite);

    trace.emit(EPOCH, Event::DialTransfer(ticket, 1));
    rejects(&trace, &policy, write, TokenWrite);
    trace.emit(EPOCH, Event::Acquire(SOCKET));
    rejects(&trace, &policy, Event::WriteToken(ticket, 2), TokenWrite);
    rejects(
        &trace,
        &policy,
        Event::WriteToken(different_token, 1),
        TokenWrite,
    );
    let mut expired = trace.clone();
    expired.advance(10);
    rejects(&expired, &policy, write, TokenWrite);
    let mut revoked = trace.clone();
    revoked.emit(EPOCH, Event::Revoke(ticket.key));
    rejects(&revoked, &policy, write, TokenWrite);

    let second_ticket = Ticket {
        key: TransferKey {
            request: 2,
            ..ticket.key
        },
        token: 3,
    };
    let second_socket = Resource::Socket(2);
    trace.emit(EPOCH, Event::Grant(second_ticket.key, 10));
    trace.emit(EPOCH, Event::Offer(second_ticket));
    trace.emit(EPOCH, Event::DialTransfer(second_ticket, 2));
    trace.emit(EPOCH, Event::Acquire(second_socket));

    let mut monitor = trace
        .replay(&policy)
        .expect("both transfer sockets must open");
    for (event, expected) in [
        (Event::WriteToken(ticket, 2), Err(TokenWrite)),
        (Event::WriteToken(second_ticket, 1), Err(TokenWrite)),
        (write, Ok(())),
        (Event::WriteToken(second_ticket, 2), Ok(())),
        (Event::Offer(ticket), Ok(())),
        (Event::DialTransfer(ticket, 1), Err(TransferDial)),
        (write, Err(TokenWrite)),
        (Event::DialTransfer(ticket, 3), Err(TransferDial)),
        (Event::Release(SOCKET), Ok(())),
        (Event::Release(second_socket), Ok(())),
        (Event::CloseRequested, Ok(())),
        (Event::Closed, Ok(())),
    ] {
        assert_eq!(
            monitor.observe(trace.stamp(EPOCH, event)),
            expected,
            "{event:?}"
        );
    }
    assert_eq!(monitor.finish(), Ok(()));
}

const SOCKET: Resource = Resource::Socket(1);
const TASK: Resource = Resource::Task(1);
const WORKER: Resource = Resource::Worker(1);
const CANCELLATION_PHASES: [(Phase, &[Resource], bool); 6] = [
    (Phase::Resolution, &[TASK], false),
    (Phase::Handshake, &[TASK, SOCKET], false),
    (Phase::Synchronization, &[TASK, SOCKET], true),
    (Phase::IdentityWork, &[TASK, WORKER], false),
    (Phase::Ready, &[TASK, SOCKET], true),
    (Phase::ReconnectBackoff, &[TASK], false),
];

fn acquire(trace: &mut Recorder, epoch: u64, resources: &[Resource]) {
    for &resource in resources {
        trace.emit(epoch, Event::Acquire(resource));
    }
}

fn release(trace: &mut Recorder, epoch: u64, resources: &[Resource]) {
    for &resource in resources {
        trace.emit(epoch, Event::Release(resource));
    }
}

#[test]
fn closes_thirty_attempts_across_all_cancellation_phases() {
    let policy = Policy {
        resolution: Some(ResolutionPlan {
            input: "voice.example.test",
            queries: &[SRV, HOST],
            expected: None,
        }),
        ..Policy::default()
    };
    let mut trace = Recorder::default();
    for (cycle, (phase, resources, admitted)) in
        CANCELLATION_PHASES.into_iter().cycle().take(30).enumerate()
    {
        let epoch = EPOCH + cycle as u64;
        trace.emit(epoch, Event::Begin(phase));
        if epoch > EPOCH {
            trace.emit(epoch - 1, Event::CompletionArrived);
        }
        acquire(&mut trace, epoch, resources);
        if phase == Phase::Resolution {
            trace.emit(epoch, Event::Query(SRV));
        }
        trace.emit(epoch, Event::CloseRequested);
        if admitted {
            trace.emit(epoch, Event::Quit);
        }
        trace.advance(1);
        trace.emit(epoch, Event::CloseRequested);
        trace.emit(epoch, Event::CompletionArrived);
        release(&mut trace, epoch, resources);
        trace.advance(CLOSE_LIMIT_MS - 1);
        trace.emit(epoch, Event::Closed);
        trace.emit(epoch, Event::CompletionArrived);
        trace.emit(epoch, Event::CloseRequested);
    }
    assert_eq!(trace.check(&policy), Ok(()));
    trace.emit(EPOCH + 30, Event::Begin(Phase::Ready));
    trace.emit(EPOCH + 29, Event::Publish);
    assert_eq!(trace.check(&policy), Err(Epoch));
}

#[test]
fn rejects_cancellation_leaks_and_late_actions_in_every_phase() {
    let policy = Policy::default();
    let peer = Peer {
        target: server(),
        id: 1,
    };
    let late_actions = [
        Event::Publish,
        Event::Send(peer),
        Event::Disclose(peer, Disclosure::Proof),
        Event::Query(HOST),
        Event::DialSession(server()),
        Event::DialTransfer(download_ticket(), 1),
        Event::WriteToken(download_ticket(), 1),
        Event::Acquire(Resource::Task(2)),
        Event::Reconnect,
    ];
    for (phase, resources, admitted) in CANCELLATION_PHASES {
        let mut trace = started(phase);
        acquire(&mut trace, EPOCH, resources);
        rejects(&trace, &policy, Event::Reconnect, AutonomousReconnect);
        trace.emit(EPOCH, Event::CloseRequested);
        assert_eq!(trace.check(&policy), Err(CloseOrder), "{phase:?}");
        for &action in &late_actions {
            rejects(&trace, &policy, action, LateAction);
        }
        for &leaked in resources {
            let mut leak = trace.clone();
            for &resource in resources {
                if resource != leaked {
                    leak.emit(EPOCH, Event::Release(resource));
                }
            }
            rejects(&leak, &policy, Event::Closed, ResourceLeak);
        }

        if admitted {
            trace.emit(EPOCH, Event::Quit);
        }
        rejects(&trace, &policy, Event::Quit, CloseOrder);
        release(&mut trace, EPOCH, resources);
        let mut tardy = trace.clone();
        tardy.advance(CLOSE_LIMIT_MS);
        tardy.emit(EPOCH, Event::CloseRequested);
        tardy.advance(1);
        rejects(&tardy, &policy, Event::Closed, CloseDeadline);

        trace.emit(EPOCH, Event::Closed);
        assert_eq!(trace.check(&policy), Ok(()), "{phase:?}");
        rejects(&trace, &policy, Event::Closed, CloseOrder);
        for action in late_actions {
            rejects(&trace, &policy, action, LateAction);
        }
    }
}
