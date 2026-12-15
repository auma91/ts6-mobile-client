use super::*;
use crate::tests::support::{challenge, cookie, frames_with, omega, point, NOW, PIN_SEED};
use sha2::{Digest, Sha256};
use std::{cell::Cell, num::NonZeroU64, time::Duration};

const ATTEMPT: Attempt = Attempt {
    server: NonZeroU64::MIN,
    epoch: NonZeroU64::MIN,
};

fn fixture(port: u16) -> Profile {
    fn hex(bytes: &[u8]) -> String {
        use std::fmt::Write;
        bytes.iter().fold(String::new(), |mut s, b| {
            write!(&mut s, "{b:02x}").unwrap();
            s
        })
    }
    let manifest = format!(
        "ts6-profile-v2\nendpoint=127.0.0.1:{port}\nos=Windows\nversion=Synthetic probe\nrevision=81\nsignature={}\npin={}\nauthorized_root={}\nidentity_level=1\n",
        "2a".repeat(64), hex(&omega(PIN_SEED)), hex(&point(7)));
    // Test-only receipt for the ephemeral local port. No external inputs.
    Profile::parse(
        manifest.as_bytes(),
        &Sha256::digest(manifest.as_bytes()).into(),
    )
    .unwrap()
}

#[test]
fn route_drift_invalid_tail_and_withdrawal_prevent_binding() {
    let profile = fixture(12345);
    for bad in [
        "12344\n1 127.0.0.1\n.\n",
        "12345\n1 127.0.0.2\n1 127.0.0.1\n.\n",
        "12345\n1 127.0.0.1\n1 224.0.0.1\n.\n",
    ] {
        assert_eq!(
            run(
                &profile,
                bad.as_bytes(),
                ATTEMPT,
                &|_, _| panic!(),
                &mut |_| panic!()
            ),
            Stop::Route
        );
    }
    let consent = Cell::new(true);
    assert_eq!(
        run(
            &profile,
            b"12345\n1 127.0.0.1\n.\n",
            ATTEMPT,
            &|_, _| consent.get(),
            &mut |stage| if stage == Stage::Bind {
                consent.set(false)
            }
        ),
        Stop::Configuration(direct::Error::Cancelled)
    );
}

#[test]
#[ignore = "coordinator only, opens IPv4 loopback sockets"]
fn same_port_through_opening_and_separately_approved_receipt() {
    for mode in [
        Mode::Opening,
        Mode::Denied,
        Mode::ExpireBeforeSend,
        Mode::WithdrawReceipt,
        Mode::Tamper,
        Mode::Exchange,
    ] {
        exercise(mode);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Opening,
    Denied,
    ExpireBeforeSend,
    WithdrawReceipt,
    Tamper,
    Exchange,
}

fn exercise(mode: Mode) {
    let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let addr = server.local_addr().unwrap();
    let profile = fixture(addr.port());
    let batch = format!("{}\n1 127.0.0.1\n.\n", addr.port());
    let peer = std::thread::spawn(move || {
        let mut buf = [0; 1024];
        let (len, from) = server.recv_from(&mut buf).unwrap();
        assert!(from.ip().is_loopback());
        assert_eq!(len, 34);
        assert_eq!(&buf[13..17], &81u32.to_be_bytes());
        assert_eq!(buf[17], 0);
        let answer = cookie(buf[22..26].try_into().unwrap());
        server.send_to(&answer, from).unwrap();
        let mut issued = Vec::new();
        for step in [2, 4] {
            let (len, source) = server.recv_from(&mut buf).unwrap();
            assert_eq!(source, from);
            assert!(len > 17);
            assert_eq!(buf[17], step);
            if step == 2 {
                server.send_to(&challenge(), from).unwrap();
            } else {
                issued.extend_from_slice(&buf[..len]);
                assert!(buf[314..len].starts_with(b"clientinitiv alpha="));
            }
        }
        for (id, frame) in frames_with(0, br"c:\windows\syste", br"m\firewall32.cpl")
            .iter()
            .enumerate()
        {
            server.send_to(frame, from).unwrap();
            assert_eq!(server.recv_from(&mut buf).unwrap(), (15, from));
            assert_eq!(&buf[8..13], &[0, id as u8, 0, 0, 6]);
        }
        if matches!(mode, Mode::Exchange | Mode::Tamper | Mode::WithdrawReceipt) {
            let (len, source) = server.recv_from(&mut buf).expect("missing proof");
            assert_eq!(source, from);
            let mut ack = crate::tests::receipt::receipt(
                &issued,
                &buf[..len],
                br"c:\windows\syste",
                br"m\firewall32.cpl",
            );
            if mode == Mode::Tamper {
                ack[0] ^= 1;
            }
            server.send_to(&ack, from).unwrap();
        }
        server
            .set_read_timeout(Some(Duration::from_millis(150)))
            .unwrap();
        assert!(
            matches!(server.recv_from(&mut buf), Err(err) if matches!(err.kind(),std::io::ErrorKind::WouldBlock|std::io::ErrorKind::TimedOut))
        );
        from
    });
    let mut stages = vec![];
    let consent = Cell::new(true);
    let confirming = Cell::new(false);
    let samples = Cell::new(0);
    let approvals = Cell::new(0);
    let final_approval = Cell::new(false);
    let result = open(
        &profile,
        batch.as_bytes(),
        ATTEMPT,
        &|id, route| {
            let allowed = id == ATTEMPT && route == addr && consent.get();
            if confirming.get() {
                approvals.set(approvals.get() + 1);
                if final_approval.replace(false) && mode == Mode::WithdrawReceipt {
                    // The callback approves but simultaneously invalidates the owner.
                    consent.set(false);
                }
            }
            allowed
        },
        &mut |stage| {
            stages.push(stage);
            confirming.set(stage == Stage::ConfirmKey);
            if stage == Stage::ConfirmKey && mode == Mode::Denied {
                consent.set(false);
            }
        },
        &|| {
            if confirming.get() {
                samples.set(samples.get() + 1);
                // Each I/O check calls approval then samples the active owner.
                // The material check immediately before final approval only
                // samples the owner, so it sees one call since the last sample.
                final_approval.set(approvals.replace(0) == 1);
                // Exactly one whole sample per boundary: before and after
                // the empty read, then immediately before the proof write.
                if mode == Mode::ExpireBeforeSend && samples.get() >= 3 {
                    return Some(NOW + 50);
                }
            }
            Some(NOW)
        },
        mode != Mode::Opening,
    );
    let client = peer.join().unwrap();
    if mode != Mode::Opening {
        assert_eq!(stages.pop(), Some(Stage::ConfirmKey));
    }
    match mode {
        Mode::Opening | Mode::Exchange => assert_eq!(result, Ok(())),
        Mode::Denied => assert_eq!(
            result,
            Err(Stop::Setup(FlowError {
                stage: Stage::ConfirmKey,
                cause: super::super::Cause::ApprovalDenied
            }))
        ),
        Mode::ExpireBeforeSend => {
            assert_eq!(samples.get(), 3);
            assert_eq!(
                result,
                Err(Stop::Setup(FlowError {
                    stage: Stage::ConfirmKey,
                    cause: super::super::Cause::Proof(ts6_peer_proof::Error::InvalidWindow)
                }))
            );
        }
        Mode::WithdrawReceipt => {
            assert!(!consent.get());
            assert_eq!(
                result,
                Err(Stop::Setup(FlowError {
                    stage: Stage::ConfirmKey,
                    cause: super::super::Cause::Proof(ts6_peer_proof::Error::SetupExpiredOrChanged)
                }))
            );
        }
        Mode::Tamper => assert_eq!(
            result,
            Err(Stop::Setup(FlowError {
                stage: Stage::ConfirmKey,
                cause: super::super::Cause::Transport(ts6_session::transport::Failure::Protocol)
            }))
        ),
    }
    assert_eq!(
        stages,
        [
            Stage::Resolve,
            Stage::Approve,
            Stage::Bind,
            Stage::Opening,
            Stage::Step4,
            Stage::IdentityLevel,
            Stage::Agreement,
            Stage::InspectProof
        ]
    );
    assert!(UdpSocket::bind(client).is_ok());
}
