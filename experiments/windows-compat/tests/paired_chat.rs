#![cfg(windows)]

use std::io::{self, IsTerminal, Read};
use windows_compat::{
    admitted::chat::{ChatCaller, ChatControlError, ChatReady},
    local::{Attempt, End},
    text::PairSide,
};
use zeroize::Zeroizing;

const FIRST: &str = "TS6 native Android check";
const SECOND: &str = "TS6 native Windows reply";

fn placed(ready: &ChatReady) -> bool {
    let view = &ready.snapshot;
    view.muted
        && view.local != ready.peer
        && view.members.len() == 2
        && [view.local, ready.peer].into_iter().all(|id| {
            view.members
                .iter()
                .any(|m| m.id == id && m.channel == view.channel && !m.name.is_empty())
        })
}

fn exchange(
    a: &ChatCaller,
    b: &ChatCaller,
    stage: &mut &'static str,
) -> Result<(), ChatControlError> {
    let first = a.await_pair_proof()?;
    *stage = "second_login";
    let second = b.await_pair_proof()?;
    *stage = "identities";
    a.supply_peer(second)?;
    b.supply_peer(first)?;
    *stage = "first_ready";
    let left = a.await_ready()?;
    *stage = "second_ready";
    let right = b.await_ready()?;
    if !placed(&left) || !placed(&right) || left.snapshot.channel != right.snapshot.channel {
        return Err(ChatControlError::Scope);
    }
    *stage = "send";
    a.request_send(FIRST)?;
    b.request_send(SECOND)?;
    *stage = "first_inbox";
    let from_b = a.await_outcome()?;
    *stage = "second_inbox";
    let from_a = b.await_outcome()?;
    if from_b.peer != left.peer
        || from_a.peer != right.peer
        || from_b.received_text != SECOND
        || from_a.received_text != FIRST
    {
        return Err(ChatControlError::InvalidMessage);
    }
    Ok(())
}

// Both clients run on Windows. PairSide chooses the fixed text, not the platform.
#[test]
#[ignore = "requires an isolated, empty, local two-slot server and a private pipe"]
fn paired_native_chat() {
    assert!(!io::stdin().is_terminal() && !io::stdout().is_terminal());
    let mut input = Zeroizing::new(Vec::with_capacity(1281));
    io::stdin().take(1281).read_to_end(&mut input).unwrap();
    let a = Attempt::open_paired(&input, PairSide::Android).expect("first");
    let second = Attempt::open_paired(&input, PairSide::Windows);
    drop(input);
    let Some(b) = second else {
        a.request_stop();
        assert_eq!(a.await_end(), End::Stopped);
        panic!("second");
    };
    let left = a.chat_caller().unwrap();
    let right = b.chat_caller().unwrap();
    let mut stage = "first_login";
    let result = exchange(left, right, &mut stage);
    a.request_stop();
    b.request_stop();
    let ends = (a.await_end(), b.await_end());
    // Only closed enum results leave the harness. No message or identifier.
    if result.is_err() {
        let detail = [left, right].map(|caller| caller.await_outcome().err());
        println!("worker_errors={detail:?} stage={stage}");
    }
    println!("paired_exchange={result:?} releases={ends:?}");
    assert_eq!(result, Ok(()));
    assert_eq!(ends, (End::Stopped, End::Stopped));
}
