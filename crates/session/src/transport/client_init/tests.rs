use super::*;
use crate::transport::init1::MobileOs;
use std::cell::{Cell, RefCell};
use std::num::NonZeroU64;

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn setup() -> (Authentication, SetupBinding) {
    setup_for(loopback().unwrap())
}

fn loopback() -> Option<SocketAddr> {
    Some(([127, 0, 0, 1], 9987).into())
}

fn setup_for(endpoint: SocketAddr) -> (Authentication, SetupBinding) {
    let context = Context::new(id(1), id(2), id(3));
    let token = SetupToken::allocate().unwrap();
    (
        Authentication {
            context,
            token,
            handle: id(4),
        },
        VerifiedPeer {
            context,
            endpoint,
            token,
            fingerprint: PeerFingerprint::new([5; 32]),
            client_init_taken: false,
        }
        .take_client_init_binding()
        .unwrap(),
    )
}

fn sample(auth: &Authentication, endpoint: SocketAddr) -> LiveSetup {
    LiveSetup {
        context: auth.context(),
        token: auth.token(),
        fingerprint: PeerFingerprint::new([5; 32]),
        endpoint,
    }
}

fn build() -> ClientBuild<'static> {
    ClientBuild::loopback_fixture(MobileOs::Android, "Test 0.0", &[1; 64], 7).unwrap()
}

fn input(nickname: &str) -> ClientInput<'_> {
    ClientInput {
        nickname,
        output_hardware: false,
        default_channel: "",
        server_password: None,
        metadata: "",
        key_offset: 0,
        phonetic_nickname: "",
    }
}

const PASSWORD_FIXTURE: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQ=";

#[test]
fn ordinary_build_never_discloses_a_foreign_platform_even_on_loopback() {
    for (platform, matches_host) in [
        (ClientPlatform::Windows, cfg!(target_os = "windows")),
        (ClientPlatform::Android, cfg!(target_os = "android")),
        (ClientPlatform::Ios, cfg!(target_os = "ios")),
    ] {
        if matches_host {
            continue;
        }
        let build = ClientBuild::new(platform, "Test 0.0", &[1; 64], 7).unwrap();
        for remote in [
            loopback().unwrap(),
            ([192, 0, 2, 1], 9987).into(),
            ([0x2001, 0xdb8, 0, 0, 0, 0, 0, 1], 9987).into(),
        ] {
            let (authentication, binding) = setup_for(remote);
            assert_eq!(
                encode(
                    &authentication,
                    (binding, || Some(sample(&authentication, remote))),
                    &build,
                    "fixture-hwid",
                    |_, _, _| panic!("mismatch reached policy"),
                    |_| panic!("mismatch requested input"),
                    |_| panic!("mismatch exposed a command"),
                ),
                Err(Error::Unauthorized)
            );
        }
    }
}

#[test]
fn fixture_cannot_be_used_on_a_verified_remote_route() {
    let peer = ([192, 0, 2, 1], 9987).into();
    let (authentication, binding) = setup_for(peer);
    assert_eq!(
        encode(
            &authentication,
            (binding, || Some(sample(&authentication, peer))),
            &build(),
            "fixture-hwid",
            |_, _, _| panic!("fixture reached remote policy"),
            |_| panic!("fixture requested input"),
            |_| panic!("fixture emitted a remote command"),
        ),
        Err(Error::Unauthorized)
    );
}

#[test]
fn same_address_trust_changes_prevent_command_disclosure() {
    for change in ["pin", "token", "context"] {
        for at_last_sample in [false, true] {
            let (authentication, binding) = setup();
            let initial = sample(&authentication, loopback().unwrap());
            let mut replacement = initial;
            match change {
                "pin" => replacement.fingerprint = PeerFingerprint::new([6; 32]),
                "token" => replacement.token = SetupToken::allocate().unwrap(),
                _ => replacement.context = Context::new(id(1), id(2), id(8)),
            }
            let current = Cell::new(initial);
            let reads = Cell::new(0);
            let result = encode(
                &authentication,
                (binding, || {
                    reads.set(reads.get() + 1);
                    if at_last_sample && reads.get() == 4 {
                        current.set(replacement);
                    }
                    Some(current.get())
                }),
                &build(),
                "fixture-hwid",
                |_, _, _| true,
                |_| {
                    if !at_last_sample {
                        current.set(replacement);
                    }
                    Ok(input("fixture"))
                },
                |_| panic!("released command after setup changed"),
            );
            assert_eq!(result, Err(Error::StaleSetup));
            assert_eq!(reads.get(), if at_last_sample { 4 } else { 3 });
        }
    }
}

#[test]
fn route_loss_or_change_blocks_the_next_disclosure() {
    let wrong_port = Some(([127, 0, 0, 1], 9988).into());
    let remote = Some(([192, 0, 2, 1], 9987).into());
    for changed in [None, wrong_port, remote] {
        for stage in ["before policy", "during policy", "during input"] {
            let (authentication, binding) = setup();
            let live = Cell::new(if stage == "before policy" {
                changed
            } else {
                loopback()
            });
            let calls = Cell::new(0);
            let result = encode(
                &authentication,
                (binding, || {
                    live.get().map(|peer| sample(&authentication, peer))
                }),
                &build(),
                "fixture-hwid",
                |setup, _, _| {
                    assert!(setup.matches_endpoint(live.get().unwrap()));
                    calls.set(1);
                    if stage == "during policy" {
                        live.set(changed);
                    }
                    true
                },
                |_| {
                    calls.set(2);
                    live.set(changed);
                    Ok(input("test"))
                },
                |_| panic!("stale route received the command"),
            );
            assert_eq!(result, Err(Error::StaleSetup));
            assert_eq!(
                calls.get(),
                match stage {
                    "before policy" => 0,
                    "during policy" => 1,
                    _ => 2,
                }
            );
        }
    }
}

#[test]
#[cfg(target_os = "windows")]
fn windows_descriptor_uses_the_explicit_build_and_still_requires_a_matching_pin() {
    let build = ClientBuild::new(ClientPlatform::Windows, "Test 0.0", &[1; 64], 7).unwrap();
    for pin in [PeerFingerprint::new([6; 32]), PeerFingerprint::new([5; 32])] {
        let peer = ([192, 0, 2, 1], 9987).into();
        let (authentication, binding) = setup_for(peer);
        let matches_pin = binding.fingerprint() == pin;
        let result = encode(
            &authentication,
            (binding, || Some(sample(&authentication, peer))),
            &build,
            "fixture-hwid",
            |setup, candidate, _| {
                assert!(std::ptr::eq(candidate, &build));
                setup.fingerprint() == pin
            },
            |_| {
                assert!(matches_pin);
                Ok(input("test"))
            },
            |command| {
                assert!(matches_pin);
                assert!(command.contains(r" client_version=Test\s0.0 client_platform=Windows "));
                assert!(
                    command.contains(&format!(" client_version_sign={}AQ== ", "AQEB".repeat(21)))
                );
            },
        );
        assert_eq!(result, matches_pin.then_some(()).ok_or(Error::Unauthorized));
    }
}

#[test]
fn emits_the_exact_ordered_command_after_authorization() {
    let (authentication, binding) = setup();
    let build =
        ClientBuild::loopback_fixture(MobileOs::Android, r"Fixture /a", &[255; 64], 7).unwrap();
    let events = RefCell::new(Vec::new());
    let hardware_id = r"test/app|slot \1";
    encode(
        &authentication,
        (binding, || loopback().map(|peer| sample(&authentication, peer))),
        &build,
        hardware_id,
        |evidence, candidate, hwid| {
            events.borrow_mut().push("authorize");
            assert_eq!(evidence.context(), authentication.context());
            assert!(evidence.matches(authentication.token()));
            assert!(evidence.fingerprint() == PeerFingerprint::new([5; 32]));
            assert!(std::ptr::eq(candidate, &build));
            assert_eq!(hwid, hardware_id);
            true
        },
        |binding| {
            events.borrow_mut().push("provide");
            assert!(std::ptr::eq(binding, &authentication));
            Ok(ClientInput {
                nickname: r"雪 a|b/c\z=ok",
                output_hardware: true,
                default_channel: "Room / Stage",
                server_password: Some(TransformedServerPassword::from_wire(PASSWORD_FIXTURE)?),
                metadata: r"tag\p",
                key_offset: u64::MAX,
                phonetic_nickname: "two words",
            })
        },
        |command| {
            events.borrow_mut().push("consume");
            let slashes = r"\/".repeat(85);
            assert_eq!(
                command,
                format!(
                    concat!(
                        r"clientinit client_nickname=雪\sa\pb\/c\\z=ok ",
                        r"client_version=Fixture\s\/a client_platform=Android ",
                        r"client_input_hardware=0 client_output_hardware=1 ",
                        r"client_default_channel=Room\s\/\sStage client_default_channel_password= ",
                        r"client_server_password={} client_meta_data=tag\\p ",
                        r"client_version_sign={}w== client_key_offset=18446744073709551615 ",
                        r"client_nickname_phonetic=two\swords client_default_token= hwid=test\/app\pslot\s\\1"
                    ),
                    PASSWORD_FIXTURE, slashes
                )
            );
        },
    )
    .unwrap();
    assert_eq!(*events.borrow(), ["authorize", "provide", "consume"]);
}

#[test]
fn emits_empty_optional_fields_and_inactive_audio_for_ios() {
    let (authentication, binding) = setup();
    let build = ClientBuild::loopback_fixture(MobileOs::Ios, "Fixture", &[1; 64], 1).unwrap();
    let observed = Cell::new(false);
    encode(
        &authentication,
        (binding, || loopback().map(|peer| sample(&authentication, peer))),
        &build,
        "ios-test",
        |_, _, _| true,
        |_| Ok(input("test")),
        |command| {
            observed.set(true);
            let signature = "AQEB".repeat(21);
            assert_eq!(
                command,
                format!(
                    concat!(
                        "clientinit client_nickname=test client_version=Fixture client_platform=iOS ",
                        "client_input_hardware=0 client_output_hardware=0 client_default_channel= ",
                        "client_default_channel_password= client_server_password= client_meta_data= ",
                        "client_version_sign={}AQ== client_key_offset=0 ",
                        "client_nickname_phonetic= client_default_token= hwid=ios-test"
                    ),
                    signature
                )
            );
        },
    )
    .unwrap();
    assert!(observed.get());
}

fn reject_setup(authentication: &Authentication, binding: SetupBinding) {
    assert_eq!(
        encode(
            authentication,
            (binding, || panic!("stale setup sampled")),
            &build(),
            "fixture-hwid",
            |_, _, _| panic!("stale setup reached authorization"),
            |_| panic!("stale setup requested credential-derived input"),
            |_| panic!("stale setup emitted a command"),
        ),
        Err(Error::StaleSetup)
    );
}

#[test]
fn rejects_old_or_mismatched_setup_before_disclosure() {
    let (authentication, mut binding) = setup();
    let (_, another_binding) = setup();
    assert_eq!(authentication.context(), another_binding.context());
    reject_setup(&authentication, another_binding);

    binding.context = Context::new(id(1), id(2), id(8));
    assert!(binding.matches(authentication.token()));
    reject_setup(&authentication, binding);
}

#[test]
fn policy_denial_requests_no_input_and_emits_nothing() {
    let (authentication, binding) = setup();
    let called = Cell::new(false);
    assert_eq!(
        encode(
            &authentication,
            (binding, || loopback()
                .map(|peer| sample(&authentication, peer))),
            &build(),
            "fixture-hwid",
            |_, _, _| {
                called.set(true);
                false
            },
            |_| panic!("denied setup requested credential-derived input"),
            |_| panic!("denied setup emitted a command"),
        ),
        Err(Error::Unauthorized)
    );
    assert!(called.get());
}

#[test]
fn rejects_invalid_hardware_id_before_requesting_identity_input() {
    for (hardware_id, expected) in [
        ("", Error::InvalidInput),
        ("demo\r\nquit", Error::InvalidInput),
        (&"x".repeat(257), Error::Limit),
    ] {
        let (authentication, binding) = setup();
        assert_eq!(
            encode(
                &authentication,
                (binding, || loopback()
                    .map(|peer| sample(&authentication, peer))),
                &build(),
                hardware_id,
                |_, _, _| panic!("invalid hardware ID reached policy"),
                |_| panic!("invalid hardware ID requested identity input"),
                |_| panic!("invalid hardware ID emitted a command"),
            ),
            Err(expected)
        );
    }
}

#[test]
fn rejects_invalid_input_and_size_without_exposing_a_partial_command() {
    let long_name = "é".repeat(129);
    let long_metadata = "/".repeat(1025);
    let expanded = "/".repeat(1024);
    let expanded_field = "/".repeat(256);
    let expanded_build =
        ClientBuild::loopback_fixture(MobileOs::Android, &expanded_field, &[255; 64], 7).unwrap();

    for (data, expected) in [
        (input(" \t "), Error::InvalidInput),
        (input("two\0names"), Error::InvalidInput),
        (input("line\ncommand"), Error::InvalidInput),
        (input(&long_name), Error::Limit),
        (
            ClientInput {
                metadata: &long_metadata,
                ..input("name")
            },
            Error::Limit,
        ),
        (
            ClientInput {
                default_channel: &expanded_field,
                phonetic_nickname: &expanded_field,
                metadata: &expanded,
                ..input(&expanded_field)
            },
            Error::Limit,
        ),
    ] {
        let (authentication, binding) = setup();
        assert_eq!(
            encode(
                &authentication,
                (binding, || loopback()
                    .map(|peer| sample(&authentication, peer))),
                &expanded_build,
                &expanded_field,
                |_, _, _| true,
                |_| Ok(data),
                |_| panic!("invalid input emitted a command"),
            ),
            Err(expected)
        );
    }
}

#[test]
fn only_accepts_the_transformed_wire_password_shape() {
    assert!(TransformedServerPassword::from_wire(PASSWORD_FIXTURE).is_ok());
    for value in [
        "",
        "password",
        "AQIDBAUGBwgJCgsMDQ4PEBESExR=",
        "AQIDBAUGBwgJ|gsMDQ4PEBESExQ=",
        "AQIDBAUGBwgJCgsMDQ4PEBESExQ\n",
        "AQIDBAUGBwgJCgsMDQ4PEBESExQ",
    ] {
        assert!(matches!(
            TransformedServerPassword::from_wire(value),
            Err(Error::InvalidInput)
        ));
    }
}

#[test]
fn input_provider_failure_exposes_no_command() {
    let (authentication, binding) = setup();
    assert_eq!(
        encode(
            &authentication,
            (binding, || loopback()
                .map(|peer| sample(&authentication, peer))),
            &build(),
            "fixture-hwid",
            |_, _, _| true,
            |_| Err(Error::InputUnavailable),
            |_| panic!("missing input emitted a command"),
        ),
        Err(Error::InputUnavailable)
    );
}
