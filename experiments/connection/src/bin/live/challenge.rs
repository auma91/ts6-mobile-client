//! One bounded local opt-in. No profile, password, identity or step 4.
use std::{
    io::{ErrorKind, Read},
    net::{SocketAddr, UdpSocket},
    num::NonZeroU64,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use ts6_connection_probe::{
    direct::{select_answer, Direct, MAX_REPLY},
    profile::os_nonce,
};
use ts6_session::{ports::Clock, transport::Attempt};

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
    let preview = Direct::preview(attempt, peer, clock.clone(), 3000).ok()?;
    let peer = preview.endpoint();
    // This project's own build timestamp. Never substitute another client's revision.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs()
        .try_into()
        .ok()?;
    let mut probe = preview.challenge_only(revision, now, os_nonce()?).ok()?;
    let socket = UdpSocket::bind(if peer.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
    .ok()?;
    socket.set_nonblocking(true).ok()?;
    socket.connect(peer).ok()?;
    let mut packet = [0; 65536];
    let mut received = false;
    let mut sent = [false; 2];
    while clock.now_ms() < 3000 {
        let offer = match probe.outbound() {
            Ok(data) => data,
            Err(ts6_session::transport::Failure::Timeout) => break,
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
                if clock.now_ms() >= 3000 {
                    break;
                }
                sent[step] = true;
                if socket.peer_addr().ok()? != peer || socket.send(data).ok()? != data.len() {
                    return None;
                }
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
        match socket.recv_from(&mut packet) {
            Ok((n, from)) => {
                if !received {
                    received = true;
                    eprintln!("{}", first_reply(&packet[..n]));
                }
                match probe.receive(attempt, from, &packet[..n]) {
                    Ok(true) => return Some(true),
                    Ok(false) => {}
                    Err(ts6_session::transport::Failure::Timeout) => break,
                    Err(_) => return None,
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(1))
            }
            Err(_) => return None,
        }
    }
    if !received {
        eprintln!("No datagram received.");
    }
    Some(false)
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
