//! Foreground Windows opening only. No credentials, login or background work.
#![forbid(unsafe_code)]

use std::{
    io::{self, IsTerminal, Read},
    num::NonZeroU64,
    process::ExitCode,
};
use ts6_connection_probe::{
    direct::MAX_REPLY,
    flow::foreground::{run, Stop},
    profile::{Profile, MAX_MANIFEST_BYTES},
};
use ts6_session::transport::Attempt;
use zeroize::Zeroizing;

const SWITCH: &str = "--approved-opening";
const MAX_INPUT: usize = MAX_REPLY + MAX_MANIFEST_BYTES;

fn receipt(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    let mut digest = [0; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..][..2], 16).ok()?;
    }
    Some(digest)
}

fn execute(mut input: impl Read, approval: Option<&str>) -> u8 {
    let Some(digest) = approval.and_then(receipt) else {
        eprintln!("Independent Windows profile approval required. No opening sent.");
        return 8;
    };
    let mut bytes = Zeroizing::new([0; MAX_INPUT + 1]);
    let mut used = 0;
    loop {
        match input.read(&mut bytes[used..]) {
            Ok(0) => break,
            Ok(n) if used + n <= MAX_INPUT => used += n,
            _ => return 2,
        }
    }
    let bytes = &bytes[..used];
    let Some(end) = bytes.windows(3).position(|w| w == b"\n.\n") else {
        return 2;
    };
    let (answers, manifest) = bytes.split_at(end + 3);
    let profile = match Profile::parse(manifest, &digest) {
        Ok(profile) => profile,
        Err(reason) => {
            eprintln!("Windows profile rejected ({reason:?}). No opening sent.");
            return 9;
        }
    };
    // One process owns exactly one immutable attempt. Ctrl+C ends the owner.
    let attempt = Attempt {
        server: NonZeroU64::MIN,
        epoch: NonZeroU64::MIN,
    };
    let stop = run(
        &profile,
        answers,
        attempt,
        &|id, route| id == attempt && route == profile.endpoint(),
        &mut |stage| eprintln!("Opening stage {stage:?}"),
    );
    // Fixed enums only. No OS errors, route, profile, or remote-controlled text.
    eprintln!("Opening stopped ({stop:?}). No authenticated login.");
    match stop {
        Stop::Route => 10,
        Stop::Configuration(_) => 11,
        Stop::Socket => 12,
        Stop::Setup(_) => 13,
        Stop::PossessionUnconfirmed => 14,
    }
}

fn main() -> ExitCode {
    if !cfg!(windows) || !std::env::args_os().skip(1).eq([SWITCH]) || io::stdin().is_terminal() {
        return ExitCode::from(1);
    }
    let approval = std::env::var("TS6_APPROVED_PROFILE_SHA256").ok();
    ExitCode::from(execute(io::stdin().lock(), approval.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requires_independent_canonical_receipt_and_eof_within_bounds() {
        for bad in ["", &"f".repeat(63), &"A".repeat(64), &"0".repeat(65)] {
            assert_eq!(execute(io::empty(), Some(bad)), 8);
        }
        let digest = "0".repeat(64);
        assert_eq!(execute(&b"1\n1 127.0.0.1\n.\n"[..], None), 8);
        assert_eq!(execute(io::repeat(b'x'), Some(&digest)), 2);
        assert_eq!(execute(&b"9987\n1 127.0.0.1\n"[..], Some(&digest)), 2);
        assert_eq!(
            execute(&b"9987\n1 127.0.0.1\n.\nunapproved"[..], Some(&digest)),
            9
        );
    }
}
