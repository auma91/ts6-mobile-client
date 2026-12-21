#![cfg(all(windows, not(feature = "lab-speech")))]

//! Two Windows clients, one disposable loopback room. No speech feature or audio sink.

use std::{
    fmt,
    fs::File,
    io::{self, Read, Write},
    os::windows::io::OwnedHandle,
    time::Duration,
};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use winapi_util::AsHandleRef;
use windows_compat::{
    admitted::chat::{InteractiveChatCaller, InteractiveSendOutcome},
    local::{End, LocalProfile, RetainedAttempt, RetainedChat},
};
use zeroize::Zeroizing;

const FRAME: &[u8] = b"isolated-two-party-text-only-v1\n";
type Check<T = ()> = Result<T, &'static str>;

fn pipe_stdio(input: impl AsHandleRef, output: impl AsHandleRef) -> bool {
    winapi_util::file::typ(input).is_ok_and(|kind| kind.is_pipe())
        && winapi_util::file::typ(output).is_ok_and(|kind| kind.is_pipe())
}

fn write_status(line: fmt::Arguments<'_>) -> Check {
    writeln!(io::stdout(), "{line}").map_err(|_| "pipe")
}

async fn pair(
    left: &RetainedAttempt,
    right: &RetainedAttempt,
    mut first: RetainedChat,
    mut second: RetainedChat,
) -> Check {
    let a = first
        .await_pair_proof()
        .await
        .map_err(|_| "first_identity")?;
    let b = second
        .await_pair_proof()
        .await
        .map_err(|_| "second_identity")?;
    if a == b {
        return Err("distinct_peers");
    }
    first.supply_peer(b).map_err(|_| "first_proof")?;
    second.supply_peer(a).map_err(|_| "second_proof")?;
    let mut sender = first.await_ready().await.map_err(|_| "first_access")?;
    let mut receiver = second.await_ready().await.map_err(|_| "second_access")?;
    let mut room = None;
    for owner in [left, right] {
        let view = owner.next_snapshot().await.ok_or("retired")?;
        let roster = view.view();
        let mut members = roster
            .members
            .iter()
            .filter(|row| row.channel == roster.channel);
        if !roster.muted
            || roster.channel <= 0
            || members.clone().count() != 2
            || !members.any(|row| row.id == roster.local)
            || room
                .replace(roster.channel)
                .is_some_and(|other| other != roster.channel)
        {
            return Err("placement");
        }
    }
    write_status(format_args!("server_membership=both_same_room"))?;
    for round in 1..=2 {
        transfer(&mut sender, &mut receiver, &format!("North {round}")).await?;
        write_status(format_args!("first_to_second={round}"))?;
        transfer(&mut receiver, &mut sender, &format!("South {round}")).await?;
        write_status(format_args!("second_to_first={round}"))?;
    }
    // Leave both owners connected for the independent post-exchange server check.
    write_status(format_args!("ready_for_observation"))?;
    io::stdout().flush().map_err(|_| "pipe")?;
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        let started = Instant::now();
        let (left_text, right_text) = timeout(Duration::from_secs(1), async {
            tokio::join!(sender.take(), receiver.take())
        })
        .await
        .map_err(|_| "observation_timeout")?;
        for result in [left_text, right_text] {
            match result {
                Ok(None) => {}
                Ok(Some(_)) => return Err("unexpected_message"),
                Err(_) => return Err("observation_stopped"),
            }
        }
        // Take once more at the end so a poll that started early cannot end the check.
        if started >= until {
            return Ok(());
        }
        sleep_until((started + Duration::from_millis(25)).min(until)).await;
    }
}

async fn transfer(
    from: &mut InteractiveChatCaller,
    to: &mut InteractiveChatCaller,
    expected: &str,
) -> Check {
    match from.send(expected).await {
        Ok(InteractiveSendOutcome::Accepted) => {}
        Ok(InteractiveSendOutcome::Denied) => return Err("denied"),
        Ok(InteractiveSendOutcome::Uncertain) => return Err("uncertain"),
        Err(_) => return Err("send_stopped"),
    }
    timeout(Duration::from_secs(4), async {
        loop {
            match to.take().await {
                Ok(Some(message)) if message.as_str() == expected => return Ok(()),
                Ok(Some(_)) => return Err("wrong_message"),
                Ok(None) => sleep(Duration::from_millis(25)).await,
                Err(_) => return Err("receive_stopped"),
            }
        }
    })
    .await
    .map_err(|_| "no_delivery")?
}

#[test]
fn pipe_stdio_rejects_regular_files_in_either_direction() {
    let (reader, writer) = io::pipe().expect("synthetic pipe");
    let reader = File::from(OwnedHandle::from(reader));
    let writer = File::from(OwnedHandle::from(writer));
    let file = File::open(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("regular file fixture");
    assert!(pipe_stdio(&reader, &writer));
    assert!(!pipe_stdio(&file, &writer));
    assert!(!pipe_stdio(&reader, &file));
}

#[test]
#[ignore = "coordinator only, requires an empty two-slot loopback server and private pipes"]
fn two_rounds_without_voice() {
    // The parent is responsible for the privacy of both pipes.
    assert!(
        pipe_stdio(io::stdin(), io::stdout()),
        "stdin and stdout must be pipes"
    );
    const LIMIT: usize = FRAME.len() + 1281;
    let mut bytes = Zeroizing::new(Vec::with_capacity(LIMIT));
    io::stdin()
        .take(LIMIT as u64)
        .read_to_end(&mut bytes)
        .unwrap();
    let record = bytes.strip_prefix(FRAME).expect("isolated text frame");
    let a = LocalProfile::parse(record).expect("first profile");
    let b = LocalProfile::parse(record).expect("second profile");
    drop(bytes);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let (left, first) = RetainedAttempt::open_interactive(a).expect("first start");
    let first_view = runtime.block_on(async {
        timeout(Duration::from_secs(25), left.next_snapshot())
            .await
            .ok()
            .flatten()
    });
    let first_alone = first_view.is_some_and(|snapshot| {
        let view = snapshot.view();
        view.muted
            && view.members.len() == 1
            && view.members[0].id == view.local
            && view.members[0].channel == view.channel
    });
    let first_status = if first_alone {
        write_status(format_args!("first_alone_before_peer"))
    } else {
        Err("initial placement")
    };
    if let Err(error) = first_status {
        left.request_stop();
        let _ = left.await_end();
        panic!("{error}");
    }
    let Some((right, second)) = RetainedAttempt::open_interactive(b) else {
        left.request_stop();
        assert_eq!(left.await_end(), End::Stopped);
        panic!("second start");
    };
    let result = runtime.block_on(async {
        timeout(Duration::from_secs(42), pair(&left, &right, first, second))
            .await
            .unwrap_or(Err("deadline"))
    });
    left.request_stop();
    right.request_stop();
    let ends = (left.await_end(), right.await_end());
    println!("chat={result:?} cleanup={ends:?}");
    assert_eq!(result, Ok(()));
    assert_eq!(ends, (End::Stopped, End::Stopped));
}
