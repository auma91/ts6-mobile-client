//! Foreground Windows opening and opt-in disposable exchange. No credentials,
//! login or background work.
#![forbid(unsafe_code)]

use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    io::{self, IsTerminal, Read},
    num::NonZeroU64,
    process::ExitCode,
};
use ts6_connection_probe::{
    direct::MAX_REPLY,
    flow::foreground::{run, run_exchange, send_clientek, Stop},
    profile::{Profile, MAX_MANIFEST_BYTES},
};
use ts6_session::transport::Attempt;
use zeroize::Zeroizing;

const MAX_INPUT: usize = MAX_REPLY + MAX_MANIFEST_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Opening,
    Exchange,
    LocalExchange,
    LocalClientEk,
}

fn invocation(mut args: impl Iterator<Item = OsString>) -> Option<Mode> {
    let mode = match args.next()?.to_str()? {
        "--approved-opening" => Mode::Opening,
        "--approved-exchange" => Mode::Exchange,
        "--local-exchange" => Mode::LocalExchange,
        "--local-clientek" => Mode::LocalClientEk,
        _ => return None,
    };
    args.next().is_none().then_some(mode)
}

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

fn exchange_digest(profile_digest: &[u8; 32]) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"ts6-disposable-exchange-v1\n")
        .chain_update(profile_digest)
        .finalize()
        .into()
}

fn read_batch(mut input: impl Read, bytes: &mut [u8; MAX_INPUT + 1]) -> Option<(&[u8], &[u8])> {
    let mut used = 0;
    loop {
        match input.read(&mut bytes[used..]) {
            Ok(0) => break,
            Ok(n) if n <= MAX_INPUT - used => used += n,
            _ => return None,
        }
    }
    let bytes = &bytes[..used];
    let end = bytes.windows(3).position(|w| w == b"\n.\n")?;
    Some(bytes.split_at(end + 3))
}

// This mode has no operation callback, credential or path into live I/O.
fn check_local(input: impl Read) -> u8 {
    let mut bytes = Zeroizing::new([0; MAX_INPUT + 1]);
    let Some((answers, manifest)) = read_batch(input, &mut bytes) else {
        return 2;
    };
    let Some(destination) = ts6_connection_probe::direct::select_answer(answers) else {
        return 10;
    };
    match Profile::preflight_local_config(manifest, destination) {
        Ok(()) => {
            eprintln!("Profile structure and destination match. No traffic or trust decision.");
            0
        }
        Err(reason) => {
            eprintln!("Local profile rejected ({reason:?}). No traffic.");
            9
        }
    }
}

fn execute(
    input: impl Read,
    mode: Mode,
    profile_approval: Option<&str>,
    exchange_approval: Option<&str>,
) -> u8 {
    // The trusted foreground launcher owns both the direct route and the
    // verified private profile for this explicit operation, never a digest
    // supplied by or derived from an untrusted input stream.
    let approval = if matches!(mode, Mode::LocalExchange | Mode::LocalClientEk) {
        None
    } else {
        let Some(digest) = profile_approval.and_then(receipt) else {
            eprintln!("Independent Windows profile approval required. No opening sent.");
            return 8;
        };
        if mode == Mode::Exchange
            && exchange_approval.and_then(receipt) != Some(exchange_digest(&digest))
        {
            eprintln!("Independent Windows exchange approval required. No opening sent.");
            return 8;
        }
        Some(digest)
    };
    let mut bytes = Zeroizing::new([0; MAX_INPUT + 1]);
    let Some((answers, manifest)) = read_batch(input, &mut bytes) else {
        return 2;
    };
    let parsed = match approval {
        Some(digest) => Profile::parse(manifest, &digest),
        None => {
            let Some(destination) = ts6_connection_probe::direct::select_answer(answers) else {
                return 10;
            };
            if mode == Mode::LocalClientEk {
                Profile::from_local_clientek(manifest, destination)
            } else {
                Profile::from_local_config(manifest, destination)
            }
        }
    };
    let profile = match parsed {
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
    let endpoint = profile.endpoint();
    let approved = |id, route| id == attempt && route == endpoint;
    let operation = match mode {
        Mode::Opening => "Opening",
        Mode::Exchange | Mode::LocalExchange => "Exchange",
        Mode::LocalClientEk => {
            return match send_clientek(&profile, answers, attempt, &approved) {
                Ok(()) => {
                    eprintln!("Disposable clientek sent. Fresh peer proof required. No login.");
                    19
                }
                Err(reason) => {
                    eprintln!("Disposable clientek stopped ({reason:?}). No login.");
                    13
                }
            };
        }
    };
    let mut progress = |stage| eprintln!("{operation} stage {stage:?}");
    let stop = if mode == Mode::Opening {
        run(&profile, answers, attempt, &approved, &mut progress)
    } else {
        run_exchange(&profile, answers, attempt, &approved, &mut progress)
    };
    // Fixed enums only. No OS errors, route, profile, or remote-controlled text.
    eprintln!("{operation} stopped ({stop:?}). No authenticated login.");
    match stop {
        Stop::Route => 10,
        Stop::Configuration(_) => 11,
        Stop::Socket => 12,
        Stop::Setup(_) => 13,
        Stop::PossessionUnconfirmed => 14,
        Stop::SessionKeyConfirmed => 15,
    }
}

#[path = "live/challenge.rs"]
mod challenge;

fn main() -> ExitCode {
    if !cfg!(windows) {
        return ExitCode::from(1);
    }
    if std::env::args_os()
        .skip(1)
        .eq([OsString::from("--check-local-profile")])
    {
        if io::stdin().is_terminal() {
            return ExitCode::from(1);
        }
        return ExitCode::from(check_local(io::stdin().lock()));
    }
    let disposable = std::env::args_os()
        .skip(1)
        .eq([OsString::from("--local-disposable")]);
    if disposable
        || std::env::args_os()
            .skip(1)
            .eq([OsString::from("--local-challenge")])
    {
        if io::stdin().is_terminal() {
            return ExitCode::from(1);
        }
        return ExitCode::from(challenge::run(io::stdin().lock(), disposable));
    }
    let Some(mode) = invocation(std::env::args_os().skip(1)) else {
        return ExitCode::from(1);
    };
    if io::stdin().is_terminal() {
        return ExitCode::from(1);
    }
    let profile_approval = match mode {
        Mode::LocalExchange | Mode::LocalClientEk => None,
        _ => std::env::var("TS6_APPROVED_PROFILE_SHA256").ok(),
    };
    let exchange_approval = match mode {
        Mode::Opening | Mode::LocalExchange | Mode::LocalClientEk => None,
        Mode::Exchange => std::env::var("TS6_APPROVED_EXCHANGE_SHA256").ok(),
    };
    ExitCode::from(execute(
        io::stdin().lock(),
        mode,
        profile_approval.as_deref(),
        exchange_approval.as_deref(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILE_RECEIPT: &str =
        "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const EXCHANGE_RECEIPT: &str =
        "94a6affd8babf3acafd60c02f55bc8065a6767a867738b3720b850dddf265492";
    const HEX_TEXT_RECEIPT: &str =
        "fd5f46c07e21bf4fe984295fcd3ff92a54d24d142a53d52ed2468599a122257e";

    #[test]
    fn local_profile_check_cannot_select_a_live_operation() {
        for switches in [
            &["--check-local-profile"][..],
            &["--local-exchange", "--check-local-profile"],
            &["--local-clientek", "--check-local-profile"],
            &["--check-local-profile", "--approved-exchange"],
        ] {
            assert_eq!(
                invocation(switches.iter().copied().map(OsString::from)),
                None
            );
        }
        assert_eq!(check_local(io::repeat(b'x')), 2);
        assert_eq!(check_local(&b"0\n1 192.0.2.1\n.\n"[..]), 10);
        assert_eq!(
            check_local(
                &b"9987\n1 192.0.2.1\n.\nts6-profile-v1\nendpoint=192.0.2.1:9987\nos=Windows\n"[..]
            ),
            9
        );
    }

    #[test]
    fn local_exchange_still_rejects_missing_profile_and_invalid_route_before_io() {
        for (input, code) in [
            (b"9987\n1 192.0.2.1\n.\n".as_slice(), 9),
            (b"9987\n1 192.0.2.1\n.\nunsupported", 9),
            (b"0\n1 192.0.2.1\n.\nunsupported", 10),
            (b"9987\n1 192.0.2.1\n", 2),
        ] {
            assert_eq!(execute(input, Mode::LocalExchange, None, None), code);
            assert_eq!(execute(input, Mode::LocalClientEk, None, None), code);
        }
    }

    #[test]
    fn accepts_only_one_exact_switch() {
        for (args, mode) in [
            (&["--approved-opening"][..], Some(Mode::Opening)),
            (&["--approved-exchange"][..], Some(Mode::Exchange)),
            (&["--local-exchange"][..], Some(Mode::LocalExchange)),
            (&["--local-clientek"][..], Some(Mode::LocalClientEk)),
            (&["--local-clientek", "--local-exchange"][..], None),
            (&["--local-disposable", "--local-clientek"][..], None),
            (&["--local-clientek", "--local-clientek"][..], None),
            (&["--local-exchange", "--approved-opening"][..], None),
            (&[][..], None),
            (&["--approved-exchange="][..], None),
            (&["--APPROVED-EXCHANGE"][..], None),
            (&["--approved-opening", "--approved-exchange"][..], None),
            (&["--approved-exchange", "--approved-opening"][..], None),
            (&["--approved-exchange", "--approved-exchange"][..], None),
        ] {
            assert_eq!(invocation(args.iter().copied().map(OsString::from)), mode);
        }
    }

    #[test]
    fn requires_independent_canonical_receipt_and_eof_within_bounds() {
        for bad in ["", &"f".repeat(63), &"A".repeat(64), &"0".repeat(65)] {
            assert_eq!(execute(io::empty(), Mode::Opening, Some(bad), None), 8);
        }
        let digest = "0".repeat(64);
        assert_eq!(
            execute(&b"1\n1 127.0.0.1\n.\n"[..], Mode::Opening, None, None),
            8
        );
        assert_eq!(
            execute(io::repeat(b'x'), Mode::Opening, Some(&digest), None),
            2
        );
        assert_eq!(
            execute(
                &b"9987\n1 127.0.0.1\n"[..],
                Mode::Opening,
                Some(&digest),
                None
            ),
            2
        );
        assert_eq!(
            execute(
                &b"9987\n1 127.0.0.1\n.\nunapproved"[..],
                Mode::Opening,
                Some(&digest),
                None,
            ),
            9
        );
    }

    #[test]
    fn rejects_missing_malformed_and_mismatched_exchange_receipts_before_reading() {
        struct Unreadable;
        impl Read for Unreadable {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                panic!("approval denial must precede input reads");
            }
        }

        let uppercase_exchange = EXCHANGE_RECEIPT.to_ascii_uppercase();
        let other_profile = "0".repeat(64);
        for (profile, exchange) in [
            (None, Some(EXCHANGE_RECEIPT)),
            (Some("malformed"), Some(EXCHANGE_RECEIPT)),
            (Some(PROFILE_RECEIPT), None),
            (Some(PROFILE_RECEIPT), Some(PROFILE_RECEIPT)),
            (Some(PROFILE_RECEIPT), Some(HEX_TEXT_RECEIPT)),
            (Some(PROFILE_RECEIPT), Some(&EXCHANGE_RECEIPT[..63])),
            (Some(PROFILE_RECEIPT), Some(uppercase_exchange.as_str())),
            (Some(other_profile.as_str()), Some(EXCHANGE_RECEIPT)),
        ] {
            assert_eq!(execute(Unreadable, Mode::Exchange, profile, exchange), 8);
        }
    }

    #[test]
    fn exchange_receipt_uses_binary_digest_and_still_requires_the_exact_manifest() {
        let profile_digest = receipt(PROFILE_RECEIPT).unwrap();
        assert_eq!(
            Some(exchange_digest(&profile_digest)),
            receipt(EXCHANGE_RECEIPT)
        );
        assert_eq!(
            execute(
                &b"9987\n1 127.0.0.1\n.\nunapproved"[..],
                Mode::Exchange,
                Some(PROFILE_RECEIPT),
                Some(EXCHANGE_RECEIPT),
            ),
            9
        );
    }
}
