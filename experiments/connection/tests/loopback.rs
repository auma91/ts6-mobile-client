//! Coordinator only. Both sockets bind ephemeral IPv4 loopback ports.
#![forbid(unsafe_code)]

#[cfg(windows)]
#[path = "loopback/connect_live.rs"]
mod connect_live;
#[cfg(windows)]
#[allow(dead_code)]
#[path = "support/receipt.rs"]
mod receipt;

#[path = "support/resolver.rs"]
mod resolver;
mod support;
use resolver::*;
use std::{
    cell::Cell,
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    num::NonZeroU64,
    task::Poll,
    thread,
    time::{Duration, Instant},
};
use support::*;
use ts6_connection_probe::flow::{Cause, Config, Flow, FlowError, Stage};
use ts6_connection_probe::{AckConfig, Inputs, Probe};
use ts6_peer_proof::{ActiveSetup, DisposableClientEk, Error, OsDisposable, UdpClientEk};
use ts6_session::transport::{
    init1::udp::{LoopbackAuthorization, UdpIssuedResponse, UdpOpening},
    Attempt, Failure,
};

// The protocol clock is deterministic. Limit real waiting independently.
fn drive<T>(mut poll: impl FnMut() -> Poll<T>) -> T {
    let start = Instant::now();
    loop {
        if let Poll::Ready(output) = poll() {
            return output;
        }
        assert!(start.elapsed() < Duration::from_secs(3), "loopback stalled");
        thread::sleep(Duration::from_millis(1));
    }
}

fn receive(server: &UdpSocket) -> Poll<(Vec<u8>, SocketAddr)> {
    let mut bytes = [0; 600];
    match server.recv_from(&mut bytes) {
        Ok((len, source)) => Poll::Ready((bytes[..len].to_vec(), source)),
        Err(err) if err.kind() == ErrorKind::WouldBlock => Poll::Pending,
        Err(_) => panic!("fixture receive failed"),
    }
}

fn packet(server: &UdpSocket, peer: SocketAddr) -> Poll<Vec<u8>> {
    receive(server).map(|(bytes, source)| {
        assert_eq!(source, peer);
        bytes
    })
}

fn send(server: &UdpSocket, peer: SocketAddr, bytes: &[u8]) {
    assert!(peer.is_ipv4() && peer.ip().is_loopback());
    assert_eq!(
        server.send_to(bytes, peer).expect("fixture send"),
        bytes.len()
    );
}

#[test]
#[ignore = "coordinator only: opens IPv4 loopback sockets"]
fn flow_releases_bound_port_on_cancel_drop_and_timeout() {
    let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("loopback peer");
    let endpoint = server.local_addr().expect("fixture endpoint");
    let build = build();
    let pin = omega(PIN_SEED);
    let root = point(7);
    for epoch in 1..=3 {
        let attempt = Attempt {
            server: NonZeroU64::MIN,
            epoch: NonZeroU64::new(epoch).unwrap(),
        };
        let ms = Cell::new(0);
        let config = Config {
            endpoint,
            build: &build,
            inputs: Inputs {
                first_id: FIRST_ID,
                placeholder_key: KEY,
                placeholder_nonce: NONCE,
                pin: &pin,
                authorized_root: &root,
            },
            acks: AckConfig {
                first_ack_id: u16::MAX,
                client_id: 0x231,
            },
            approve: &|id, addr| ((id, addr) == (attempt, endpoint)).then_some(RANDOM),
            active: &|| {
                Some(ActiveSetup {
                    attempt,
                    endpoint,
                    unix_seconds: NOW,
                })
            },
        };
        let mut flow = Flow::new(config, attempt, Time(&ms), DEADLINE);
        for stage in [Stage::Resolve, Stage::Approve, Stage::Bind] {
            assert_eq!(flow.stage(), stage);
            assert!(flow.poll().is_pending());
        }
        let port = flow.opening_addr().expect("bound");
        match epoch {
            1 => flow.cancel(),
            2 => drop(flow),
            _ => {
                ms.set(DEADLINE);
                assert_eq!(
                    flow.poll(),
                    Poll::Ready(Err(FlowError {
                        stage: Stage::Opening,
                        cause: Cause::Transport(Failure::Timeout),
                    }))
                );
            }
        }
        assert!(UdpSocket::bind(port).is_ok(), "client socket still held");
    }
}

fn issue<'a>(
    server: &UdpSocket,
    attempt: Attempt,
    clock: Time<'a>,
    signing: bool,
) -> (UdpIssuedResponse<Time<'a>>, Option<DisposableClientEk>) {
    let addr = server.local_addr().expect("fixture endpoint");
    let mut resolver = preview(attempt, addr, clock);
    let approved = LoopbackAuthorization::for_build(&build())
        .begin(&mut resolver, attempt, addr, NOW as u32, RANDOM)
        .expect("loopback approval");
    let mut opening = UdpOpening::bind(approved).expect("loopback client");
    let peer = opening.local_addr().expect("original port");
    let cookie = cookie(RANDOM);
    let challenge = challenge();
    for (step, reply) in [(0, &cookie), (2, &challenge)] {
        let request = drive(|| {
            assert!(opening.poll(attempt, addr).is_pending());
            packet(server, peer)
        });
        assert!(request.starts_with(b"TS3INIT1\0\x65\0\0\x08"));
        assert_eq!(request[17], step);
        if step == 0 {
            assert!(request[22..26] == RANDOM);
        } else {
            assert!(request[18..] == cookie[12..]);
        }
        send(server, peer, reply);
    }
    let puzzle = drive(|| opening.poll(attempt, addr)).expect("challenge");
    let mut step4 = puzzle.into_step4();
    let (issued, key) = if signing {
        let mut owned = UdpClientEk::new(step4);
        let (issued, key) = drive(|| owned.poll(attempt, addr, 3)).expect("owned step 4");
        assert!(matches!(
            owned.poll(attempt, addr, 3),
            Poll::Ready(Err(Error::Init1(Failure::InvalidState)))
        ));
        (issued, Some(key))
    } else {
        (
            drive(|| step4.poll(attempt, addr, 3, &mut OsDisposable)).expect("step 4"),
            None,
        )
    };
    assert_eq!(issued.local_addr().expect("issued port"), peer);
    let request = drive(|| packet(server, peer));
    assert_eq!(request[17], 4);
    assert!(request[18..250] == challenge[12..]);
    assert!(request[314..].starts_with(b"clientinitiv alpha="));
    (issued, key)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Success,
    Acknowledged,
    Proof,
    CrossedProof,
    CancelProof,
    ExpireDuringProof,
    WrongPin,
    CancelPending,
    CancelHandoff,
    StaleHandoff,
    ExpireSocket,
    ExpireLicense,
    Overrun,
    CancelInspect,
    ChangeInspect,
    ExpireInspect,
}

#[test]
#[ignore = "coordinator only: opens IPv4 loopback sockets"]
fn issued_socket_to_scoped_candidate() {
    use Case::*;
    let cases = [
        Success,
        Acknowledged,
        Proof,
        CrossedProof,
        CancelProof,
        ExpireDuringProof,
        WrongPin,
        CancelPending,
        CancelHandoff,
        StaleHandoff,
        ExpireSocket,
        ExpireLicense,
        Overrun,
        CancelInspect,
        ChangeInspect,
        ExpireInspect,
    ];
    for (index, case) in cases.into_iter().enumerate() {
        let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("loopback server");
        server.set_nonblocking(true).expect("nonblocking");
        let endpoint = server.local_addr().expect("fixture endpoint");
        let attempt = Attempt {
            server: NonZeroU64::MIN,
            epoch: NonZeroU64::new(index as u64 + 1).expect("epoch"),
        };
        let ms = Cell::new(0);
        let signing = matches!(case, Proof | CrossedProof | CancelProof | ExpireDuringProof);
        let (issued, key) = issue(&server, attempt, Time(&ms), signing);
        let peer = issued.local_addr().expect("original port");
        let pin = omega(if case == WrongPin {
            PIN_SEED + 1
        } else {
            PIN_SEED
        });
        let root = point(7);
        let inputs = Inputs {
            first_id: FIRST_ID,
            placeholder_key: KEY,
            placeholder_nonce: NONCE,
            pin: &pin,
            authorized_root: &root,
        };
        let current = Cell::new(Some(attempt));
        let unix = Cell::new(NOW);
        let remaining = Cell::new(None::<u8>);
        let sample = || {
            if let Some(n) = remaining.get() {
                if n == 1 {
                    ms.set(DEADLINE);
                    return None;
                }
                remaining.set(Some(n - 1));
            }
            Some(ActiveSetup {
                attempt: current.get()?,
                endpoint,
                unix_seconds: unix.get(),
            })
        };
        let acknowledge =
            matches!(case, Acknowledged | WrongPin | CancelPending | ExpireSocket) || signing;
        // Exercise rollover both between fragments and on the final ACK.
        let (first_ack, next_ack) = if signing {
            (u16::MAX, 1)
        } else {
            (u16::MAX - 1, 0)
        };
        let mut probe = if acknowledge {
            Probe::with_acks(
                issued,
                inputs,
                AckConfig {
                    first_ack_id: first_ack,
                    client_id: 0x231,
                },
                sample,
            )
        } else {
            Probe::new(issued, inputs, sample)
        }
        .expect("bind receiver");

        let [first, last] = frames();
        send(&server, peer, &first);
        if acknowledge {
            let mut receive_ack = || {
                drive(|| {
                    assert!(probe.poll().is_pending());
                    packet(&server, peer)
                })
            };
            let ack = receive_ack();
            assert!(valid_ack(&ack, first_ack, FIRST_ID));
            // Simulate loss of the first ACK. A retry must not use another ID.
            send(&server, peer, &first);
            assert_eq!(receive_ack(), ack);
        } else {
            assert!(probe.poll().is_pending());
        }
        if case == CancelPending {
            current.set(None);
        }
        send(&server, peer, &last);
        let result = drive(|| probe.poll());
        if acknowledge && case != CancelPending {
            let ack = drive(|| packet(&server, peer));
            assert!(valid_ack(&ack, first_ack.wrapping_add(1), 0));
        } else {
            assert!(packet(&server, peer).is_pending());
        }
        assert!(matches!(
            probe.poll(),
            Poll::Ready(Err(Error::Init1(Failure::InvalidState)))
        ));
        if case == WrongPin {
            assert_eq!(result.err(), Some(Error::PinMismatch));
            continue;
        }
        if case == CancelPending {
            assert_eq!(result.err(), Some(Error::SetupExpiredOrChanged));
            continue;
        }
        let handoff = result.expect("candidate");
        if acknowledge {
            let next = handoff.opening_positions().expect("acknowledged opening");
            let command = next.inbound_command;
            let ack = next.outbound_ack;
            assert_eq!((command.generation, command.packet_id), (1, 1));
            assert_eq!((ack.generation, ack.packet_id), (1, next_ack));
        } else {
            assert!(handoff.opening_positions().is_none());
        }
        if let Some(key) = key {
            let expected = match case {
                ExpireDuringProof => {
                    remaining.set(Some(4));
                    Err(Error::Init1(Failure::Timeout))
                }
                CancelProof => {
                    current.set(None);
                    Err(Error::SetupExpiredOrChanged)
                }
                CrossedProof => Err(Error::Init1(Failure::InvalidState)),
                Proof => Ok(()),
                _ => unreachable!(),
            };
            // Same logical labels deliberately reused here to test key binding.
            let key = if case == CrossedProof {
                issue(&server, attempt, Time(&ms), true)
                    .1
                    .expect("other key")
            } else {
                key
            };
            assert_eq!(handoff.inspect_proof(key), expected);
            assert!(packet(&server, peer).is_pending());
            continue;
        }
        match case {
            CancelHandoff => current.set(None),
            StaleHandoff => current.set(Some(Attempt {
                epoch: attempt.epoch.saturating_add(1),
                ..attempt
            })),
            ExpireSocket => ms.set(DEADLINE),
            ExpireLicense => unix.set(NOW + 50),
            _ => {}
        }
        let mut called = false;
        let outcome = handoff.with_material(|material| {
            called = true;
            assert!(material.ephemeral_public().iter().any(|&b| b != 0));
            assert!(material.session_iv().iter().any(|&b| b != 0));
            match case {
                Overrun => ms.set(DEADLINE),
                CancelInspect => current.set(None),
                ChangeInspect => current.set(Some(Attempt {
                    epoch: attempt.epoch.saturating_add(1),
                    ..attempt
                })),
                ExpireInspect => unix.set(NOW + 50),
                _ => {}
            }
        });
        assert_eq!(
            called,
            matches!(
                case,
                Success | Acknowledged | Overrun | CancelInspect | ChangeInspect | ExpireInspect
            )
        );
        let expected = match case {
            Success | Acknowledged => Ok(()),
            CancelHandoff | CancelInspect => Err(Error::SetupExpiredOrChanged),
            StaleHandoff | ChangeInspect => Err(Error::Init1(Failure::Stale)),
            ExpireSocket | Overrun => Err(Error::Init1(Failure::Timeout)),
            ExpireLicense | ExpireInspect => Err(Error::InvalidWindow),
            _ => unreachable!(),
        };
        assert_eq!(outcome, expected);
    }
}
