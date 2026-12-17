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

fn parse(input: impl Read) -> Option<Request> {
    let mut record = Zeroizing::new(String::with_capacity(2305));
    input.take(2305).read_to_string(&mut record).ok()?;
    if record.len() > 2304 {
        return None;
    }
    let mut fields = record.splitn(4, '\n');
    if fields.next()? != "muted-default-observation-v1" {
        return None;
    }
    let uid = fields.next()?;
    if uid.is_empty() || uid.len() > 128 || !uid.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let reply_mask = fields.next()?.parse().ok()?;
    let (peer, password) = read(fields.next()?.as_bytes())?;
    Some(Request {
        expected: Zeroizing::new(uid.to_owned()),
        reply_mask,
        peer,
        password,
    })
}

fn placement(
    expected: &str,
    reported: &str,
    own: u64,
    channels: &[ChannelInfo],
) -> Option<NonZeroU64> {
    let id = NonZeroU64::new(own)?;
    if expected.is_empty() || expected != reported {
        return None;
    }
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
    if !client
        .server_info()
        .is_some_and(|s| s.unique_identifier == expected)
    {
        return Err("discovery_uid");
    }
    let room = placement(
        expected,
        &client.server_capabilities().server_uid,
        client.channel_id(),
        &client.channels(),
    )
    .ok_or("discovery_default")?;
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

pub(super) async fn run() -> Run {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(parse(io::stdin().lock()));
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
    fn observation_is_separate_from_normal_and_paired_login() {
        let input = b"muted-default-observation-v1\nexpected\n9173\n192.0.2.2:9987\nexample";
        assert!(parse(&input[..]).is_some());
        assert!(read(&input[..]).is_none());
        assert!(
            lab::Mode::from_flag(std::ffi::OsStr::new("--sdk-discover-default-once")).is_none()
        );
        for invalid in [
            "192.0.2.2:9987\nexample",
            "muted-default-observation-v1\nexpected\n0\n192.0.2.2:9987\nexample",
            "muted-default-observation-v1\nexpected\n192.0.2.2:9987\nexample",
            "muted-default-observation-v1\n\n9173\n192.0.2.2:9987\nexample",
            "restricted-lab-v1\nexpected\n1\n192.0.2.2:9987\nexample",
            "muted-default-observation-v1\nexpected\n9173\n192.0.2.2:9987\nexample\nextra",
        ] {
            assert!(parse(invalid.as_bytes()).is_none());
        }
    }

    #[test]
    fn default_requires_matching_server_self_and_one_flagged_channel() {
        let mut ch = ChannelInfo {
            id: 37,
            is_default: Some(true),
            ..Default::default()
        };
        let one = std::slice::from_ref(&ch);
        assert_eq!(placement("known", "known", 37, one), NonZeroU64::new(37));
        assert!(placement("known", "other", 37, one).is_none());
        assert!(placement("", "", 37, one).is_none());
        assert!(placement("known", "known", 1, one).is_none());
        assert!(placement("known", "known", 0, one).is_none());
        assert!(placement("known", "known", 37, &[]).is_none());
        let mut other = ch.clone();
        other.id = 51;
        assert!(placement("known", "known", 37, &[ch.clone(), other.clone()]).is_none());
        other.is_default = Some(false);
        assert_eq!(
            placement("known", "known", 37, &[other.clone(), ch.clone()]),
            NonZeroU64::new(37)
        );
        assert!(placement("known", "known", 51, &[ch.clone(), other]).is_none());
        for flag in [None, Some(false)] {
            ch.is_default = flag;
            assert!(placement("known", "known", 37, std::slice::from_ref(&ch)).is_none());
        }
    }
}
