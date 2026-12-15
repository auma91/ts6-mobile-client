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
const SESSION_SOCKET_ID: u64 = 4;
const SESSION_SOCKET: Resource = Resource::Socket(SESSION_SOCKET_ID);
const FIRST_TRANSFER_SOCKET: Resource = Resource::Socket(1);
const TASK: Resource = Resource::Task(1);
const WORKER: Resource = Resource::Worker(1);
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

fn close_dialed(trace: &mut Recorder, admitted: bool) {
    trace.emit(EPOCH, Event::CloseRequested);
    if admitted {
        trace.emit(EPOCH, Event::Quit(SESSION_SOCKET_ID));
    }
    trace.emit(EPOCH, Event::Release(SESSION_SOCKET));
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
            expected: Resolution::Endpoint(server()),
        }),
        identification: Some(UNSIGNED),
        expected_peer: 1,
    }
}

fn dns_policy() -> Policy {
    Policy {
        resolution: Some(ResolutionPlan {
            input: "voice.example.test",
            queries: &[SRV, HOST],
            expected: Resolution::Endpoint(server()),
        }),
        ..numeric_policy()
    }
}

fn dial_session(trace: &mut Recorder, epoch: u64, target: SocketAddr) {
    let socket = session_socket_id(epoch);
    trace.emit(epoch, Event::DialSession(target, socket));
    trace.emit(epoch, Event::Acquire(Resource::Socket(socket)));
}

fn session_socket_id(epoch: u64) -> u64 {
    SESSION_SOCKET_ID + epoch - EPOCH
}

fn handshaking() -> Recorder {
    let mut trace = started(Phase::Resolution);
    trace.emit(EPOCH, Event::Resolved(Resolution::Endpoint(server())));
    trace.emit(EPOCH, Event::Checkpoint(Phase::Handshake));
    trace
}

fn dialed() -> (Recorder, Peer) {
    let mut trace = handshaking();
    dial_session(&mut trace, EPOCH, server());
    let peer = Peer {
        target: server(),
        id: 1,
    };
    (trace, peer)
}

fn admit(trace: &mut Recorder, epoch: u64, peer: Peer, phase: Phase) {
    trace.emit(epoch, Event::PeerSeen(peer));
    trace.emit(epoch, Event::Identify(peer, UNSIGNED));
    trace.emit(epoch, Event::Checkpoint(phase));
}

fn admitted_session(phase: Phase) -> Recorder {
    let (mut trace, peer) = dialed();
    admit(&mut trace, EPOCH, peer, phase);
    trace
}

#[test]
fn admission_requires_identification() {
    let (mut trace, peer) = dialed();
    let policy = numeric_policy();
    let identify = Event::Identify(peer, UNSIGNED);
    rejects(&trace, &policy, identify, Trust);
    trace.emit(EPOCH, Event::PeerSeen(peer));
    rejects(&trace, &policy, Event::Send(peer), Violation::Phase);
    for phase in [Phase::Synchronization, Phase::Ready] {
        rejects(
            &trace,
            &policy,
            Event::Checkpoint(phase),
            Violation::Identification,
        );
    }
    trace.emit(EPOCH, identify);
    rejects(&trace, &policy, identify, Violation::Identification);

    trace.emit(EPOCH, Event::Checkpoint(Phase::Synchronization));
    let mut changed = trace.clone();
    changed.emit(EPOCH, Event::PeerSeen(Peer { id: 2, ..peer }));
    changed.emit(EPOCH, Event::PeerSeen(peer));
    rejects(&changed, &policy, Event::Checkpoint(Phase::Ready), Trust);
    close_dialed(&mut changed, true);
    assert_eq!(changed.check(&policy), Ok(()));

    trace.emit(EPOCH, Event::Checkpoint(Phase::Ready));
    for phase in [Phase::Resolution, Phase::Handshake, Phase::ReconnectBackoff] {
        rejects(&trace, &policy, Event::Checkpoint(phase), Violation::Phase);
    }
    trace.emit(EPOCH, Event::Send(peer));
    close_dialed(&mut trace, true);
    assert_eq!(trace.check(&policy), Ok(()));
}

#[test]
fn an_epoch_cannot_start_or_skip_setup_at_an_admitted_phase() {
    let policy = numeric_policy();
    let mut resolving = started(Phase::Resolution);
    resolving.emit(EPOCH, Event::Resolved(Resolution::Endpoint(server())));
    for phase in [Phase::Handshake, Phase::Synchronization, Phase::Ready] {
        assert_eq!(started(phase).check(&policy), Err(Violation::Phase));
    }
    for phase in [Phase::Synchronization, Phase::Ready] {
        rejects(
            &resolving,
            &policy,
            Event::Checkpoint(phase),
            Violation::Phase,
        );
    }
}

#[test]
fn socket_acquisition_requires_a_matching_dial() {
    let mut trace = handshaking();
    let policy = numeric_policy();
    let acquire = Event::Acquire(SESSION_SOCKET);
    rejects(&trace, &policy, acquire, Violation::ResourceAccounting);

    trace.emit(EPOCH, Event::DialSession(server(), SESSION_SOCKET_ID));
    rejects(
        &trace,
        &policy,
        Event::Acquire(Resource::Socket(9)),
        Violation::ResourceAccounting,
    );
    rejects(
        &trace,
        &policy,
        Event::PeerSeen(Peer {
            target: server(),
            id: 1,
        }),
        Trust,
    );
    let mut opened = trace.clone();
    opened.emit(EPOCH, acquire);
    rejects(&opened, &policy, acquire, Violation::ResourceAccounting);
    opened.emit(EPOCH, Event::Release(SESSION_SOCKET));
    rejects(&opened, &policy, acquire, Violation::ResourceAccounting);
    close(&mut opened);
    assert_eq!(opened.check(&policy), Ok(()));

    close(&mut trace);
    assert_eq!(
        trace.check(&policy),
        Ok(()),
        "a failed or pending dial may have no socket"
    );
    let next_epoch = EPOCH + 1;
    trace.emit(next_epoch, Event::Begin(Phase::Resolution));
    trace.emit(next_epoch, Event::Resolved(Resolution::Endpoint(server())));
    trace.emit(next_epoch, Event::Checkpoint(Phase::Handshake));
    let mut monitor = trace.replay(&policy).unwrap();
    assert_eq!(
        monitor.observe(trace.stamp(next_epoch, Event::DialSession(server(), SESSION_SOCKET_ID))),
        Err(Route)
    );
}

#[test]
fn releasing_the_session_socket_ends_peer_authority() {
    let (mut trace, peer) = dialed();
    let policy = numeric_policy();
    trace.emit(EPOCH, Event::PeerSeen(peer));
    let mut admitted = trace.clone();
    admitted.emit(EPOCH, Event::Identify(peer, UNSIGNED));
    admitted.emit(EPOCH, Event::Checkpoint(Phase::Synchronization));
    admitted.emit(EPOCH, Event::Release(SESSION_SOCKET));
    rejects(&admitted, &policy, Event::Checkpoint(Phase::Ready), Trust);
    rejects(&admitted, &policy, Event::Send(peer), Trust);

    trace.emit(EPOCH, Event::Release(SESSION_SOCKET));
    for event in [
        Event::Disclose(peer, Disclosure::Proof, SESSION_SOCKET_ID),
        Event::Identify(peer, UNSIGNED),
        Event::PeerSeen(peer),
    ] {
        rejects(&trace, &policy, event, Trust);
    }
}

#[test]
fn only_peer_evidence_from_the_open_epoch_can_authorize_identification() {
    let (mut trace, peer) = dialed();
    close_dialed(&mut trace, false);
    let epoch = EPOCH + 1;
    trace.emit(epoch, Event::Begin(Phase::Resolution));
    trace.emit(epoch, Event::Resolved(Resolution::Endpoint(server())));
    trace.emit(epoch, Event::Checkpoint(Phase::Handshake));
    dial_session(&mut trace, epoch, server());
    trace.emit(EPOCH, Event::PeerSeen(peer));
    let policy = numeric_policy();
    let mut monitor = trace.replay(&policy).unwrap();
    let identify = trace.stamp(epoch, Event::Identify(peer, UNSIGNED));
    assert_eq!(monitor.observe(identify), Err(Trust));
    assert_eq!(
        monitor.observe(trace.stamp(EPOCH, Event::Identify(peer, UNSIGNED))),
        Err(Epoch)
    );

    admit(&mut trace, epoch, peer, Phase::Ready);
    trace.emit(EPOCH, Event::PeerSeen(Peer { id: 2, ..peer }));
    trace.emit(epoch, Event::Send(peer));
    trace.emit(epoch, Event::CloseRequested);
    trace.emit(epoch, Event::Quit(session_socket_id(epoch)));
    trace.emit(
        epoch,
        Event::Release(Resource::Socket(session_socket_id(epoch))),
    );
    trace.emit(epoch, Event::Closed);
    assert_eq!(trace.check(&policy), Ok(()));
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
            expected,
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
                rejects(
                    &trace,
                    &policy,
                    Event::DialSession(target, SESSION_SOCKET_ID),
                    Route,
                );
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
                trace.emit(EPOCH, Event::Checkpoint(Phase::Handshake));
                let wrong_target = endpoint("192.0.2.99:9987");
                rejects(
                    &trace,
                    &policy,
                    Event::DialSession(wrong_target, SESSION_SOCKET_ID),
                    Route,
                );
                dial_session(&mut trace, EPOCH, target);
                close_dialed(&mut trace, false);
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
                rejects(
                    &trace,
                    &policy,
                    Event::DialSession(server(), SESSION_SOCKET_ID),
                    Route,
                );
                rejects(&trace, &policy, Event::Query(HOST), Route);
                close(&mut trace);
            }
        }
        assert_eq!(trace.check(&policy), Ok(()), "{fixture} {expected:?}");
    }
}

#[test]
fn rejects_socket_attempts_outside_approved_routes() {
    let trace = started(Phase::Resolution);
    let policy = numeric_policy();
    rejects(
        &trace,
        &policy,
        Event::DialSession(server(), SESSION_SOCKET_ID),
        Route,
    );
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
fn cancels_pending_dns_with_the_same_plan_as_successful_resolution() {
    let policy = dns_policy();
    let mut pending = started(Phase::Resolution);
    pending.emit(EPOCH, Event::Acquire(TASK));
    pending.emit(EPOCH, Event::Query(SRV));
    let expected = Resolution::Endpoint(server());
    rejects(
        &pending,
        &policy,
        Event::Resolved(expected),
        Violation::Resolution,
    );
    rejects(&pending, &policy, Event::Query(SRV_TARGET), Route);
    rejects(
        &pending,
        &policy,
        Event::DialSession(server(), SESSION_SOCKET_ID),
        Route,
    );

    let mut resolved = pending.clone();
    resolved.emit(EPOCH, Event::Query(HOST));
    rejects(
        &resolved,
        &policy,
        Event::Resolved(Resolution::Endpoint(endpoint("192.0.2.99:9987"))),
        Violation::Resolution,
    );
    resolved.emit(EPOCH, Event::Resolved(expected));
    resolved.emit(EPOCH, Event::Release(TASK));
    resolved.emit(EPOCH, Event::Checkpoint(Phase::Handshake));
    close(&mut resolved);
    assert_eq!(resolved.check(&policy), Ok(()));

    rejects(
        &pending,
        &policy,
        Event::Checkpoint(Phase::Handshake),
        Violation::Resolution,
    );

    pending.emit(EPOCH, Event::CloseRequested);
    rejects(&pending, &policy, Event::Resolved(expected), LateAction);
    rejects(&pending, &policy, Event::Closed, ResourceLeak);
    pending.advance(CLOSE_LIMIT_MS);
    pending.emit(EPOCH, Event::Release(TASK));
    assert_eq!(pending.check(&policy), Err(CloseOrder));

    let mut tardy = pending.clone();
    tardy.advance(1);
    rejects(&tardy, &policy, Event::Closed, CloseDeadline);
    pending.emit(EPOCH, Event::Closed);
    assert_eq!(pending.check(&policy), Ok(()));
}

#[test]
fn first_close_request_must_cancel_pending_dns_by_the_resolution_limit() {
    let policy = dns_policy();
    let mut pending = started(Phase::Resolution);
    pending.emit(EPOCH, Event::Acquire(TASK));
    pending.emit(EPOCH, Event::Query(SRV));

    for elapsed in [RESOLUTION_LIMIT_MS - 1, RESOLUTION_LIMIT_MS] {
        let mut canceled = pending.clone();
        canceled.advance(elapsed);
        canceled.emit(EPOCH, Event::CloseRequested);
        canceled.advance(CLOSE_LIMIT_MS);
        canceled.emit(EPOCH, Event::CloseRequested);
        canceled.emit(EPOCH, Event::Release(TASK));
        canceled.emit(EPOCH, Event::Closed);
        assert_eq!(canceled.check(&policy), Ok(()), "canceled at {elapsed} ms");
    }

    let mut tardy = pending.clone();
    tardy.advance(RESOLUTION_LIMIT_MS + 1);
    tardy.emit(EPOCH, Event::CloseRequested);
    tardy.emit(EPOCH, Event::Release(TASK));
    tardy.emit(EPOCH, Event::Closed);
    assert_eq!(tardy.check(&policy), Err(Violation::Resolution));

    pending.emit(EPOCH, Event::Query(HOST));
    pending.emit(EPOCH, Event::Resolved(Resolution::Endpoint(server())));
    pending.emit(EPOCH, Event::Release(TASK));
    let mut handshaking = pending.clone();
    handshaking.emit(EPOCH, Event::Checkpoint(Phase::Handshake));
    for mut resolved in [pending, handshaking] {
        resolved.advance(RESOLUTION_LIMIT_MS + 1);
        close(&mut resolved);
        assert_eq!(resolved.check(&policy), Ok(()));
    }
}

#[test]
fn only_authorized_metadata_can_enter() {
    let (mut trace, peer) = dialed();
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
    let resolved = handshaking();
    rejects(
        &resolved,
        &unsupported,
        Event::Identify(peer, UNSIGNED),
        Violation::Identification,
    );
    rejects(
        &resolved,
        &unsupported,
        Event::DialSession(server(), SESSION_SOCKET_ID),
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
        close_dialed(&mut authorized, false);
        assert_eq!(authorized.check(&policy), Ok(()), "{tuple:?}");
    }
}

#[test]
fn rejects_proof_to_changed_peer() {
    let (mut trace, peer) = dialed();
    let policy = numeric_policy();
    let proof = Event::Disclose(peer, Disclosure::Proof, SESSION_SOCKET_ID);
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
            Event::Disclose(different_target, disclosure, SESSION_SOCKET_ID),
            Trust,
        );
        rejects(
            &changed,
            &policy,
            Event::Disclose(different_id, disclosure, SESSION_SOCKET_ID),
            Trust,
        );
        trace.emit(EPOCH, Event::Disclose(peer, disclosure, SESSION_SOCKET_ID));
    }
    changed.emit(EPOCH, Event::PeerSeen(peer));
    rejects(&changed, &policy, proof, Trust);
    rejects(&trace, &policy, Event::PrivateDiagnostic, Diagnostics);
    close_dialed(&mut trace, false);
    close_dialed(&mut changed, false);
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

#[test]
fn rejects_disclosure_on_an_open_transfer_socket_at_the_session_endpoint() {
    let (mut trace, peer) = dialed();
    let policy = numeric_policy();
    admit(&mut trace, EPOCH, peer, Phase::Ready);
    let mut ticket = download_ticket();
    ticket.key.target = peer.target;
    let transfer_socket = 1;
    trace.emit(EPOCH, Event::Grant(ticket.key, 10));
    trace.emit(EPOCH, Event::Offer(ticket));
    trace.emit(EPOCH, Event::DialTransfer(ticket, transfer_socket));
    trace.emit(EPOCH, Event::Acquire(Resource::Socket(transfer_socket)));
    trace.emit(EPOCH, Event::WriteToken(ticket, transfer_socket));

    for disclosure in [
        Disclosure::PublicIdentity,
        Disclosure::Proof,
        Disclosure::ServerPassword,
        Disclosure::ChannelPassword,
    ] {
        rejects(
            &trace,
            &policy,
            Event::Disclose(peer, disclosure, transfer_socket),
            Trust,
        );
    }
    rejects(
        &trace,
        &policy,
        Event::Disclose(peer, Disclosure::ServerPassword, SESSION_SOCKET_ID),
        Violation::Phase,
    );
    trace.emit(
        EPOCH,
        Event::Disclose(peer, Disclosure::ChannelPassword, SESSION_SOCKET_ID),
    );
    trace.emit(EPOCH, Event::Release(Resource::Socket(transfer_socket)));
    close_dialed(&mut trace, true);
    assert_eq!(trace.check(&policy), Ok(()));
}

#[test]
fn server_password_is_one_shot_per_authorized_handshake() {
    let (mut trace, peer) = dialed();
    let policy = numeric_policy();
    let first = Event::Disclose(peer, Disclosure::ServerPassword, SESSION_SOCKET_ID);
    trace.emit(EPOCH, Event::PeerSeen(peer));
    trace.emit(EPOCH, first);
    trace.advance(1);
    trace.emit(EPOCH, Event::PeerSeen(peer));
    rejects(&trace, &policy, first, Violation::ServerPasswordReplay);
    close_dialed(&mut trace, false);

    let epoch = EPOCH + 1;
    let socket = session_socket_id(epoch);
    trace.emit(epoch, Event::Begin(Phase::Resolution));
    trace.emit(epoch, Event::Resolved(Resolution::Endpoint(server())));
    trace.emit(epoch, Event::Checkpoint(Phase::Handshake));
    dial_session(&mut trace, epoch, server());
    let next = Event::Disclose(peer, Disclosure::ServerPassword, socket);
    let mut monitor = trace.replay(&policy).unwrap();
    assert_eq!(monitor.observe(trace.stamp(EPOCH, first)), Err(Epoch));
    assert_eq!(monitor.observe(trace.stamp(epoch, next)), Err(Trust));

    for (event, expected) in [
        (Event::PeerSeen(peer), Ok(())),
        (first, Err(Trust)),
        (next, Ok(())),
        (next, Err(Violation::ServerPasswordReplay)),
        (Event::Identify(peer, UNSIGNED), Ok(())),
        (Event::Checkpoint(Phase::Ready), Ok(())),
        (Event::CloseRequested, Ok(())),
        (Event::Quit(socket), Ok(())),
        (Event::Release(Resource::Socket(socket)), Ok(())),
        (Event::Closed, Ok(())),
    ] {
        assert_eq!(
            monitor.observe(trace.stamp(epoch, event)),
            expected,
            "{event:?}"
        );
    }
    assert_eq!(monitor.finish(), Ok(()));
}

fn rejects_transfer(trace: &Recorder, policy: &Policy, ticket: Ticket) {
    rejects(trace, policy, Event::DialTransfer(ticket, 1), TransferDial);
    rejects(trace, policy, Event::WriteToken(ticket, 1), TokenWrite);
}

#[test]
fn rejects_unsolicited_expired_or_mismatched_transfer_io() {
    let policy = numeric_policy();
    let mut trace = admitted_session(Phase::Ready);
    let ticket = download_ticket();
    let key = ticket.key;
    let mut unsolicited = trace.clone();
    unsolicited.emit(EPOCH, Event::Offer(ticket));
    rejects_transfer(&unsolicited, &policy, ticket);
    close_dialed(&mut unsolicited, true);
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
        close_dialed(&mut mismatch, true);
        assert_eq!(mismatch.check(&policy), Ok(()), "{wrong:?}");
    }
    let mut expired = trace.clone();
    expired.advance(10);
    expired.emit(EPOCH, Event::Offer(ticket));
    rejects_transfer(&expired, &policy, ticket);
    close_dialed(&mut expired, true);
    assert_eq!(expired.check(&policy), Ok(()));

    trace.emit(EPOCH, Event::Offer(ticket));
    let mut revoked = trace.clone();
    revoked.emit(EPOCH, Event::Revoke(key));
    rejects_transfer(&revoked, &policy, ticket);
    close_dialed(&mut revoked, true);
    assert_eq!(revoked.check(&policy), Ok(()));

    trace.advance(10);
    rejects_transfer(&trace, &policy, ticket);
    close_dialed(&mut trace, true);
    assert_eq!(trace.check(&policy), Ok(()));
}

#[test]
fn transfer_dial_and_token_are_one_shot_and_bound_to_the_socket() {
    let policy = numeric_policy();
    let mut trace = admitted_session(Phase::Ready);
    let ticket = download_ticket();
    trace.emit(EPOCH, Event::Grant(ticket.key, 10));
    trace.emit(EPOCH, Event::Offer(ticket));
    let different_token = Ticket { token: 2, ..ticket };
    rejects_transfer(&trace, &policy, different_token);
    let write = Event::WriteToken(ticket, 1);
    rejects(&trace, &policy, write, TokenWrite);
    let acquire = Event::Acquire(FIRST_TRANSFER_SOCKET);
    rejects(&trace, &policy, acquire, Violation::ResourceAccounting);
    rejects(
        &trace,
        &policy,
        Event::DialTransfer(ticket, SESSION_SOCKET_ID),
        TransferDial,
    );

    trace.emit(EPOCH, Event::DialTransfer(ticket, 1));
    rejects(&trace, &policy, write, TokenWrite);
    let mut lost_session = trace.clone();
    lost_session.emit(EPOCH, Event::Release(SESSION_SOCKET));
    rejects(
        &lost_session,
        &policy,
        acquire,
        Violation::ResourceAccounting,
    );
    let mut expired_acquisition = trace.clone();
    expired_acquisition.advance(10);
    rejects(
        &expired_acquisition,
        &policy,
        acquire,
        Violation::ResourceAccounting,
    );
    trace.emit(EPOCH, acquire);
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
    rejects(
        &trace,
        &policy,
        Event::DialTransfer(second_ticket, 1),
        TransferDial,
    );
    let mut lost_session = trace.clone();
    lost_session.emit(EPOCH, Event::Release(SESSION_SOCKET));
    rejects(&lost_session, &policy, write, TokenWrite);
    rejects(
        &lost_session,
        &policy,
        Event::DialTransfer(second_ticket, 2),
        TransferDial,
    );
    let extra_key = TransferKey {
        request: 3,
        ..ticket.key
    };
    rejects(
        &lost_session,
        &policy,
        Event::Grant(extra_key, 10),
        Violation::Grant,
    );
    lost_session.emit(EPOCH, Event::CloseRequested);
    rejects(&lost_session, &policy, Event::Closed, ResourceLeak);
    lost_session.emit(EPOCH, Event::Release(FIRST_TRANSFER_SOCKET));
    lost_session.emit(EPOCH, Event::Closed);
    assert_eq!(lost_session.check(&policy), Ok(()));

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
        (Event::Release(FIRST_TRANSFER_SOCKET), Ok(())),
        (acquire, Err(Violation::ResourceAccounting)),
        (Event::Release(second_socket), Ok(())),
        (Event::CloseRequested, Ok(())),
        (Event::Quit(SESSION_SOCKET_ID), Ok(())),
        (Event::Release(SESSION_SOCKET), Ok(())),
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

const CANCELLATION_PHASES: [(Phase, &[Resource], bool); 6] = [
    (Phase::Resolution, &[TASK], false),
    (Phase::Handshake, &[TASK, SESSION_SOCKET], false),
    (Phase::Synchronization, &[TASK, SESSION_SOCKET], true),
    (Phase::IdentityWork, &[TASK, WORKER], false),
    (Phase::Ready, &[TASK, SESSION_SOCKET], true),
    (Phase::ReconnectBackoff, &[TASK], false),
];

fn begin_cancellation_attempt(trace: &mut Recorder, epoch: u64, phase: Phase) {
    trace.emit(epoch, Event::Begin(Phase::Resolution));
    trace.emit(epoch, Event::Acquire(TASK));
    trace.emit(epoch, Event::Query(SRV));
    if phase == Phase::Resolution {
        return;
    }

    trace.emit(epoch, Event::Query(HOST));
    trace.emit(epoch, Event::Resolved(Resolution::Endpoint(server())));
    trace.emit(epoch, Event::Checkpoint(Phase::Handshake));
    dial_session(trace, epoch, server());
    match phase {
        Phase::Handshake => {}
        Phase::Synchronization | Phase::Ready => {
            let peer = Peer {
                target: server(),
                id: 1,
            };
            admit(trace, epoch, peer, phase);
        }
        Phase::IdentityWork | Phase::ReconnectBackoff => {
            trace.emit(
                epoch,
                Event::Release(Resource::Socket(session_socket_id(epoch))),
            );
            trace.emit(epoch, Event::Checkpoint(phase));
            if phase == Phase::IdentityWork {
                trace.emit(epoch, Event::Acquire(WORKER));
            }
        }
        Phase::Resolution => unreachable!("lookup is pending in the resolution fixture"),
    }
}

fn release(trace: &mut Recorder, epoch: u64, resources: &[Resource]) {
    for &resource in resources {
        let resource = match resource {
            SESSION_SOCKET => Resource::Socket(session_socket_id(epoch)),
            resource => resource,
        };
        trace.emit(epoch, Event::Release(resource));
    }
}

#[test]
fn admitted_close_requires_a_quit_attempt() {
    let policy = numeric_policy();
    let quit = Event::Quit(SESSION_SOCKET_ID);
    for phase in [Phase::Synchronization, Phase::Ready] {
        let mut trace = admitted_session(phase);
        rejects(&trace, &policy, quit, CloseOrder);
        trace.emit(EPOCH, Event::CloseRequested);
        rejects(&trace, &policy, Event::Closed, ResourceLeak);

        let mut released_first = trace.clone();
        released_first.emit(EPOCH, Event::Release(SESSION_SOCKET));
        rejects(&released_first, &policy, Event::Closed, CloseOrder);
        rejects(&released_first, &policy, quit, CloseOrder);

        trace.advance(CLOSE_LIMIT_MS);
        trace.emit(EPOCH, Event::CloseRequested);
        let mut tardy = trace.clone();
        tardy.advance(1);
        rejects(&tardy, &policy, quit, CloseDeadline);

        trace.emit(EPOCH, quit);
        rejects(&trace, &policy, quit, CloseOrder);
        trace.emit(EPOCH, Event::Release(SESSION_SOCKET));
        trace.emit(EPOCH, Event::Closed);
        assert_eq!(trace.check(&policy), Ok(()), "{phase:?}");
    }
}

#[test]
fn admitted_session_socket_lost_before_close_needs_no_quit() {
    let policy = numeric_policy();
    for phase in [Phase::Synchronization, Phase::Ready] {
        let (mut trace, peer) = dialed();
        admit(&mut trace, EPOCH, peer, phase);
        trace.emit(EPOCH, Event::Release(SESSION_SOCKET));
        rejects(&trace, &policy, Event::Send(peer), Trust);
        rejects(
            &trace,
            &policy,
            Event::Disclose(peer, Disclosure::Proof, SESSION_SOCKET_ID),
            Trust,
        );
        rejects(
            &trace,
            &policy,
            Event::Acquire(SESSION_SOCKET),
            Violation::ResourceAccounting,
        );

        trace.emit(EPOCH, Event::CloseRequested);
        rejects(&trace, &policy, Event::Quit(SESSION_SOCKET_ID), CloseOrder);
        trace.emit(EPOCH, Event::Closed);
        assert_eq!(trace.check(&policy), Ok(()), "{phase:?}");
    }
}

#[test]
fn quit_requires_the_admitted_session_socket_to_still_be_active() {
    let policy = numeric_policy();
    let mut trace = admitted_session(Phase::Ready);
    let ticket = download_ticket();
    trace.emit(EPOCH, Event::Grant(ticket.key, 10));
    trace.emit(EPOCH, Event::Offer(ticket));
    trace.emit(EPOCH, Event::DialTransfer(ticket, 1));
    trace.emit(EPOCH, Event::Acquire(FIRST_TRANSFER_SOCKET));
    trace.emit(EPOCH, Event::CloseRequested);

    rejects(&trace, &policy, Event::Quit(1), CloseOrder);
    let quit = Event::Quit(SESSION_SOCKET_ID);
    let mut released_first = trace.clone();
    released_first.emit(EPOCH, Event::Release(SESSION_SOCKET));
    rejects(&released_first, &policy, quit, CloseOrder);
    rejects(&released_first, &policy, Event::Closed, ResourceLeak);
    released_first.emit(EPOCH, Event::Release(FIRST_TRANSFER_SOCKET));
    rejects(&released_first, &policy, Event::Closed, CloseOrder);

    trace.emit(EPOCH, quit);
    trace.emit(EPOCH, Event::Release(SESSION_SOCKET));
    rejects(&trace, &policy, Event::Closed, ResourceLeak);
    trace.emit(EPOCH, Event::Release(FIRST_TRANSFER_SOCKET));
    trace.emit(EPOCH, Event::Closed);
    assert_eq!(trace.check(&policy), Ok(()));
}

#[test]
fn closes_thirty_attempts_across_all_cancellation_phases() {
    let policy = dns_policy();
    let mut trace = Recorder::default();
    for (cycle, (phase, resources, admitted)) in
        CANCELLATION_PHASES.into_iter().cycle().take(30).enumerate()
    {
        let epoch = EPOCH + cycle as u64;
        begin_cancellation_attempt(&mut trace, epoch, phase);
        if epoch > EPOCH {
            trace.emit(epoch - 1, Event::CompletionArrived);
        }
        trace.emit(epoch, Event::CloseRequested);
        if admitted {
            trace.emit(epoch, Event::Quit(session_socket_id(epoch)));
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
    begin_cancellation_attempt(&mut trace, EPOCH + 30, Phase::Ready);
    trace.emit(EPOCH + 29, Event::Publish);
    assert_eq!(trace.check(&policy), Err(Epoch));
}

#[test]
fn rejects_cancellation_leaks_and_late_actions_in_every_phase() {
    let policy = dns_policy();
    let peer = Peer {
        target: server(),
        id: 1,
    };
    let late_actions = [
        Event::Publish,
        Event::Send(peer),
        Event::Identify(peer, UNSIGNED),
        Event::Disclose(peer, Disclosure::Proof, SESSION_SOCKET_ID),
        Event::Checkpoint(Phase::Ready),
        Event::Query(HOST),
        Event::DialSession(server(), SESSION_SOCKET_ID),
        Event::DialTransfer(download_ticket(), 1),
        Event::WriteToken(download_ticket(), 1),
        Event::Acquire(SESSION_SOCKET),
        Event::Acquire(Resource::Task(2)),
        Event::Reconnect,
    ];
    for (phase, resources, admitted) in CANCELLATION_PHASES {
        let mut trace = Recorder::default();
        begin_cancellation_attempt(&mut trace, EPOCH, phase);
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
            trace.emit(EPOCH, Event::Quit(SESSION_SOCKET_ID));
        }
        rejects(&trace, &policy, Event::Quit(SESSION_SOCKET_ID), CloseOrder);
        release(&mut trace, EPOCH, resources);
        let mut tardy = trace.clone();
        tardy.advance(CLOSE_LIMIT_MS);
        tardy.emit(EPOCH, Event::CloseRequested);
        tardy.advance(1);
        rejects(&tardy, &policy, Event::Closed, CloseDeadline);

        trace.emit(EPOCH, Event::Closed);
        assert_eq!(trace.check(&policy), Ok(()), "{phase:?}");
        rejects(&trace, &policy, Event::Closed, CloseOrder);
        rejects(&trace, &policy, Event::Quit(SESSION_SOCKET_ID), LateAction);
        for action in late_actions {
            rejects(&trace, &policy, action, LateAction);
        }
    }
}
