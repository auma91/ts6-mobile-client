//! One bounded local opt-in. No saved identity, proof, password or login.
use std::{
    io::{self, ErrorKind, Read},
    net::{SocketAddr, UdpSocket},
    num::NonZeroU64,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use ts6_connection_probe::{
    direct::{select_answer, Direct, MAX_REPLY},
    profile::os_nonce,
};
use ts6_session::{
    ports::Clock,
    transport::{init1::LocalOpening, Attempt, Failure},
};

const WINDOW_MS: u64 = 3000;
const MAX_DRAIN_RECEIVES: usize = 8;

#[derive(Clone)]
struct Timer(Instant);
impl Clock for Timer {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Complete,
    Timeout,
    PacketLimit,
}

// Only fixed messages from bounded state transitions. No output while
// holding a socket, even if the caller stops draining the stderr pipe.
type Progress = Vec<&'static str>;

pub(super) fn run(input: impl Read, disposable: bool) -> u8 {
    let mut batch = Vec::new();
    if input
        .take((MAX_REPLY + 1) as u64)
        .read_to_end(&mut batch)
        .is_err()
    {
        return 2;
    }
    let Some(peer) = select_answer(&batch) else {
        return 10;
    };
    let Some(revision) = option_env!("TS6_LOCAL_BUILD_EPOCH").and_then(|s| s.parse().ok()) else {
        eprintln!("Local build revision unavailable. No traffic.");
        return 11;
    };
    let clock = Timer(Instant::now());
    let mut progress = Progress::new();
    let outcome = exchange(peer, revision, disposable, &mut progress, &clock);
    let elapsed = clock.now_ms();
    for event in progress {
        eprintln!("{event}");
    }
    eprintln!("Elapsed {elapsed} ms.");
    match outcome {
        Some(Outcome::Complete) if disposable => {
            eprintln!("Expansion parsed. Peer unverified. No login.");
            17
        }
        Some(Outcome::Complete) => {
            eprintln!("Challenge received. Peer unverified. No login.");
            16
        }
        Some(Outcome::PacketLimit) => {
            eprintln!("Expansion receive limit reached. No login.");
            18
        }
        Some(Outcome::Timeout) => {
            eprintln!("Opening timeout. No login.");
            13
        }
        None => {
            eprintln!("Opening stopped. No login.");
            12
        }
    }
}

fn exchange(
    peer: SocketAddr,
    revision: std::num::NonZeroU32,
    disposable: bool,
    progress: &mut Progress,
    clock: &Timer,
) -> Option<Outcome> {
    let outcome = exchange_until(peer, revision, disposable, progress, clock);
    finish_before_deadline(clock, outcome)
}

fn finish_before_deadline(clock: &impl Clock, outcome: Option<Outcome>) -> Option<Outcome> {
    if clock.now_ms() >= WINDOW_MS {
        Some(Outcome::Timeout)
    } else {
        outcome
    }
}

fn exchange_until(
    peer: SocketAddr,
    revision: std::num::NonZeroU32,
    disposable: bool,
    progress: &mut Progress,
    clock: &Timer,
) -> Option<Outcome> {
    let attempt = Attempt {
        server: NonZeroU64::MIN,
        epoch: NonZeroU64::MIN,
    };
    let preview = Direct::preview_until(attempt, peer, clock.clone(), WINDOW_MS).ok()?;
    let peer = preview.endpoint();
    // This project's own build timestamp. Never substitute another client's revision.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs()
        .try_into()
        .ok()?;
    let mut probe = preview.local_opening(revision, now, os_nonce()?).ok()?;
    let socket = UdpSocket::bind(if peer.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
    .ok()?;
    socket.set_nonblocking(true).ok()?;
    socket.connect(peer).ok()?;
    let accepted = exchange_datagrams(
        clock,
        &mut probe,
        (attempt, peer),
        progress,
        |packet| socket.recv_from(packet),
        |data| {
            if socket.peer_addr().ok()? != peer
                || clock.now_ms() >= WINDOW_MS
                || socket.send(data).ok()? != data.len()
            {
                return None;
            }
            Some(())
        },
        || std::thread::sleep(Duration::from_millis(1)),
    )?;
    if !accepted || !disposable {
        return Some(if accepted {
            Outcome::Complete
        } else {
            Outcome::Timeout
        });
    }
    progress.push("Challenge accepted.");
    expansion_result(expand(probe, attempt, peer, &socket, clock, progress))
}

fn expansion_result(result: Result<Outcome, Failure>) -> Option<Outcome> {
    match result {
        Err(Failure::Timeout) => Some(Outcome::Timeout),
        other => other.ok(),
    }
}

fn exchange_datagrams(
    clock: &impl Clock,
    probe: &mut LocalOpening<impl Clock>,
    (attempt, peer): (Attempt, SocketAddr),
    progress: &mut Progress,
    mut recv: impl FnMut(&mut [u8]) -> io::Result<(usize, SocketAddr)>,
    mut send: impl FnMut(&[u8]) -> Option<()>,
    mut idle: impl FnMut(),
) -> Option<bool> {
    let mut packet = [0; 65536];
    let mut received = false;
    let mut sent = [false; 2];
    while clock.now_ms() < WINDOW_MS {
        let offer = match probe.outbound() {
            Ok(data) => data,
            Err(Failure::Timeout) => break,
            Err(_) => return None,
        };
        if let Some((target, data)) = offer {
            // A repeat offer never shortens the receive window or triggers a resend.
            let step = match data.get(17)? {
                0 => 0,
                2 => 1,
                _ => return None,
            };
            if target != peer {
                return None;
            }
            if !sent[step] {
                match drain_before_send(clock, || recv(&mut packet)) {
                    Ok(()) => {}
                    Err(Failure::Timeout) => break,
                    Err(_) => return None,
                }
                send(data)?;
                sent[step] = true;
                progress.push(if step == 0 {
                    "Hello sent."
                } else {
                    "Cookie echo sent."
                });
            }
        }
        match recv(&mut packet) {
            Ok((n, from)) => {
                if !received {
                    received = true;
                    progress.push(first_reply(&packet[..n]));
                }
                match probe.receive(attempt, from, &packet[..n]) {
                    Ok(true) => return Some(true),
                    Ok(false) => {}
                    Err(Failure::Timeout) => break,
                    Err(_) => return None,
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => idle(),
            Err(_) => return None,
        }
    }
    if !received {
        progress.push("No datagram received.");
    }
    Some(false)
}

fn drain_before_send(
    clock: &impl Clock,
    mut recv: impl FnMut() -> io::Result<(usize, SocketAddr)>,
) -> Result<(), Failure> {
    // The codec advances on offer. Discard queued datagrams until an empty
    // queue is observed before the actual send, within the original deadline.
    for _ in 0..MAX_DRAIN_RECEIVES {
        if clock.now_ms() >= WINDOW_MS {
            return Err(Failure::Timeout);
        }
        let received = recv();
        if clock.now_ms() >= WINDOW_MS {
            return Err(Failure::Timeout);
        }
        match received {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
            Err(_) => return Err(Failure::Lost),
        }
    }
    Err(Failure::Lost)
}

// Report only a fixed shape category, never untrusted bytes or identifiers.
fn first_reply(bytes: &[u8]) -> &'static str {
    if !bytes.starts_with(b"TS3INIT1") {
        return "Other envelope.";
    }
    if bytes.len() < 12 {
        return "Short Init1.";
    }
    if bytes[11] == 0x7f {
        return "Init1 reset.";
    }
    if bytes[11] != 1 || bytes.len() != 32 {
        return "Other Init1 step or size.";
    }
    match (&bytes[8..10], bytes[10]) {
        ([0, 101], 8) => "Cookie envelope.",
        ([0, 101], 0x88) => "Flagged cookie envelope.",
        (_, 8) => "Different cookie packet ID.",
        (_, 0x88) => "Flagged cookie and different ID.",
        _ => "Other cookie header.",
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        collections::VecDeque,
        num::NonZeroU32,
    };

    #[derive(Clone, Copy)]
    struct TestClock<'a>(&'a Cell<u64>);

    impl Clock for TestClock<'_> {
        fn now_ms(&self) -> u64 {
            self.0.get()
        }
    }

    #[test]
    fn delayed_preview_never_rebases_the_original_cutoff() {
        let elapsed = Cell::new(500);
        let clock = TestClock(&elapsed);
        let peer = "192.0.2.40:9987".parse().unwrap();
        let attempt = Attempt {
            server: NonZeroU64::MIN,
            epoch: NonZeroU64::MIN,
        };
        let preview = Direct::preview_until(attempt, peer, clock, WINDOW_MS).unwrap();
        let mut opening = preview
            .local_opening(NonZeroU32::MIN, 1, [1, 2, 3, 4])
            .unwrap();
        elapsed.set(WINDOW_MS - 1);
        assert_eq!(
            finish_before_deadline(&clock, Some(Outcome::Complete)),
            Some(Outcome::Complete)
        );
        elapsed.set(WINDOW_MS);
        assert!(matches!(opening.outbound(), Err(Failure::Timeout)));
        assert_eq!(
            finish_before_deadline(&clock, Some(Outcome::Complete)),
            Some(Outcome::Timeout)
        );
        assert!(matches!(
            Direct::preview_until(attempt, peer, clock, WINDOW_MS),
            Err(Failure::Timeout)
        ));
    }

    #[test]
    fn discards_prequeued_cookie_and_challenge_before_sending() {
        let peer = "192.0.2.40:9987".parse().unwrap();
        let attempt = Attempt {
            server: NonZeroU64::MIN,
            epoch: NonZeroU64::MIN,
        };
        let elapsed = Cell::new(0);
        let clock = TestClock(&elapsed);
        let nonce = [1, 2, 3, 4];
        let mut probe = Direct::preview(attempt, peer, clock, WINDOW_MS)
            .unwrap()
            .local_opening(NonZeroU32::MIN, 1, nonce)
            .unwrap();
        let mut cookie = [0; 32];
        cookie[..12].copy_from_slice(b"TS3INIT1\x00\x65\x08\x01");
        cookie[28..].copy_from_slice(&[4, 3, 2, 1]);
        let mut challenge = [0; 244];
        challenge[..12].copy_from_slice(b"TS3INIT1\x00\x65\x08\x03");
        challenge[139] = 7;
        let queue = RefCell::new(VecDeque::from([cookie.as_slice()]));
        let mut steps = Vec::new();

        let outcome = exchange_datagrams(
            &clock,
            &mut probe,
            (attempt, peer),
            &mut Progress::new(),
            |packet| {
                let bytes = queue
                    .borrow_mut()
                    .pop_front()
                    .ok_or(ErrorKind::WouldBlock)?;
                packet[..bytes.len()].copy_from_slice(bytes);
                Ok((bytes.len(), peer))
            },
            |data| {
                assert!(queue.borrow().is_empty(), "queued before step {}", data[17]);
                steps.push((data[17], clock.now_ms()));
                Some(())
            },
            || {
                let next = clock.now_ms() + 1;
                elapsed.set(next);
                match next {
                    1150 => queue
                        .borrow_mut()
                        .extend([cookie.as_slice(), challenge.as_slice()]),
                    2999 => queue.borrow_mut().push_back(challenge.as_slice()),
                    _ => {}
                }
            },
        );

        assert_eq!(outcome, Some(true));
        assert_eq!(steps, [(0, 0), (2, 1150)]);
        assert_eq!(elapsed.get(), 2999);
    }

    #[test]
    fn drain_requires_an_empty_queue_within_the_original_deadline() {
        let elapsed = Cell::new(0);
        let clock = TestClock(&elapsed);
        let peer = "192.0.2.40:9987".parse().unwrap();
        let mut reads = 0;
        assert_eq!(
            drain_before_send(&clock, || {
                reads += 1;
                Ok((0, peer))
            }),
            Err(Failure::Lost)
        );
        assert_eq!(reads, MAX_DRAIN_RECEIVES);

        elapsed.set(WINDOW_MS - 1);
        assert_eq!(
            drain_before_send(&clock, || {
                elapsed.set(WINDOW_MS);
                Err(ErrorKind::WouldBlock.into())
            }),
            Err(Failure::Timeout)
        );
    }
}

#[cfg(test)]
#[test]
#[ignore = "coordinator-only synthetic UDP loopback"]
fn delayed_cookie_after_retry_still_completes_without_duplicates() {
    let server = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let endpoint = server.local_addr().unwrap();
    let worker = std::thread::spawn(move || {
        let mut buf = [0; 512];
        let (n, from) = server.recv_from(&mut buf).unwrap();
        assert_eq!((n, buf[17]), (34, 0));
        let mut cookie = [0u8; 32];
        cookie[..12].copy_from_slice(b"TS3INIT1\x00\x65\x08\x01");
        cookie[28..].copy_from_slice(&buf[22..26]);
        cookie[28..].reverse();
        server.send_to(b"noise", from).unwrap();
        std::thread::sleep(Duration::from_millis(1150));
        server.send_to(&cookie, from).unwrap();
        assert_eq!(server.recv_from(&mut buf).unwrap(), (38, from));
        assert_eq!(buf[17], 2);
        let mut challenge = [0; 244];
        challenge[..12].copy_from_slice(b"TS3INIT1\x00\x65\x08\x03");
        challenge[139] = 7;
        std::thread::sleep(Duration::from_millis(1100));
        server.send_to(&challenge, from).unwrap();
        server.set_nonblocking(true).unwrap();
        assert_eq!(
            server.recv_from(&mut buf).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
    });
    assert_eq!(
        exchange(
            endpoint,
            std::num::NonZeroU32::MIN,
            false,
            &mut Progress::new(),
            &Timer(Instant::now())
        ),
        Some(Outcome::Complete)
    );
    worker.join().unwrap();
}

fn expand(
    probe: ts6_session::transport::init1::LocalOpening<Timer>,
    attempt: Attempt,
    peer: SocketAddr,
    socket: &UdpSocket,
    clock: &Timer,
    progress: &mut Progress,
) -> Result<Outcome, Failure> {
    let packet = &mut [0; 65536];
    use std::task::Poll;
    use ts6_command_frames::opening::{OpeningEvent, OpeningWithAcks};
    let mut puzzle = probe.into_puzzle()?;
    let solved = loop {
        if clock.now_ms() >= WINDOW_MS {
            return Ok(Outcome::Timeout);
        }
        if let Poll::Ready(result) = puzzle.poll(64) {
            break result?;
        }
    };
    let mut response = solved.into_response(attempt, peer, &mut ts6_peer_proof::OsDisposable)?;
    let (to, bytes) = response.first(attempt, peer)?;
    let send = |data: &[u8]| {
        if socket.peer_addr().map_err(|_| Failure::Lost)? != peer {
            return Err(Failure::Endpoint);
        }
        if clock.now_ms() >= WINDOW_MS {
            return Err(Failure::Timeout);
        }
        if socket.send(data).map_err(|_| Failure::Lost)? != data.len() {
            return Err(Failure::Lost);
        }
        Ok(())
    };
    if to != peer {
        return Err(Failure::Endpoint);
    }
    drain_before_send(clock, || socket.recv_from(packet))?;
    send(bytes)?;
    progress.push("Disposable step 4 sent.");
    // Public pre-key framing only. No key derivation or pin enrollment.
    let mut receiver = OpeningWithAcks::new(0, 0, 0, *br"c:\windows\syste", *br"m\firewall32.cpl");
    let mut packets = 0;
    while clock.now_ms() < WINDOW_MS {
        if packets == 34 {
            return Ok(Outcome::PacketLimit);
        }
        let (n, from) = match socket.recv_from(packet) {
            Ok(pair) => pair,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            Err(_) => return Err(Failure::Lost),
        };
        if clock.now_ms() >= WINDOW_MS {
            break;
        }
        packets += 1;
        // A pre-key ACK cannot establish peer identity or advance either
        // sequence. Discard it as bounded noise without touching framing.
        if from != peer
            || n == 0
            || n > 2048
            || packet[..n].starts_with(b"TS3INIT1")
            || ts6_connection_probe::pre_key_ack(&packet[..n])
        {
            continue;
        }
        let (event, ack) = receiver.receive(&packet[..n]).map_err(|_| {
            progress.push("Opening frame rejected.");
            Failure::Protocol
        })?;
        send(ack.as_bytes())?;
        progress.push("Opening fragment acknowledged.");
        if let OpeningEvent::Complete(command) = event {
            let expansion = response
                .into_expansion(attempt, from, command.as_bytes())
                .inspect_err(|error| {
                    if *error == Failure::Protocol {
                        progress.push("Expansion fields rejected.");
                    }
                })?;
            let inputs = expansion.inputs(attempt, from)?;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| Failure::Timeout)?
                .as_secs();
            use ts6_peer_proof::{inspect_untrusted_encoding, Error};
            let diagnostic = match inspect_untrusted_encoding(
                &inputs.omega,
                &inputs.proof,
                &inputs.license,
                now,
            ) {
                Ok(()) => "Expansion encodings supported. No trust decision.",
                Err(Error::InvalidKey) => "Unsupported server key encoding.",
                Err(Error::InvalidSignature) => "Unsupported signature encoding.",
                Err(Error::InvalidPoint) => "Unsupported license point.",
                Err(Error::InvalidWindow) => "License window outside local clock.",
                Err(_) => "Unsupported license encoding.",
            };
            expansion.inputs(attempt, from)?;
            progress.push(diagnostic);
            return Ok(Outcome::Complete);
        }
    }
    Ok(Outcome::Timeout)
}

#[cfg(test)]
#[test]
fn timeout_inside_a_disposable_operation_survives_the_cli_boundary() {
    assert_eq!(
        expansion_result(Err(Failure::Timeout)),
        Some(Outcome::Timeout)
    );
    assert_eq!(expansion_result(Err(Failure::Protocol)), None);
    assert_eq!(expansion_result(Err(Failure::Lost)), None);
}

#[cfg(test)]
#[test]
#[ignore = "coordinator-only synthetic UDP loopback"]
fn disposable_expansion_stops_after_two_acks() {
    expansion_case(false, Outcome::Complete);
}

#[cfg(test)]
#[test]
#[ignore = "coordinator-only synthetic UDP loopback"]
fn early_ack_flood_exhausts_receive_budget_without_timeout() {
    expansion_case(true, Outcome::PacketLimit);
}

#[cfg(test)]
fn expansion_case(flood: bool, expected: Outcome) {
    use aes::Aes128;
    use eax::{
        aead::{consts::U8, AeadInPlace, KeyInit},
        Eax,
    };
    let server = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let peer = server.local_addr().unwrap();
    let worker = std::thread::spawn(move || {
        let mut buf = [0; 1024];
        let (n, from) = server.recv_from(&mut buf).unwrap();
        assert_eq!((n, buf[17]), (34, 0));
        let mut cookie = [0; 32];
        cookie[..12].copy_from_slice(b"TS3INIT1\x00\x65\x88\x01");
        cookie[28..].copy_from_slice(&buf[22..26]);
        cookie[28..].reverse();
        server.send_to(&cookie, from).unwrap();
        assert_eq!(server.recv_from(&mut buf).unwrap(), (38, from));
        let mut work = [0; 244];
        work[..12].copy_from_slice(b"TS3INIT1\x00\x65\x88\x03");
        work[139] = 7;
        server.send_to(&work, from).unwrap();
        let (n, source) = server.recv_from(&mut buf).unwrap();
        assert_eq!(source, from);
        assert_eq!(buf[17], 4);
        assert!(buf[314..n].starts_with(b"clientinitiv alpha="));
        let mut early = [0; 13];
        early[10] = 6;
        if flood {
            for _ in 0..34 {
                server.send_to(&early, from).unwrap();
            }
            return;
        }
        server.send_to(&work, from).unwrap();
        server.send_to(&early, from).unwrap();
        let cipher = Eax::<Aes128, U8>::new_from_slice(br"c:\windows\syste").unwrap();
        let data = format!(
            "initivexpand2 l=AQ== optional beta={} proof=Aw== omega=Ag==",
            "A".repeat(72)
        );
        for (id, part) in [&data.as_bytes()[..18], &data.as_bytes()[18..]]
            .into_iter()
            .enumerate()
        {
            let header = [0, id as u8, 0x12];
            let mut body = part.to_vec();
            let tag = cipher
                .encrypt_in_place_detached(br"m\firewall32.cpl".into(), &header, &mut body)
                .unwrap();
            server
                .send_to(&[tag.as_slice(), &header, &body].concat(), from)
                .unwrap();
            assert_eq!(server.recv_from(&mut buf).unwrap(), (15, from));
            assert_eq!(&buf[8..13], &[0, id as u8, 0, 0, 6]);
        }
        server.set_nonblocking(true).unwrap();
        assert_eq!(
            server.recv_from(&mut buf).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
    });
    let mut progress = Progress::new();
    assert_eq!(
        exchange(
            peer,
            std::num::NonZeroU32::MIN,
            true,
            &mut progress,
            &Timer(Instant::now())
        ),
        Some(expected)
    );
    assert_eq!(
        progress
            .iter()
            .filter(|event| **event == "Disposable step 4 sent.")
            .count(),
        1
    );
    assert_eq!(
        progress
            .iter()
            .filter(|event| **event == "Opening fragment acknowledged.")
            .count(),
        if flood { 0 } else { 2 }
    );
    assert_eq!(
        progress.contains(&"Unsupported server key encoding."),
        !flood
    );
    worker.join().unwrap();
}
