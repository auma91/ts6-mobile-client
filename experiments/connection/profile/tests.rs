use super::*;
use crate::tests::support::point;

// Public P-256 and Edwards base points. Fixed SHA-256 computed independently
// over this synthetic fixture, including its final LF.
const PIN: &str = concat!(
    "304b030207000201200220",
    "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
    "0220",
    "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"
);
const APPROVED: [u8; 32] = [
    112, 125, 4, 59, 165, 27, 195, 46, 73, 151, 27, 172, 59, 76, 143, 98, 13, 51, 168, 171, 46, 70,
    94, 169, 61, 5, 252, 165, 205, 233, 214, 206,
];
const DESTINATION: &str = "192.0.2.40:9987";

fn manifest() -> String {
    format!(
        "ts6-profile-v1\nendpoint=192.0.2.40:9987\nos=Windows\n\
         version=Synthetic probe\nrevision=81\nsignature={}\npin={PIN}\nauthorized_root=58{}\n",
        "2a".repeat(64),
        "66".repeat(31),
    )
}

#[test]
fn windows_profile_preserves_approved_fields_and_checks_executable_target() {
    let bytes = manifest().into_bytes();
    let parsed = Profile::parse(&bytes, &APPROVED);
    let profile = if cfg!(target_os = "windows") {
        parsed.unwrap()
    } else {
        assert_eq!(parsed.err(), Some(Error::Platform));
        Profile::parse_for_host(&bytes, &APPROVED, "windows").unwrap()
    };
    drop(bytes);
    assert_eq!(
        profile.endpoint(),
        SocketAddr::from(([192, 0, 2, 40], 9987))
    );
    let build = profile.build().unwrap();
    assert_eq!(build.platform(), ClientPlatform::Windows);
    assert_eq!(build.version(), "Synthetic probe");
    assert_eq!(build.signature(), &[42; 64]);
    assert_eq!(profile.revision, 81);
    assert_eq!(profile.trust().pin, hex(PIN).unwrap());
    assert_eq!(profile.trust().authorized_root, &point(1));
}

#[test]
fn local_config_requires_windows() {
    let destination = DESTINATION.parse().unwrap();
    let text = manifest();
    let parsed = Profile::from_local_config(text.as_bytes(), destination);
    let preflight = Profile::preflight_local_config(text.as_bytes(), destination);
    if cfg!(target_os = "windows") {
        let profile = parsed.unwrap();
        assert_eq!(profile.endpoint(), destination);
        assert_eq!(profile.identity_level(), 0);
        assert_eq!(preflight, Ok(()));
    } else {
        assert_eq!(parsed.err(), Some(Error::Platform));
        assert_eq!(preflight, Err(Error::Platform));
    }
}

#[test]
fn local_clientek_requires_the_compiled_revision_and_independent_trust() {
    let destination = DESTINATION.parse().unwrap();
    let signed = manifest();
    let minimal: String = signed
        .split_inclusive('\n')
        .filter(|line| {
            !["version=", "revision=", "signature="]
                .iter()
                .any(|&key| line.starts_with(key))
        })
        .collect();
    let parse = |text: &str, compiled: Option<&str>| {
        Profile::parse_fields(
            text.as_bytes(),
            "windows",
            ParseMode::ClientEk(destination, compiled),
        )
    };
    let proof = parse(&minimal, Some("81")).unwrap();
    assert_eq!(proof.clientek_revision().unwrap().get(), 81);
    assert_eq!(proof.trust().pin, hex(PIN).unwrap());
    assert_eq!(proof.trust().authorized_root, &point(1));
    assert_eq!(proof.build().err(), Some(Error::Build));
    assert!(crate::flow::acquire::ProfileBuild::new(&proof).is_err());

    let explicit = minimal.replace("pin=", "revision=81\npin=");
    assert!(parse(&explicit, Some("81")).is_ok());
    for text in [&minimal, &explicit] {
        assert_eq!(
            parse(text, None).err(),
            Some(Error::Missing(RequiredField::Revision))
        );
    }
    for invalid in ["", "0", "081", "+81", "4294967296"] {
        assert_eq!(parse(&minimal, Some(invalid)).err(), Some(Error::Build));
    }
    assert_eq!(parse(&explicit, Some("82")).err(), Some(Error::Build));
    assert_eq!(parse(&signed, Some("81")).err(), Some(Error::Build));

    for (key, field) in [
        ("pin=", RequiredField::Pin),
        ("authorized_root=", RequiredField::AuthorizedRoot),
    ] {
        let partial: String = minimal
            .split_inclusive('\n')
            .filter(|line| !line.starts_with(key))
            .collect();
        assert_eq!(
            parse(&partial, Some("81")).err(),
            Some(Error::Missing(field))
        );
    }
    let root = format!("58{}", "66".repeat(31));
    for malformed in [
        minimal.replace(PIN, "30"),
        minimal.replace(&root, &"ff".repeat(32)),
    ] {
        assert_eq!(parse(&malformed, Some("81")).err(), Some(Error::Trust));
    }
    assert_eq!(
        parse(&minimal.replace(DESTINATION, "192.0.2.41:9987"), Some("81")).err(),
        Some(Error::Endpoint)
    );
    rejects(minimal.as_bytes(), Error::Format);
}

#[cfg(target_os = "windows")]
#[test]
fn local_config_rejects_endpoint_substitution() {
    let text = manifest();
    let destination = DESTINATION.parse().unwrap();
    for replacement in ["192.0.2.41:9987", "192.0.2.40:9988", "[2001:db8::1]:9987"] {
        let changed = text.replace(DESTINATION, replacement);
        assert_eq!(
            Profile::from_local_config(changed.as_bytes(), destination).err(),
            Some(Error::Endpoint)
        );
    }

    let v2 = text
        .replace("ts6-profile-v1", "ts6-profile-v2")
        .replace(DESTINATION, "[2001:db8::1]:9987");
    let v2 = format!("{v2}identity_level=8\n");
    let destination = "[2001:db8::1]:9987".parse().unwrap();
    let profile = Profile::from_local_config(v2.as_bytes(), destination).unwrap();
    assert_eq!(profile.endpoint(), destination);
    assert_eq!(profile.identity_level(), 8);
    let scoped = "[2001:db8::1%2]:9987".parse().unwrap();
    assert_eq!(
        Profile::from_local_config(v2.as_bytes(), scoped).err(),
        Some(Error::Endpoint)
    );
}

#[cfg(target_os = "windows")]
#[test]
fn local_preflight_reports_first_missing_required_field() {
    let text = manifest();
    let destination = DESTINATION.parse().unwrap();
    for (key, field) in [
        ("version=", RequiredField::Version),
        ("revision=", RequiredField::Revision),
        ("signature=", RequiredField::Signature),
        ("pin=", RequiredField::Pin),
        ("authorized_root=", RequiredField::AuthorizedRoot),
    ] {
        let incomplete: String = text
            .split_inclusive('\n')
            .filter(|line| !line.starts_with(key))
            .collect();
        assert_eq!(
            Profile::preflight_local_config(incomplete.as_bytes(), destination),
            Err(Error::Missing(field)),
            "missing {key}"
        );
        rejects(incomplete.as_bytes(), Error::Format);
    }

    let v2 = text.replace("ts6-profile-v1", "ts6-profile-v2");
    let incomplete: String = v2
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("revision=") && !line.starts_with("pin="))
        .chain(["identity_level=8\n"])
        .collect();
    assert_eq!(
        Profile::preflight_local_config(incomplete.as_bytes(), destination),
        Err(Error::Missing(RequiredField::Revision))
    );
}

#[cfg(target_os = "windows")]
#[test]
fn local_preflight_rejects_malformed_incomplete_config() {
    let destination = DESTINATION.parse().unwrap();
    let incomplete = manifest().replace("version=Synthetic probe\n", "");
    for malformed in [
        incomplete.replace("ts6-profile-v1", "ts6-profile-v2"),
        incomplete.replace("revision=81", "Revision=81"),
        incomplete.replace("revision=81", "revision=81\nrevision=81"),
        incomplete.replace("os=Windows\nrevision=81\n", "revision=81\nos=Windows\n"),
        incomplete
            .replace("revision=81\n", "")
            .replace("pin=", "revision=81\npin="),
        incomplete.replace("signature=2a", "signature=2g"),
        incomplete.trim_end().to_owned(),
    ] {
        assert_eq!(
            Profile::preflight_local_config(malformed.as_bytes(), destination),
            Err(Error::Format)
        );
    }
    assert_eq!(
        Profile::preflight_local_config(
            incomplete.replace("revision=81", "revision=01").as_bytes(),
            destination
        ),
        Err(Error::Build)
    );
    assert_eq!(
        Profile::preflight_local_config(incomplete.as_bytes(), "192.0.2.41:9987".parse().unwrap()),
        Err(Error::Endpoint)
    );
}

#[cfg(target_os = "windows")]
#[test]
fn local_preflight_validates_present_fields_in_partial_profiles() {
    let destination = DESTINATION.parse().unwrap();
    let text = manifest();
    let root = format!("58{}", "66".repeat(31));
    let missing_root = text.replace(&format!("authorized_root={root}\n"), "");
    let missing_pin = text.replace(&format!("pin={PIN}\n"), "");
    let missing_version = text.replace("version=Synthetic probe\n", "");
    let missing_revision = text.replace("revision=81\n", "");
    // Canonical DER integers for (0, 0), which is not on P-256.
    let off_curve_pin = "300d03020700020120020100020100";

    for (invalid, expected) in [
        (missing_root.replace(PIN, ""), Error::Trust),
        (missing_root.replace(PIN, "3g"), Error::Format),
        (missing_root.replace(PIN, "30"), Error::Trust),
        (missing_root.replace(PIN, off_curve_pin), Error::Trust),
        (missing_pin.replace(&root, &"ff".repeat(32)), Error::Trust),
        (
            missing_version.replace("revision=81", "revision=0"),
            Error::Build,
        ),
        (
            missing_version.replace(&"2a".repeat(64), &"00".repeat(64)),
            Error::Build,
        ),
        (
            missing_revision.replace("Synthetic probe", ""),
            Error::Build,
        ),
        (
            missing_revision.replace("Synthetic probe", "a\tb"),
            Error::Build,
        ),
        (
            missing_revision.replace("Synthetic probe", &"v".repeat(257)),
            Error::Build,
        ),
    ] {
        assert_eq!(
            Profile::preflight_local_config(invalid.as_bytes(), destination),
            Err(expected)
        );
        rejects(invalid.as_bytes(), Error::Format);
    }
}

#[test]
fn receipt_binds_every_field_and_framing() {
    let text = manifest();
    assert_eq!(
        Profile::parse(text.as_bytes(), &[0; 32]).err(),
        Some(Error::Approval)
    );
    for (from, to) in [
        ("v1", "v2"),
        ("192.0.2.40", "192.0.2.41"),
        ("9987", "9988"),
        ("Windows", "Android"),
        ("probe", "Probe"),
        ("81\n", "82\n"),
        ("signature=2a", "signature=2b"),
        ("pin=30", "pin=31"),
        ("root=58", "root=59"),
        ("\n", "\r\n"),
    ] {
        let changed = text.replacen(from, to, 1);
        assert_eq!(
            Profile::parse(changed.as_bytes(), &APPROVED).err(),
            Some(Error::Approval)
        );
    }
}

#[test]
fn requires_both_windows_host_and_windows_manifest() {
    for host in ["android", "linux", "ios", ""] {
        assert_eq!(
            Profile::parse_for_host(manifest().as_bytes(), &APPROVED, host).err(),
            Some(Error::Platform)
        );
    }
    for os in ["windows", "Android", "Windows ", ""] {
        rejects(
            manifest().replace("Windows", os).as_bytes(),
            Error::Platform,
        );
    }
}

fn rejects(bytes: &[u8], expected: Error) {
    #[cfg(target_os = "windows")]
    assert_eq!(
        Profile::from_local_config(bytes, DESTINATION.parse().unwrap())
            .err()
            .as_ref(),
        Some(&expected)
    );
    // Give the synthetic case a matching receipt to exercise field validation.
    let digest = Sha256::digest(bytes).into();
    assert_eq!(
        Profile::parse_for_host(bytes, &digest, "windows").err(),
        Some(expected)
    );
}

#[test]
fn framing_is_bounded_ordered_and_exact() {
    assert_eq!(Profile::parse(&[], &APPROVED).err(), Some(Error::Size));
    assert_eq!(
        Profile::parse(&[0; MAX_MANIFEST_BYTES + 1], &APPROVED).err(),
        Some(Error::Size)
    );
    let text = manifest();
    for malformed in [
        text.replace("v1", "v2"),
        text.replace('\n', "\r\n"),
        text.trim_end().to_owned(),
        format!("{text}\n"),
        format!("{text}extra=value\n"),
        format!("{text}approved_digest={}\n", "00".repeat(32)),
        format!("{text}revision=81\n"),
        text.replace("os=Windows\n", ""),
        text.replace("revision=81", "revision=81\nrevision=81"),
        text.replace(
            "version=Synthetic probe\nrevision=81",
            "revision=81\nversion=Synthetic probe",
        ),
        text.replace("version=", "Version="),
        text.replace("Synthetic", "Synth\u{e9}tic"),
    ] {
        rejects(malformed.as_bytes(), Error::Format);
    }
    let mut invalid = text.into_bytes();
    invalid[0] = 0xff;
    rejects(&invalid, Error::Format);
}

#[test]
fn requires_canonical_numeric_address_and_explicit_safe_port() {
    for address in [
        "example.invalid:9987",
        "192.0.2.40",
        "192.0.2.40:0",
        "192.0.2.40:65536",
        "192.0.2.40:09987",
        "0.0.0.0:1",
        "255.255.255.255:1",
        "224.0.0.1:1",
        "[::]:1",
        "[ff02::1]:1",
        "[fe80::1]:1",
        "[::ffff:192.0.2.40]:9987",
        "[2001:db8::1%2]:1",
        "[2001:db8::1%0]:1",
        "[2001:0DB8::1]:1",
    ] {
        rejects(
            manifest().replace("192.0.2.40:9987", address).as_bytes(),
            Error::Endpoint,
        );
    }
}

#[test]
fn invalid_build_or_trust_never_gets_a_default() {
    let text = manifest();
    for version in [
        "",
        " probe",
        "probe ",
        "a=b",
        "a\tb",
        "a\0b",
        "a\x7fb",
        &"v".repeat(257),
    ] {
        rejects(
            text.replace("Synthetic probe", version).as_bytes(),
            Error::Build,
        );
    }
    for revision in ["", "0", "01", "+1", "-1", "4294967296"] {
        rejects(
            text.replace("revision=81", &format!("revision={revision}"))
                .as_bytes(),
            Error::Build,
        );
    }
    for signature in [
        String::new(),
        "00".repeat(64),
        "ab".repeat(63),
        "ab".repeat(65),
    ] {
        rejects(
            text.replace(&"2a".repeat(64), &signature).as_bytes(),
            Error::Build,
        );
    }
    for malformed in ["2A", "2g", "+2", "a"] {
        rejects(
            text.replace("signature=2a", &format!("signature={malformed}"))
                .as_bytes(),
            Error::Format,
        );
    }
    for invalid in [
        text.replace(PIN, ""),
        text.replace("pin=30", "pin=31"),
        text.replace(&"66".repeat(31), ""),
        text.replace(&format!("58{}", "66".repeat(31)), &"00".repeat(32)),
    ] {
        rejects(invalid.as_bytes(), Error::Trust);
    }
}

#[cfg(target_os = "windows")]
#[test]
fn windows_ipv6_profile_supplies_socket_free_opening() {
    use std::num::NonZeroU64;
    use ts6_peer_proof::ActiveSetup;
    use ts6_session::{ports::Clock, transport::Attempt};

    #[derive(Clone)]
    struct Fixed;
    impl Clock for Fixed {
        fn now_ms(&self) -> u64 {
            0
        }
    }

    let text = manifest()
        .replace("192.0.2.40:9987", "[2001:db8::1]:65535")
        .replace("Synthetic probe", &"V".repeat(256))
        .replace("revision=81", "revision=4294967295");
    let receipt = [
        44, 172, 193, 25, 182, 229, 133, 59, 165, 7, 25, 108, 18, 160, 173, 19, 123, 82, 75, 134,
        208, 248, 70, 122, 194, 176, 18, 70, 214, 61, 192, 44,
    ];
    let profile = Profile::parse(text.as_bytes(), &receipt).unwrap();
    let build = profile.build().unwrap();
    let attempt = Attempt {
        server: NonZeroU64::MIN,
        epoch: NonZeroU64::MIN,
    };
    let endpoint = "[2001:db8::1]:65535".parse().unwrap();
    let preview = direct::Direct::preview(attempt, profile.endpoint(), Fixed, 100).unwrap();
    let mut opening = preview
        .begin(direct::Config {
            build: Some(&build),
            trust: Some(profile.trust()),
            active: &|| {
                Some(ActiveSetup {
                    attempt,
                    endpoint,
                    unix_seconds: 1_800_000_000,
                })
            },
            authorize_build: &|current| std::ptr::eq(current, &build),
            approve: &|id, addr| id == attempt && addr == endpoint,
            entropy: &os_nonce,
        })
        .unwrap();
    let (destination, hello) = opening.outbound().unwrap().unwrap();
    assert_eq!(destination, endpoint);
    assert_eq!(&hello[13..17], &u32::MAX.to_be_bytes());
}

#[test]
fn approved_level_is_explicit_bounded_and_covered_by_the_receipt() {
    let v2 = manifest().replace("v1", "v2");
    let bytes = format!("{v2}identity_level=8\n");
    let digest = Sha256::digest(bytes.as_bytes()).into();
    let parsed = Profile::parse_for_host(bytes.as_bytes(), &digest, "windows").unwrap();
    assert_eq!(parsed.identity_level(), 8);
    let changed = bytes.replace("level=8", "level=0");
    assert_eq!(
        Profile::parse_for_host(changed.as_bytes(), &digest, "windows").err(),
        Some(Error::Approval)
    );
    for invalid in ["9", "08", "-1", "", "1\nidentity_level=2"] {
        let text = format!("{v2}identity_level={invalid}\n");
        rejects(text.as_bytes(), Error::Format);
    }
}
