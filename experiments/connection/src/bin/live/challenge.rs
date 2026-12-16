//! One bounded local opt-in. No profile, password, identity or step 4.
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
    transport::{init1::ChallengeOnly, Attempt, Failure},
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

pub(super) fn run(input: impl Read) -> u8 {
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
    let started = Instant::now();
    let outcome = exchange(peer, revision);
    eprintln!("Elapsed {} ms.", started.elapsed().as_millis());
    match outcome {
        Some(true) => {
            eprintln!("Challenge received. Peer unverified. No login.");
            16
        }
        Some(false) => {
            eprintln!("Challenge timeout. No login.");
            13
        }
        None => {
            eprintln!("Challenge stopped. No login.");
            12
        }
    }
}

fn exchange(peer: SocketAddr, revision: std::num::NonZeroU32) -> Option<bool> {
    let attempt = Attempt {
        server: NonZeroU64::MIN,
        epoch: NonZeroU64::MIN,
    };
    let clock = Timer(Instant::now());
    let preview = Direct::preview(attempt, peer, clock.clone(), WINDOW_MS).ok()?;
    let peer = preview.endpoint();
    // This project's own build timestamp. Never substitute another client's revision.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs()
        .try_into()
        .ok()?;
    let probe = preview.challenge_only(revision, now, os_nonce()?).ok()?;
    let socket = UdpSocket::bind(if peer.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
    .ok()?;
    socket.set_nonblocking(true).ok()?;
    socket.connect(peer).ok()?;
    exchange_datagrams(
        &clock,
        probe,
        attempt,
        peer,
        |packet| socket.recv_from(packet),
        |data| {
            if socket.peer_addr().ok()? != peer || socket.send(data).ok()? != data.len() {
                return None;
            }
            Some(())
        },
        || std::thread::sleep(Duration::from_millis(1)),
    )
}

fn exchange_datagrams(
    clock: &impl Clock,
    mut probe: ChallengeOnly<impl Clock>,
    attempt: Attempt,
    peer: SocketAddr,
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
                eprintln!(
                    "{}",
                    if step == 0 {
                        "Hello sent."
                    } else {
                        "Cookie echo sent."
                    }
                );
            }
        }
        match recv(&mut packet) {
            Ok((n, from)) => {
                if !received {
                    received = true;
                    eprintln!("{}", first_reply(&packet[..n]));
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
        eprintln!("No datagram received.");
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
    fn discards_prequeued_cookie_and_challenge_before_sending() {
        let peer = "192.0.2.40:9987".parse().unwrap();
        let attempt = Attempt {
            server: NonZeroU64::MIN,
            epoch: NonZeroU64::MIN,
        };
        let elapsed = Cell::new(0);
        let clock = TestClock(&elapsed);
        let nonce = [1, 2, 3, 4];
        let probe = Direct::preview(attempt, peer, clock, WINDOW_MS)
            .unwrap()
            .challenge_only(NonZeroU32::MIN, 1, nonce)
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
            probe,
            attempt,
            peer,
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
    assert_eq!(exchange(endpoint, std::num::NonZeroU32::MIN), Some(true));
    worker.join().unwrap();
}
