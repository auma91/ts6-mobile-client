#![cfg(windows)]

use std::io::{self, IsTerminal, Read};
use windows_compat::local::{Attempt, End, LocalProfile};
use zeroize::Zeroizing;

// Coordinator only. The isolated server supplies the reference pair and an
// ephemeral password through an anonymous pipe. No remote address is accepted.
fn profile() -> Option<LocalProfile> {
    if io::stdin().is_terminal() || io::stdout().is_terminal() {
        return None;
    }
    let mut input = Zeroizing::new(String::with_capacity(1281));
    io::stdin().take(1281).read_to_string(&mut input).ok()?;
    if input.len() > 1280 {
        return None;
    }
    let mut fields = input
        .strip_prefix("loopback-only-v1\nmuted-native-owner-v1\n")?
        .splitn(4, '\n');
    let expected_server = Zeroizing::new(fields.next()?.to_owned());
    let room = fields.next()?.parse().ok()?;
    let raw = fields.next()?;
    let port = raw.parse::<std::num::NonZeroU16>().ok()?;
    if raw != port.to_string() {
        return None;
    }
    let password = Zeroizing::new(fields.next()?.to_owned());
    Some(LocalProfile {
        port,
        expected_server,
        room,
        password,
    })
}

#[test]
#[ignore = "requires explicit isolated local TS6 server and private input pipe"]
fn muted_native_owner() {
    let target = profile().expect("private loopback profile");
    let channel = target.room.get();
    let owner = Attempt::open_muted(target).expect("open");
    let snapshot = owner.await_ready();
    owner.request_stop();
    owner.request_stop();
    let end = owner.await_end();
    // No potentially blocking output before the SDK and runtime have retired.
    assert_eq!(end, End::Stopped);
    let view = snapshot.expect("muted admission");
    assert!(view.muted && view.channel > 0 && view.channel as u64 == channel);
    assert!(
        view.rooms
            .iter()
            .any(|r| r.id == view.channel && !r.name.is_empty())
    );
    assert!(
        view.members.len() == 1
            && view
                .members
                .iter()
                .any(|m| m.id == view.local && m.channel == view.channel && !m.name.is_empty())
    );
    println!(
        "native_view=true named_rooms=true named_self=true placed=true muted=true stopped=true"
    );
}
