//! Offline address checks and coordinator-only synthetic exchange.
#![forbid(unsafe_code)]

#[path = "connect/address_check.rs"]
mod address_check;
#[path = "../tests/support/mod.rs"]
mod support;

use std::{
    cell::Cell,
    ffi::OsString,
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    num::NonZeroU64,
    process::ExitCode,
    task::Poll,
    thread,
    time::{Duration, Instant},
};
use support::*;
use ts6_connection_probe::{
    flow::{Cause, Config, Flow, FlowError, Stage},
    AckConfig, Inputs,
};
use ts6_peer_proof::{ActiveSetup, Error};
use ts6_session::{
    ports::Clock,
    transport::{Attempt, Failure},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Cancel,
    Timeout,
    Recover,
    WrongPin,
}

#[derive(PartialEq, Eq)]
enum Command {
    Loopback(Mode),
    CheckAddress,
    PreviewAnswers,
    PrepareOpening,
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Option<Command> {
    let Some(flag) = args.next() else {
        return Some(Command::Loopback(Mode::Normal));
    };
    if args.next().is_some() {
        return None;
    }
    let mode = match flag.to_str()? {
        "--check-address" => return Some(Command::CheckAddress),
        "--preview-answers" => return Some(Command::PreviewAnswers),
        "--prepare-opening" => return Some(Command::PrepareOpening),
        "--cancel" => Mode::Cancel,
        "--timeout" => Mode::Timeout,
        "--recover" => Mode::Recover,
        "--wrong-pin" => Mode::WrongPin,
        _ => return None,
    };
    Some(Command::Loopback(mode))
}

#[derive(Clone, Copy)]
struct Monotonic(Instant);

impl Clock for Monotonic {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
    }
}

// Public synthetic hello data only. Recovery runs exactly one new attempt.
fn nonce(attempt: Attempt) -> [u8; 4] {
    let mut bytes = RANDOM;
    bytes[0] ^= attempt.epoch.get() as u8;
    bytes
}

#[derive(PartialEq, Eq)]
enum Request {
    Hello,
    Echo,
    Step4,
    FirstAck,
    LastAck,
    Done,
}

struct Peer {
    client: SocketAddr,
    request: Request,
    nonce: [u8; 4],
    frames: [Vec<u8>; 2],
    last_exchange: Option<(Vec<u8>, Vec<u8>)>,
    withheld_cookie: bool,
}

impl Peer {
    // Inspect at most one packet per turn. Reply only to the preselected
    // client port, never to an address learned from an incoming packet.
    fn poll(&mut self, server: &UdpSocket, silent: bool) -> Result<(), &'static str> {
        let mut buffer = [0; 1024];
        let packet = match server.recv_from(&mut buffer) {
            Ok((len, source)) if source == self.client => &buffer[..len],
            Ok(_) => return Ok(()),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                return Ok(())
            }
            Err(_) => return Err("peer receive failed"),
        };
        let client = self.client;
        if let Some(reply) = self.reply(packet, silent)? {
            if server.send_to(reply, client).ok() != Some(reply.len()) {
                return Err("peer send failed");
            }
        }
        Ok(())
    }

    fn reply(&mut self, packet: &[u8], silent: bool) -> Result<Option<&[u8]>, &'static str> {
        // The client may have retransmitted before our reply was processed.
        // Resend only for a byte-identical copy, without advancing twice.
        if self
            .last_exchange
            .as_ref()
            .is_some_and(|(prior, _)| prior == packet)
        {
            return Ok(self
                .last_exchange
                .as_ref()
                .map(|(_, reply)| reply.as_slice()));
        }
        let header = packet.starts_with(b"TS3INIT1\0\x65\0\0\x08");
        let (next, reply) = match self.request {
            Request::Hello
                if header
                    && packet.len() == 34
                    && packet[17] == 0
                    && packet[22..26] == self.nonce =>
            {
                if silent {
                    self.withheld_cookie = true;
                    return Ok(None);
                }
                (Request::Echo, cookie(self.nonce))
            }
            Request::Echo
                if header
                    && packet.get(17) == Some(&2)
                    && packet[18..] == cookie(self.nonce)[12..] =>
            {
                (Request::Step4, challenge())
            }
            Request::Step4
                if header
                    && packet.len() > 314
                    && packet[17] == 4
                    && packet[18..250] == challenge()[12..]
                    && packet[314..].starts_with(b"clientinitiv alpha=") =>
            {
                (Request::FirstAck, std::mem::take(&mut self.frames[0]))
            }
            Request::FirstAck if valid_ack(packet, u16::MAX, FIRST_ID) => {
                (Request::LastAck, std::mem::take(&mut self.frames[1]))
            }
            Request::LastAck if valid_ack(packet, 0, FIRST_ID.wrapping_add(1)) => {
                self.request = Request::Done;
                return Ok(None);
            }
            _ => return Err("unexpected opening packet or invalid ACK"),
        };
        self.request = next;
        Ok(Some(&self.last_exchange.insert((packet.to_vec(), reply)).1))
    }
}

fn drive(
    flow: &mut Flow<'_, Monotonic>,
    server: &UdpSocket,
    attempt: Attempt,
    mode: Mode,
) -> Result<Result<(), FlowError>, &'static str> {
    let silent = matches!(mode, Mode::Timeout | Mode::Recover);
    let mut peer = None;
    let start = Instant::now();
    // Independent upper bound also covers a delayed final ACK.
    while start.elapsed() < Duration::from_millis(DEADLINE + 500) {
        let before = flow.stage();
        let result = flow.poll();
        if result.is_pending() && before == Stage::Bind {
            if mode == Mode::Cancel {
                flow.cancel();
                return match flow.poll() {
                    Poll::Ready(outcome) => Ok(outcome),
                    Poll::Pending => Err("cancellation failed"),
                };
            }
            let client = flow.opening_addr().map_err(|_| "client bind failed")?;
            if client.ip() != Ipv4Addr::LOCALHOST || client.port() == 0 {
                return Err("unexpected client binding");
            }
            peer = Some(Peer {
                client,
                request: Request::Hello,
                nonce: nonce(attempt),
                frames: frames(),
                last_exchange: None,
                withheld_cookie: false,
            });
        }
        if let Some(peer) = &mut peer {
            if result.is_pending() {
                peer.poll(server, silent)?;
            }
        }
        if let Poll::Ready(outcome) = result {
            if silent
                && matches!(
                    &outcome,
                    Err(FlowError {
                        cause: Cause::Transport(Failure::Timeout),
                        ..
                    })
                )
            {
                check_timeout(before, peer.as_ref())?;
            }
            if outcome.is_ok()
                || matches!(
                    &outcome,
                    Err(FlowError {
                        cause: Cause::Proof(Error::PinMismatch),
                        ..
                    })
                )
            {
                let peer = peer.as_mut().ok_or("missing peer")?;
                if peer.request != Request::LastAck && peer.request != Request::Done {
                    return Err("missing opening ACK");
                }
                while peer.request != Request::Done {
                    if start.elapsed() >= Duration::from_millis(DEADLINE + 500) {
                        return Err("missing final ACK");
                    }
                    peer.poll(server, false)?;
                    thread::sleep(Duration::from_millis(2));
                }
            }
            return Ok(outcome);
        }
        thread::sleep(flow.poll_after());
    }
    Err("fixture deadline exceeded")
}

fn check_timeout(stage: Stage, peer: Option<&Peer>) -> Result<(), &'static str> {
    if stage == Stage::Opening && peer.is_some_and(|peer| peer.withheld_cookie) {
        Ok(())
    } else {
        Err("timeout before observing opening hello")
    }
}

fn run(mode: Mode) -> Result<u8, &'static str> {
    let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| "peer bind failed")?;
    server
        .set_nonblocking(true)
        .map_err(|_| "peer setup failed")?;
    let endpoint = server
        .local_addr()
        .map_err(|_| "peer address unavailable")?;
    let attempt = Attempt {
        server: NonZeroU64::MIN,
        epoch: NonZeroU64::MIN,
    };
    let current = Cell::new(attempt);
    let pin = omega(PIN_SEED + u8::from(mode == Mode::WrongPin));
    let root = point(7);
    let build = build();
    let config = Config {
        endpoint,
        build: &build,
        inputs: Inputs {
            first_id: FIRST_ID,
            placeholder_key: KEY,
            placeholder_nonce: NONCE,
            pin: &pin,
            authorized_root: &root,
        },
        acks: AckConfig {
            first_ack_id: u16::MAX,
            client_id: 0x231,
        },
        approve: &|id, dest| (id == current.get() && dest == endpoint).then(|| nonce(id)),
        active: &|| {
            Some(ActiveSetup {
                attempt: current.get(),
                endpoint,
                unix_seconds: NOW,
            })
        },
    };
    let budget = if matches!(mode, Mode::Timeout | Mode::Recover) {
        250
    } else {
        DEADLINE
    };
    let mut flow = Flow::new(config, attempt, Monotonic(Instant::now()), budget);
    let mut outcome = drive(&mut flow, &server, attempt, mode)?;
    if mode == Mode::Recover
        && matches!(
            &outcome,
            Err(FlowError {
                stage: Stage::Opening,
                cause: Cause::Transport(Failure::Timeout),
            })
        )
    {
        let fresh = flow.retry(DEADLINE).ok_or("retry refused")?;
        current.set(fresh);
        println!("Opening timed out. Retrying once with a fresh epoch.");
        outcome = drive(&mut flow, &server, fresh, Mode::Normal)?;
    }
    match outcome {
        Ok(()) => {
            println!("Both ACKs checked. Disposable proof inspected locally.");
            Ok(0)
        }
        Err(error) => {
            eprintln!("{:?} failed ({:?})", error.stage, error.cause);
            Ok(match error.cause {
                Cause::Cancelled => 3,
                Cause::Transport(Failure::Timeout) => 4,
                Cause::Proof(Error::PinMismatch) => 5,
                _ => 1,
            })
        }
    }
}

fn main() -> ExitCode {
    let mode = match parse(std::env::args_os().skip(1)) {
        Some(Command::CheckAddress) => {
            let code = address_check::run(std::io::stdin().lock(), std::io::stdout().lock());
            return ExitCode::from(code);
        }
        Some(Command::PreviewAnswers) => {
            return if address_check::preview_answers(std::io::stdin().lock()).is_some() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
        Some(Command::PrepareOpening) => {
            return ExitCode::from(address_check::prepare(
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            ));
        }
        Some(Command::Loopback(mode)) => mode,
        None => {
            eprintln!("usage: connect [--check-address | --preview-answers | --prepare-opening | --cancel | --timeout | --recover | --wrong-pin]");
            return ExitCode::from(2);
        }
    };
    println!("Synthetic IPv4 loopback only. Trust unconfirmed. No login. No proof sent.");
    match run(mode) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("Fixture failed ({message})");
            ExitCode::FAILURE
        }
    }
}

#[test]
fn peer_replays_exact_retries_and_requires_evidence_of_cookie_loss() {
    let mut peer = Peer {
        client: (Ipv4Addr::LOCALHOST, 1).into(),
        request: Request::Hello,
        nonce: RANDOM,
        frames: [vec![], vec![]],
        last_exchange: None,
        withheld_cookie: false,
    };
    let mut hello = [0; 34];
    hello[..13].copy_from_slice(b"TS3INIT1\0\x65\0\0\x08");
    hello[22..26].copy_from_slice(&RANDOM);
    assert!(check_timeout(Stage::Resolve, None).is_err());
    assert!(check_timeout(Stage::Opening, Some(&peer)).is_err());
    assert_eq!(peer.reply(&hello, true), Ok(None));
    assert!(check_timeout(Stage::Opening, Some(&peer)).is_ok());
    assert!(check_timeout(Stage::Bind, Some(&peer)).is_err());
    for _ in 0..2 {
        assert_eq!(
            peer.reply(&hello, false),
            Ok(Some(cookie(RANDOM).as_slice()))
        );
        assert!(peer.request == Request::Echo);
    }
    hello[21] ^= 1;
    assert!(peer.reply(&hello, false).is_err());
    let mut echo = hello[..18].to_vec();
    echo[17] = 2;
    echo.extend_from_slice(&cookie(RANDOM)[12..]);
    for _ in 0..2 {
        assert_eq!(peer.reply(&echo, false), Ok(Some(challenge().as_slice())));
        assert!(peer.request == Request::Step4);
    }
}

#[test]
fn rejects_unknown_or_combined_options() {
    assert!(parse([OsString::from("--address")].into_iter()).is_none());
    assert!(parse(["--recover", "--timeout"].map(OsString::from).into_iter()).is_none());
    assert!(parse(
        ["--check-address", "--cancel"]
            .map(OsString::from)
            .into_iter()
    )
    .is_none());
    assert!(parse(
        ["--check-address", "server.example:9987"]
            .map(OsString::from)
            .into_iter()
    )
    .is_none());
    assert!(parse([OsString::from("server.example:9987")].into_iter()).is_none());
}

#[test]
fn address_check_is_opt_in() {
    assert!(
        parse([OsString::from("--prepare-opening")].into_iter()) == Some(Command::PrepareOpening)
    );
    for more in ["--recover", "--preview-answers", "server.example:9987"] {
        assert!(parse(["--prepare-opening", more].map(OsString::from).into_iter()).is_none());
    }
    assert!(parse(std::iter::empty()) == Some(Command::Loopback(Mode::Normal)));
    assert!(parse([OsString::from("--check-address")].into_iter()) == Some(Command::CheckAddress));
    assert!(parse([OsString::from("--resolve-address")].into_iter()).is_none());
    assert!(
        parse([OsString::from("--preview-answers")].into_iter()) == Some(Command::PreviewAnswers)
    );
    for extra in ["--check-address", "--recover", "server.example:9987"] {
        assert!(parse(["--preview-answers", extra].map(OsString::from).into_iter()).is_none());
    }
}

#[test]
#[ignore = "coordinator only: opens IPv4 loopback sockets"]
fn connection_modes() {
    for (mode, code) in [
        (Mode::Normal, 0),
        (Mode::Cancel, 3),
        (Mode::Timeout, 4),
        (Mode::Recover, 0),
        (Mode::WrongPin, 5),
    ] {
        assert_eq!(run(mode), Ok(code));
    }
}
