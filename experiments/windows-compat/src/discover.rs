//! One muted Windows observation. The foreground broker owns both pipes.
//! Server identity here is a post-welcome comparison, never a transport pin.
use super::*;
use tokio::time::{Instant as Deadline, timeout_at};
use tsclient_rs::ChannelInfo;

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Default(Profile),
    WhoAmI,
}

struct Request {
    expected: Zeroizing<String>,
    reply_mask: NonZeroU64,
    peer: SocketAddr,
    password: Zeroizing<String>,
}

fn parse(input: impl Read, mode: Mode) -> Option<Request> {
    let (profile, header) = match mode {
        Mode::Default(profile) => (profile, "muted-default-observation-v1"),
        Mode::WhoAmI => (Profile::Direct, "muted-whoami-observation-v1"),
    };
    let record = scoped_record(input, profile)?;
    let mut fields = record.strip_prefix(profile.prefix())?.splitn(4, '\n');
    if fields.next()? != header {
        return None;
    }
    let uid = fields.next()?;
    if uid.is_empty() || uid.len() > 128 || !uid.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let reply_mask = fields.next()?.parse().ok()?;
    let (peer, password) = credentials(fields.next()?, profile)?;
    Some(Request {
        expected: Zeroizing::new(uid.to_owned()),
        reply_mask,
        peer,
        password,
    })
}

const SERVER_UID: &str = "virtualserver_unique_identifier";
const SERVER_UUID: &str = "virtualserver_uuid";

// Inspect the SDK's decoded field map. Never unescape a second time or let
// the separate TS6 UUID satisfy the UID comparison.
fn check_uid(
    expected: &str,
    fields: &std::collections::HashMap<String, String>,
    cached: &str,
    welcome: &str,
) -> Run {
    if expected.is_empty() {
        return Err("discovery_expected_empty");
    }
    let raw = fields.get(SERVER_UID).ok_or("discovery_uid_missing")?;
    if raw.is_empty() {
        return Err("discovery_uid_empty");
    }
    if raw != cached {
        return Err("discovery_uid_cache_conflict");
    }
    if raw != expected {
        if fields.get(SERVER_UUID).is_some_and(|uuid| uuid == expected) {
            return Err("discovery_uuid_only");
        }
        return Err("discovery_uid_mismatch");
    }
    if welcome.is_empty() {
        return Err("discovery_welcome_uid_empty");
    }
    if welcome != expected {
        return Err("discovery_welcome_uid_mismatch");
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
enum UidEvidence {
    Cached,
    Missing,
}

fn uid_evidence(
    expected: &str,
    fields: &std::collections::HashMap<String, String>,
    cached: &str,
    welcome: &str,
    allow_whoami: bool,
) -> Result<UidEvidence, &'static str> {
    if !allow_whoami || fields.contains_key(SERVER_UID) || expected.is_empty() {
        return check_uid(expected, fields, cached, welcome).map(|()| UidEvidence::Cached);
    }
    if !cached.is_empty() || !welcome.is_empty() {
        return Err("discovery_uid_cache_conflict");
    }
    if fields.get(SERVER_UUID).is_some_and(|uuid| uuid == expected) {
        return Err("discovery_uuid_only");
    }
    Ok(UidEvidence::Missing)
}

fn placement(own: u64, channels: &[ChannelInfo]) -> Option<NonZeroU64> {
    let id = NonZeroU64::new(own)?;
    let mut defaults = channels.iter().filter(|c| c.is_default == Some(true));
    (defaults.next()?.id == own && defaults.next().is_none()).then_some(id)
}

#[derive(PartialEq, Eq)]
struct Binding {
    session: u64,
    slot: i32,
    room: NonZeroU64,
    uid: Zeroizing<String>,
    evidence: UidEvidence,
}

#[derive(Clone, Copy)]
struct WhoAmIReport<'a> {
    server_uid: &'a str,
    port: u16,
    status: &'a str,
    slot: i32,
    room: u64,
    uid: &'a str,
}

impl Binding {
    fn confirms(&self, expected: &str, peer: SocketAddr, report: WhoAmIReport<'_>) -> bool {
        !expected.is_empty()
            && report.server_uid == expected
            && report.port == peer.port()
            && report.status == "online"
            && report.slot == self.slot
            && report.room == self.room.get()
            && (report.uid.is_empty() || report.uid == self.uid.as_str())
    }
}

fn current(
    client: &Client,
    expected: &str,
    direct_peer: Option<SocketAddr>,
    muted: bool,
) -> Result<Binding, &'static str> {
    let revision = client.view_revision();
    let session = client.session();
    let slot = client.client_id();
    if client.status() != ClientStatus::Connected
        || client.view_status() != ViewStatus::Live
        || slot <= 0
        || session == 0
    {
        return Err("discovery_view");
    }
    let info = client
        .server_info()
        .ok_or("discovery_server_info_missing")?;
    let evidence = uid_evidence(
        expected,
        &info.raw,
        &info.unique_identifier,
        &client.server_capabilities().server_uid,
        direct_peer.is_some(),
    )?;
    let me = client.self_client().ok_or("discovery_self")?;
    let room = placement(me.channel_id, &client.channels()).ok_or("discovery_default")?;
    let uid = Zeroizing::new(client.uid());
    // ExactPeer fixes the destination port. The SDK exposes the connected
    // numeric host here and WhoAmI supplies the port for the comparison.
    if direct_peer.is_some_and(|peer| client.host() != peer.ip().to_string()) {
        return Err("discovery_endpoint");
    }
    if uid.is_empty()
        || me.id != slot
        || me.uid.as_deref() != Some(uid.as_str())
        || (muted && me.input_muted != Some(true))
        || client.status() != ClientStatus::Connected
        || client.view_status() != ViewStatus::Live
        || client.session() != session
        || client.client_id() != slot
        || client.channel_id() != room.get()
        || client.view_revision() != revision
    {
        return Err("discovery_self");
    }
    Ok(Binding {
        session,
        slot,
        room,
        uid,
        evidence,
    })
}

async fn verify_whoami(
    client: &Client,
    peer: SocketAddr,
    expected: &str,
    binding: &Binding,
) -> Run {
    let reply = client.who_am_i().await.map_err(|error| match error {
        Error::ServerError { id, .. } if id == "2568" => "discovery_whoami_permission",
        _ => "discovery_whoami",
    })?;
    let server_uid = Zeroizing::new(reply.server_uid);
    let uid = Zeroizing::new(reply.uid);
    let report = WhoAmIReport {
        server_uid: &server_uid,
        port: reply.server_port,
        status: &reply.server_status,
        slot: reply.client_id,
        room: reply.channel_id,
        uid: &uid,
    };
    if !binding.confirms(expected, peer, report) {
        return Err(if server_uid.is_empty() {
            "discovery_whoami_uid_missing"
        } else if server_uid.as_str() != expected {
            "discovery_whoami_uid_mismatch"
        } else if report.port != peer.port() {
            "discovery_endpoint"
        } else {
            "discovery_whoami_unverified"
        });
    }
    if current(client, expected, Some(peer), false)? != *binding {
        return Err("discovery_changed");
    }
    Ok(())
}

pub(super) async fn run(mode: Mode) -> Run {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(parse(io::stdin().lock(), mode));
    });
    let Ok(Ok(Some(request))) = timeout(Duration::from_secs(3), rx).await else {
        return Err("discovery_input");
    };
    let (mut client, handle, mute) =
        disposable(request.peer, request.password).ok_or("discovery_identity")?;
    println!(
        "compatibility=tsclient-rs-0.4.0 identity=disposable build=sdk_defaults independent_pin=false"
    );
    let deadline = Deadline::now() + Duration::from_secs(20);
    let direct_peer = matches!(mode, Mode::WhoAmI).then_some(request.peer);
    let result = timeout_at(deadline, async {
        welcome(&mut client).await?;
        let binding = current(&client, &request.expected, direct_peer, false)?;
        let needs_whoami = binding.evidence == UidEvidence::Missing;
        if needs_whoami {
            let peer = direct_peer.ok_or("discovery_endpoint")?;
            if Deadline::now() >= deadline {
                return Err("discovery_timeout");
            }
            verify_whoami(&client, peer, &request.expected, &binding).await?;
        }
        // No channel plan, microphone permission, media source or reconnect.
        state::admit(
            &client,
            handle,
            Elapsed(Instant::now()),
            &mute,
            deadline,
            None,
        )
        .await?;
        let muted = current(&client, &request.expected, direct_peer, true)?;
        if muted.room != binding.room
            || muted.session != binding.session
            || (direct_peer.is_some() && muted != binding)
        {
            return Err("discovery_changed");
        }
        if direct_peer.is_some() && Deadline::now() >= deadline {
            return Err("discovery_timeout");
        }
        Ok((binding.room, needs_whoami))
    })
    .await
    .unwrap_or(Err("discovery_timeout"));
    let closed = close(&mut client).await;
    drop(client);
    println!("local_closed={closed} remote_slot=unconfirmed");
    let (room, whoami_verified) = result?;
    if !closed {
        return Err("discovery_close");
    }
    // The broker supplies a fresh random mask per invocation over stdin.
    // Never put either ID in diagnostics, even in the private reply pipe.
    let masked = room.get() ^ request.reply_mask.get();
    println!("server_uid_matched=true sole_default=true masked_room={masked}");
    if whoami_verified {
        println!("whoami_verified=true");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_discovery_cannot_fall_back_to_another_mode() {
        let mode = Mode::Default(Profile::LoopbackOnly);
        let local =
            b"loopback-only-v1\nmuted-default-observation-v1\nexpected\n9173\n9987\nexample";
        let request = parse(&local[..], mode).unwrap();
        assert_eq!(request.peer, SocketAddr::from((Ipv4Addr::LOCALHOST, 9987)));
        assert_eq!(request.reply_mask.get(), 9173);
        assert!(parse(&local[..], Mode::Default(Profile::Direct)).is_none());
        for chat in [false, true] {
            assert!(channel::input(&local[..], chat).is_none());
        }
        assert!(channel::input(&b"127.0.0.1:9987\nexample"[..], false).is_none());
        let channel = b"1\npeer\nABCDEFGH\n127.0.0.1:9987\nexample";
        assert!(channel::input(&channel[..], true).is_none());
        for invalid in [
            "muted-default-observation-v1\nexpected\n9173\n9987\nexample",
            "loopback-only-v1\nrestricted-lab-v1\nexpected\n9173\n9987\nexample",
            "loopback-only-v1\nmuted-default-observation-v1\nexpected\n9173\n127.0.0.1:9987\nexample",
            "loopback-only-v1\nmuted-default-observation-v1\nexpected\n9173\n9987\n",
        ] {
            assert!(parse(invalid.as_bytes(), mode).is_none());
        }
    }

    #[test]
    fn observation_is_separate_from_normal_and_paired_login() {
        let mode = Mode::Default(Profile::Direct);
        let input = b"muted-default-observation-v1\nexpected\n9173\n192.0.2.2:9987\nexample";
        assert!(parse(&input[..], mode).is_some());
        assert!(read(&input[..]).is_none());
        assert!(
            lab::Mode::from_flag(std::ffi::OsStr::new("--sdk-discover-default-once")).is_none()
        );
        for invalid in [
            "192.0.2.2:9987\nexample",
            "muted-default-observation-v1\nexpected\n0\n192.0.2.2:9987\nexample",
            "muted-default-observation-v1\nexpected\n192.0.2.2:9987\nexample",
            "muted-default-observation-v1\n\n9173\n192.0.2.2:9987\nexample",
            "muted-default-observation-v1\nexpected\n9173\n127.0.0.1:9987\nexample",
            "restricted-lab-v1\nexpected\n1\n192.0.2.2:9987\nexample",
            "muted-default-observation-v1\nexpected\n9173\n192.0.2.2:9987\nexample\nextra",
        ] {
            assert!(parse(invalid.as_bytes(), mode).is_none());
        }
    }

    #[test]
    fn whoami_has_its_own_direct_record() {
        let input = b"muted-whoami-observation-v1\nexpected\n9173\n192.0.2.2:9987\nexample";
        assert!(parse(&input[..], Mode::WhoAmI).is_some());
        assert!(parse(&input[..], Mode::Default(Profile::Direct)).is_none());
        assert!(read(&input[..]).is_none());
        assert!(lab::Mode::from_flag(std::ffi::OsStr::new("--sdk-discover-whoami-once")).is_none());
        for invalid in [
            "muted-default-observation-v1\nexpected\n9173\n192.0.2.2:9987\nexample",
            "loopback-only-v1\nmuted-whoami-observation-v1\nexpected\n9173\n9987\nexample",
            "muted-whoami-observation-v1\nexpected\n9173\n127.0.0.1:9987\nexample",
            "muted-whoami-observation-v1\n\n9173\n192.0.2.2:9987\nexample",
        ] {
            assert!(parse(invalid.as_bytes(), Mode::WhoAmI).is_none());
        }
    }

    #[test]
    fn whoami_requires_absent_raw_uid_and_empty_uid_caches() {
        let mut fields = std::collections::HashMap::new();
        assert!(matches!(
            uid_evidence("expected", &fields, "", "", true),
            Ok(UidEvidence::Missing)
        ));
        assert!(uid_evidence("expected", &fields, "", "", false).is_err());
        assert!(uid_evidence("", &fields, "", "", true).is_err());
        for (cached, welcome) in [("expected", ""), ("", "expected"), ("expected", "other")] {
            assert!(uid_evidence("expected", &fields, cached, welcome, true).is_err());
        }
        fields.insert(SERVER_UUID.into(), "expected".into());
        assert!(matches!(
            uid_evidence("expected", &fields, "", "", true),
            Err("discovery_uuid_only")
        ));
        fields.insert(SERVER_UUID.into(), "other-uuid".into());
        assert!(matches!(
            uid_evidence("expected", &fields, "", "", true),
            Ok(UidEvidence::Missing)
        ));
        for (raw, cached, welcome) in [
            ("", "", ""),
            ("other", "other", "other"),
            ("expected", "other", "expected"),
            ("expected", "expected", "other"),
            ("expected", "expected", ""),
        ] {
            fields.insert(SERVER_UID.into(), raw.into());
            assert!(uid_evidence("expected", &fields, cached, welcome, true).is_err());
        }
        fields.insert(SERVER_UID.into(), "expected".into());
        assert!(matches!(
            uid_evidence("expected", &fields, "expected", "expected", true),
            Ok(UidEvidence::Cached)
        ));
    }

    #[test]
    fn whoami_requires_exact_server_and_self_placement() {
        let peer = "192.0.2.2:9987".parse().unwrap();
        let binding = Binding {
            session: 1,
            slot: 4,
            room: NonZeroU64::new(37).unwrap(),
            uid: Zeroizing::new("self".to_owned()),
            evidence: UidEvidence::Missing,
        };
        let report = WhoAmIReport {
            server_uid: "a+/b==",
            port: 9987,
            status: "online",
            slot: 4,
            room: 37,
            uid: "",
        };
        let confirms = |report| binding.confirms("a+/b==", peer, report);
        assert!(confirms(report));
        assert!(confirms(WhoAmIReport {
            uid: "self",
            ..report
        }));
        for bad in [
            WhoAmIReport {
                server_uid: "",
                ..report
            },
            WhoAmIReport {
                server_uid: "a+/b=",
                ..report
            },
            WhoAmIReport {
                port: 9988,
                ..report
            },
            WhoAmIReport {
                status: "offline",
                ..report
            },
            WhoAmIReport { slot: 5, ..report },
            WhoAmIReport { room: 38, ..report },
            WhoAmIReport {
                uid: "other",
                ..report
            },
        ] {
            assert!(!confirms(bad));
        }
    }

    #[test]
    fn server_failures_are_distinct_and_never_echo_identifiers() {
        let mut fields = std::collections::HashMap::new();
        let expected = "expected";
        let check = |fields: &std::collections::HashMap<String, String>, reported: &str| {
            check_uid(expected, fields, reported, reported)
        };
        assert_eq!(check(&fields, ""), Err("discovery_uid_missing"));
        fields.insert(SERVER_UID.to_string(), String::new());
        assert_eq!(check(&fields, ""), Err("discovery_uid_empty"));
        fields.insert(SERVER_UID.to_string(), "other".to_owned());
        assert_eq!(check(&fields, "other"), Err("discovery_uid_mismatch"));
        fields.insert("virtualserver_uuid".to_owned(), expected.to_owned());
        assert_eq!(check(&fields, "other"), Err("discovery_uuid_only"));
        assert_eq!(
            check(&fields, expected),
            Err("discovery_uid_cache_conflict")
        );
        fields.insert(SERVER_UID.to_owned(), expected.to_owned());
        assert_eq!(
            check_uid("", &fields, "", ""),
            Err("discovery_expected_empty")
        );
        assert_eq!(
            check_uid(expected, &fields, expected, ""),
            Err("discovery_welcome_uid_empty")
        );
        assert_eq!(
            check_uid(expected, &fields, expected, "other"),
            Err("discovery_welcome_uid_mismatch")
        );
        assert!(check(&fields, expected).is_ok());
    }

    #[test]
    fn sdk_unescapes_the_wire_value_once_and_retains_padding() {
        let expected = "a+/b==";
        let wire = tsclient_rs::escape(expected);
        let fields = std::collections::HashMap::from([(
            SERVER_UID.to_owned(),
            tsclient_rs::unescape(&wire.0),
        )]);
        let reported = tsclient_rs::parse_server_capabilities(&fields).server_uid;
        assert_ne!(wire.0, expected);
        assert_eq!(reported, expected);
        assert!(check_uid(expected, &fields, &reported, &reported).is_ok());
        assert_eq!(
            check_uid(&wire.0, &fields, &reported, &reported),
            Err("discovery_uid_mismatch")
        );
    }

    #[test]
    fn default_requires_matching_self_and_one_flagged_channel() {
        let mut ch = ChannelInfo {
            id: 37,
            is_default: Some(true),
            ..Default::default()
        };
        let one = std::slice::from_ref(&ch);
        assert_eq!(placement(37, one), NonZeroU64::new(37));
        assert!(placement(1, one).is_none());
        assert!(placement(0, one).is_none());
        assert!(placement(37, &[]).is_none());
        let mut other = ch.clone();
        other.id = 51;
        assert!(placement(37, &[ch.clone(), other.clone()]).is_none());
        other.is_default = Some(false);
        assert_eq!(
            placement(37, &[other.clone(), ch.clone()]),
            NonZeroU64::new(37)
        );
        assert!(placement(51, &[ch.clone(), other]).is_none());
        for flag in [None, Some(false)] {
            ch.is_default = flag;
            assert!(placement(37, std::slice::from_ref(&ch)).is_none());
        }
    }
}
