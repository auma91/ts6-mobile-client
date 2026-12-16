use super::*;
use crate::tests::support::{omega, point, PIN_SEED};
use std::sync::LazyLock;
use std::{cell::Cell, net::SocketAddrV6, num::NonZeroU64};
use ts6_session::transport::init1::ClientPlatform;

const ATTEMPT: Attempt = Attempt {
    server: NonZeroU64::MIN,
    epoch: NonZeroU64::MIN,
};
const NOW: u64 = 1_800_000_000;
static PIN: LazyLock<Vec<u8>> = LazyLock::new(|| omega(PIN_SEED));
static ROOT: LazyLock<[u8; 32]> = LazyLock::new(|| point(5));

#[derive(Clone, Copy)]
struct Time<'a>(&'a Cell<u64>);

impl Clock for Time<'_> {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

fn remote() -> SocketAddr {
    ([192, 0, 2, 1], 43210).into()
}

fn sample() -> ActiveSetup {
    ActiveSetup {
        attempt: ATTEMPT,
        endpoint: remote(),
        unix_seconds: NOW,
    }
}

fn build() -> ClientBuild<'static> {
    ClientBuild::new(ClientPlatform::Windows, "Synthetic", &[7; 64], 81).unwrap()
}

fn config<'a>(build: &'a ClientBuild<'a>) -> Config<'a> {
    Config {
        build: Some(build),
        trust: Some(Trust {
            pin: PIN.as_slice(),
            authorized_root: &ROOT,
        }),
        active: &|| Some(sample()),
        authorize_build: &|_| true,
        approve: &|attempt, address| attempt == ATTEMPT && address == remote(),
        entropy: &|| Some([1, 2, 3, 4]),
    }
}

fn preview(ms: &Cell<u64>) -> Direct<Time<'_>> {
    Direct::preview(ATTEMPT, remote(), Time(ms), 10).unwrap()
}

#[test]
fn absolute_cutoff_rejects_late_preview_and_expiry_during_approval() {
    let ms = Cell::new(1_234);
    let preview = |deadline| Direct::preview_until(ATTEMPT, remote(), Time(&ms), deadline);
    for expired in [0, 1_233, 1_234] {
        assert_eq!(preview(expired).err(), Some(Failure::Timeout));
    }
    let build = build();
    let result = preview(1_235).unwrap().begin(Config {
        approve: &|_, _| {
            ms.set(1_235);
            true
        },
        entropy: &|| panic!("expired during approval"),
        ..config(&build)
    });
    assert_eq!(result.err(), Some(Error::Transport(Failure::Timeout)));
}

#[test]
fn absolute_cutoff_survives_numeric_resolution_and_codec_handoff() {
    use crate::tests::support::{build, challenge, cookie, RANDOM};

    let ms = Cell::new(5_000);
    let endpoint = ([127, 0, 0, 1], 43210).into();
    let preview = Direct::preview_until(ATTEMPT, endpoint, Time(&ms), 5_010).unwrap();
    let fixture = build();
    ms.set(5_009);
    let mut opening = preview
        .begin(Config {
            active: &|| {
                Some(ActiveSetup {
                    endpoint,
                    ..sample()
                })
            },
            approve: &|id, addr| (id, addr) == (ATTEMPT, endpoint),
            entropy: &|| Some(RANDOM),
            ..config(&fixture)
        })
        .unwrap();
    opening.outbound().unwrap().unwrap();
    opening.receive(ATTEMPT, endpoint, &cookie(RANDOM)).unwrap();
    opening.outbound().unwrap().unwrap();
    let received = opening
        .receive(ATTEMPT, endpoint, &challenge())
        .unwrap()
        .unwrap();
    assert_eq!(received.deadline_ms, 5_010);
}

#[test]
fn canonical_preview_preserves_explicit_port_and_rejects_unsafe_routes() {
    let ms = Cell::new(0);
    let check = |addr| Direct::preview(ATTEMPT, addr, Time(&ms), 10).map(|d| d.endpoint());
    assert_eq!(
        check("[::ffff:192.0.2.1]:43210".parse().unwrap()),
        Ok(remote())
    );
    let ip = "2001:db8::1".parse().unwrap();
    for addr in [
        "192.0.2.1:0".parse().unwrap(),
        "[::ffff:0.0.0.0]:1".parse().unwrap(),
        "[::ffff:224.0.0.1]:1".parse().unwrap(),
        "[fe80::1]:1".parse().unwrap(),
        "255.255.255.255:1".parse().unwrap(),
        SocketAddrV6::new(ip, 1, 0, 2).into(),
        SocketAddrV6::new(ip, 1, 2, 0).into(),
    ] {
        assert_eq!(check(addr), Err(Failure::Endpoint));
    }
}

fn rejected(config: Config<'_>) -> Error {
    preview(&Cell::new(0)).begin(config).err().expect("denied")
}

#[test]
fn evidence_and_consent_are_required_before_entropy() {
    let build = build();
    let base = || Config {
        entropy: &|| panic!("premature entropy request"),
        ..config(&build)
    };
    let mut missing = base();
    missing.build = None;
    assert_eq!(rejected(missing), Error::MissingBuild);

    let mut denied = base();
    denied.authorize_build = &|_| false;
    assert_eq!(rejected(denied), Error::BuildDenied);

    let mut declined = base();
    declined.approve = &|_, _| false;
    assert_eq!(rejected(declined), Error::ApprovalDenied);

    let mut absent = base();
    absent.trust = None;
    assert_eq!(rejected(absent), Error::TrustConfiguration);
    for (pin, root) in [
        (&[][..], [1; 32]),
        (&[0; 77], [1; 32]),
        (&[1; 80], [1; 32]),
        (&[1; 77], *ROOT),
        (PIN.as_slice(), [0; 32]),
        (PIN.as_slice(), [0xff; 32]),
    ] {
        let mut invalid = base();
        invalid.approve = &|_, _| panic!("invalid key reached approval");
        invalid.trust = Some(Trust {
            pin,
            authorized_root: &root,
        });
        assert_eq!(rejected(invalid), Error::TrustConfiguration);
    }
}

#[test]
fn withdrawal_during_build_check_stops_before_approval() {
    let build = build();
    let cancelled = Cell::new(false);
    let result = rejected(Config {
        active: &|| (!cancelled.get()).then(sample),
        authorize_build: &|_| {
            cancelled.set(true);
            false
        },
        approve: &|_, _| panic!("cancelled"),
        ..config(&build)
    });
    assert_eq!(result, Error::Cancelled);
}

#[test]
fn changed_attempt_during_approval_stops_before_entropy() {
    let build = build();
    let epoch = Cell::new(ATTEMPT.epoch);
    let result = rejected(Config {
        active: &|| {
            let mut current = sample();
            current.attempt.epoch = epoch.get();
            Some(current)
        },
        approve: &|_, _| {
            epoch.set(ATTEMPT.epoch.saturating_add(1));
            true
        },
        entropy: &|| panic!("stale"),
        ..config(&build)
    });
    assert_eq!(result, Error::Transport(Failure::Stale));
}

#[test]
fn recheck_endpoint_and_deadline_even_if_entropy_fails() {
    let build = build();
    let ms = Cell::new(0);
    let endpoint = Cell::new(remote());
    let check = |draw: &dyn Fn() -> Option<[u8; 4]>| {
        preview(&ms)
            .begin(Config {
                active: &|| {
                    Some(ActiveSetup {
                        endpoint: endpoint.get(),
                        ..sample()
                    })
                },
                entropy: draw,
                ..config(&build)
            })
            .err()
    };
    assert_eq!(check(&|| None), Some(Error::EntropyUnavailable));
    let changed = check(&|| {
        endpoint.set(([192, 0, 2, 1], 43211).into());
        None
    });
    assert_eq!(changed, Some(Error::Transport(Failure::Endpoint)));
    endpoint.set(remote());
    let expired = check(&|| {
        ms.set(10);
        None
    });
    assert_eq!(expired, Some(Error::Transport(Failure::Timeout)));
}

#[test]
fn fixture_cannot_open_a_remote_route() {
    let fixture =
        ClientBuild::loopback_fixture(ClientPlatform::Android, "Test", &[7; 64], 81).unwrap();
    assert_eq!(
        preview(&Cell::new(0)).begin(config(&fixture)).err(),
        Some(Error::BuildDenied)
    );
}

#[test]
fn synthetic_windows_descriptor_requires_matching_host_and_keeps_preview_deadline() {
    let ms = Cell::new(0);
    let direct = preview(&ms);
    let build = build();
    ms.set(8);
    let result = direct.begin(Config {
        authorize_build: &|current| std::ptr::eq(current, &build),
        active: &|| {
            Some(ActiveSetup {
                unix_seconds: NOW + ms.get(),
                ..sample()
            })
        },
        entropy: &|| {
            ms.set(9);
            Some([1, 2, 3, 4])
        },
        ..config(&build)
    });
    if !cfg!(target_os = "windows") {
        assert_eq!(result.err(), Some(Error::BuildDenied));
        return;
    }
    let mut opening = result.unwrap();
    let (endpoint, hello) = opening.outbound().unwrap().unwrap();
    assert_eq!(endpoint, remote());
    assert_eq!(&hello[..18], b"TS3INIT1\0\x65\0\0\x08\0\0\0\x51\0");
    assert_eq!(&hello[18..22], &(NOW as u32 + 9).to_be_bytes());
    assert_eq!(&hello[22..], &[1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0]);
    ms.set(10);
    assert_eq!(opening.outbound(), Err(Failure::Timeout));
}
