#![cfg(all(windows, not(feature = "lab-speech")))]

//! Two Windows clients, one disposable loopback room. No speech feature or audio sink.

use std::io::{self, IsTerminal, Read, Write};
use std::time::Duration;
use tokio::time::{sleep, timeout};
use windows_compat::{
    admitted::chat::{InteractiveChatCaller, InteractiveSendOutcome},
    local::{End, LocalProfile, RetainedAttempt, RetainedChat},
};
use zeroize::Zeroizing;

const FRAME: &[u8] = b"isolated-two-party-text-only-v1\n";
type Check<T = ()> = Result<T, &'static str>;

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
    println!("server_membership=both_same_room");
    for round in 1..=2 {
        transfer(&mut sender, &mut receiver, &format!("North {round}")).await?;
        println!("first_to_second={round}");
        transfer(&mut receiver, &mut sender, &format!("South {round}")).await?;
        println!("second_to_first={round}");
    }
    // Leave both owners connected for the independent post-exchange server check.
    println!("ready_for_observation");
    io::stdout().flush().map_err(|_| "pipe")?;
    sleep(Duration::from_secs(3)).await;
    Ok(())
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
#[ignore = "coordinator only, requires an empty two-slot loopback server and a private pipe"]
fn two_rounds_without_voice() {
    assert!(!io::stdin().is_terminal() && !io::stdout().is_terminal());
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
    if !first_view.is_some_and(|snapshot| {
        let view = snapshot.view();
        view.muted
            && view.members.len() == 1
            && view.members[0].id == view.local
            && view.members[0].channel == view.channel
    }) {
        left.request_stop();
        let _ = left.await_end();
        panic!("initial placement");
    }
    println!("first_alone_before_peer");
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
