//! Windows loopback peer for one explicitly coordinated Android channel check.
//! The host must use private pipes, drain each reply, bound the child lifetime
//! and release both participants only after checking both readiness markers.
#[cfg(windows)]
use std::io::{self, IsTerminal, Read, Write};
#[cfg(windows)]
use windows_compat::{
    admitted::chat::{ChatCaller, ChatControlError},
    local::{Attempt, End},
    text::PairSide,
};
#[cfg(windows)]
use zeroize::Zeroizing;

#[cfg(windows)]
fn read<const N: usize>() -> Result<[u8; N], ChatControlError> {
    let mut data = [0; N];
    io::stdin()
        .read_exact(&mut data)
        .map_err(|_| ChatControlError::Closed)?;
    Ok(data)
}

#[cfg(windows)]
fn reply(data: &[u8]) -> Result<(), ChatControlError> {
    let mut out = io::stdout().lock();
    out.write_all(data)
        .and_then(|()| out.flush())
        .map_err(|_| ChatControlError::Closed)
}

#[cfg(windows)]
fn exchange(chat: &ChatCaller) -> Result<(), ChatControlError> {
    let proof = Zeroizing::new(chat.await_pair_proof()?);
    reply(&proof[..])?;
    chat.supply_peer(read::<32>()?)?;
    let ready = chat.await_ready()?;
    let view = ready.snapshot;
    if !view.muted
        || view.local == ready.peer
        || view.members.len() != 2
        || ![view.local, ready.peer].into_iter().all(|id| {
            view.members
                .iter()
                .any(|m| m.id == id && m.channel == view.channel && !m.name.is_empty())
        })
    {
        return Err(ChatControlError::Scope);
    }
    reply(b"R")?;
    if read::<1>()? != *b"G" {
        return Err(ChatControlError::Stopped);
    }
    chat.request_send("TS6 native Windows reply")?;
    let event = chat.await_outcome()?;
    if event.peer != ready.peer || event.received_text != "TS6 native Android check" {
        return Err(ChatControlError::InvalidMessage);
    }
    reply(b"V")?;
    if read::<1>()? != *b"F" {
        return Err(ChatControlError::Stopped);
    }
    Ok(())
}

#[cfg(windows)]
fn main() -> Result<(), ChatControlError> {
    if io::stdin().is_terminal()
        || io::stdout().is_terminal()
        || std::env::args_os().skip(1).collect::<Vec<_>>() != ["--isolated-android-chat"]
    {
        return Err(ChatControlError::Scope);
    }
    let size = usize::from(u16::from_le_bytes(read()?));
    if !(1..=1280).contains(&size) {
        return Err(ChatControlError::Scope);
    }
    let mut profile = Zeroizing::new(vec![0; size]);
    io::stdin()
        .read_exact(&mut profile)
        .map_err(|_| ChatControlError::Closed)?;
    let owner = Attempt::open_paired(&profile, PairSide::Windows).ok_or(ChatControlError::Scope)?;
    drop(profile);
    let result = owner
        .chat_caller()
        .ok_or(ChatControlError::Closed)
        .and_then(exchange);
    owner.request_stop();
    if owner.await_end() != End::Stopped {
        return Err(ChatControlError::Closed);
    }
    result?;
    reply(b"X")
}

#[cfg(not(windows))]
fn main() {
    std::process::exit(1);
}
