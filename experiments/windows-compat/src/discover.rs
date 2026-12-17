//! One muted Windows observation. The foreground broker owns both pipes.
//! Server identity here is a post-welcome comparison, never a transport pin.
use super::*;
use tokio::time::{Instant as Deadline, timeout_at};
use tsclient_rs::ChannelInfo;

struct Request {
    expected: Zeroizing<String>,
    reply_mask: NonZeroU64,
    peer: SocketAddr,
    password: Zeroizing<String>,
}

fn parse(input: impl Read, profile: Profile) -> Option<Request> {
    let record = scoped_record(input, profile)?;
    let mut fields = record.strip_prefix(profile.prefix())?.splitn(4, '\n');
    if fields.next()? != "muted-default-observation-v1" {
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
        if fields
            .get("virtualserver_uuid")
            .is_some_and(|uuid| uuid == expected)
        {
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

fn placement(own: u64, channels: &[ChannelInfo]) -> Option<NonZeroU64> {
    let id = NonZeroU64::new(own)?;
    let mut defaults = channels.iter().filter(|c| c.is_default == Some(true));
    (defaults.next()?.id == own && defaults.next().is_none()).then_some(id)
}

fn current(client: &Client, expected: &str, muted: bool) -> Result<NonZeroU64, &'static str> {
    let revision = client.view_revision();
    let slot = client.client_id();
    if client.status() != ClientStatus::Connected
        || client.view_status() != ViewStatus::Live
        || slot <= 0
        || client.session() == 0
    {
        return Err("discovery_view");
    }
    let info = client
        .server_info()
        .ok_or("discovery_server_info_missing")?;
    check_uid(
        expected,
        &info.raw,
        &info.unique_identifier,
        &client.server_capabilities().server_uid,
    )?;
    let room = placement(client.channel_id(), &client.channels()).ok_or("discovery_default")?;
    let uid = Zeroizing::new(client.uid());
    if uid.is_empty()
        || !client.self_client().is_some_and(|me| {
            me.id == slot
                && me.channel_id == room.get()
                && me.uid.as_deref() == Some(uid.as_str())
                && (!muted || me.input_muted == Some(true))
        })
        || client.view_revision() != revision
    {
        return Err("discovery_self");
    }
    Ok(room)
}

pub(super) async fn run(profile: Profile) -> Run {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(parse(io::stdin().lock(), profile));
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
    let result = timeout_at(deadline, async {
        welcome(&mut client).await?;
        let room = current(&client, &request.expected, false)?;
        let session = client.session();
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
        if current(&client, &request.expected, true)? != room || client.session() != session {
            return Err("discovery_changed");
        }
        Ok(room)
    })
    .await
    .unwrap_or(Err("discovery_timeout"));
    let closed = close(&mut client).await;
    drop(client);
    println!("local_closed={closed} remote_slot=unconfirmed");
    let room = result?;
    if !closed {
        return Err("discovery_close");
    }
    // The broker supplies a fresh random mask per invocation over stdin.
    // Never put either ID in diagnostics, even in the private reply pipe.
    let masked = room.get() ^ request.reply_mask.get();
    println!("server_uid_matched=true sole_default=true masked_room={masked}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_discovery_cannot_fall_back_to_another_mode() {
        let local =
            b"loopback-only-v1\nmuted-default-observation-v1\nexpected\n9173\n9987\nexample";
        let request = parse(&local[..], Profile::LoopbackOnly).unwrap();
        assert_eq!(request.peer, SocketAddr::from((Ipv4Addr::LOCALHOST, 9987)));
        assert_eq!(request.reply_mask.get(), 9173);
        assert!(parse(&local[..], Profile::Direct).is_none());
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
            assert!(parse(invalid.as_bytes(), Profile::LoopbackOnly).is_none());
        }
    }

    #[test]
    fn observation_is_separate_from_normal_and_paired_login() {
        let input = b"muted-default-observation-v1\nexpected\n9173\n192.0.2.2:9987\nexample";
        assert!(parse(&input[..], Profile::Direct).is_some());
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
            assert!(parse(invalid.as_bytes(), Profile::Direct).is_none());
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
