//! One approved Windows exchange, with a separate disposable proof opt-in.
//! Only the foreground caller can authorize an attempt. Never reconnect here.
use super::{acquire::Acquisition, Config, Flow, FlowError, Stage, State};

#[cfg(all(test, windows))]
mod tests;
use crate::{
    direct::{self, Direct},
    profile::{os_nonce, Profile},
    AckConfig, Inputs,
};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    task::Poll,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use ts6_peer_proof::ActiveSetup;
use ts6_session::{
    ports::Clock,
    transport::{init1::udp::UdpOpening, Attempt, SETUP_TIMEOUT_MS},
};

#[derive(Debug, PartialEq, Eq)]
pub enum Stop {
    Route,
    Configuration(direct::Error),
    Socket,
    Setup(FlowError),
    PossessionUnconfirmed,
    SessionKeyConfirmed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ClientEkStop {
    Configuration(direct::Error),
    Setup(FlowError),
}

#[derive(Clone, Copy)]
struct Timer(Instant);
impl Clock for Timer {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
    }
}

/// One call, on the serialized owner. The owner must approve this exact
/// profile, direct route, disposable step 4, retries and fragment ACKs.
/// Both callbacks must be synchronous and bounded. Withdrawal is permanent. Sample before each turn and drop on cancellation.
/// Even a valid pinned license does not establish fresh peer possession.
pub fn run(
    profile: &Profile,
    answers: &[u8],
    attempt: Attempt,
    approved: &dyn Fn(Attempt, SocketAddr) -> bool,
    progress: &mut dyn FnMut(Stage),
) -> Stop {
    open(
        profile, answers, attempt, approved, progress, &unix_now, false,
    )
    .err()
    .unwrap_or(Stop::PossessionUnconfirmed)
}

/// Separate opt-in for a disposable proof and one session-key ACK.
/// Require independent operator approval of this additional traffic.
/// The key receipt never grants credential or application access.
pub fn run_exchange(
    profile: &Profile,
    answers: &[u8],
    attempt: Attempt,
    approved: &dyn Fn(Attempt, SocketAddr) -> bool,
    progress: &mut dyn FnMut(Stage),
) -> Stop {
    open(
        profile, answers, attempt, approved, progress, &unix_now, true,
    )
    .err()
    .unwrap_or(Stop::SessionKeyConfirmed)
}

/// Send one revision-only clientek and close the socket. The foreground
/// owner approves the exact route, opening and proof and samples consent
/// synchronously. Return false permanently on withdrawal.
pub fn send_clientek(
    profile: &Profile,
    answers: &[u8],
    attempt: Attempt,
    approved: &dyn Fn(Attempt, SocketAddr) -> bool,
) -> Result<(), ClientEkStop> {
    let endpoint = profile.endpoint();
    let active = || {
        if !approved(attempt, endpoint) {
            return None;
        }
        Some(ActiveSetup {
            attempt,
            endpoint,
            unix_seconds: unix_now()?,
        })
    };
    let mut poll = Acquisition::disposable(profile, answers, attempt, approved, &active)
        .map_err(ClientEkStop::Configuration)?;
    loop {
        match poll() {
            Poll::Pending => std::thread::sleep(Duration::from_millis(1)),
            Poll::Ready(result) => return result.map_err(ClientEkStop::Setup),
        }
    }
}

fn unix_now() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|t| t.as_secs())
}

fn open(
    profile: &Profile,
    answers: &[u8],
    attempt: Attempt,
    approved: &dyn Fn(Attempt, SocketAddr) -> bool,
    progress: &mut dyn FnMut(Stage),
    unix: &dyn Fn() -> Option<u64>,
    exchange: bool,
) -> Result<(), Stop> {
    let endpoint = profile.endpoint();
    if direct::select_answer(answers) != Some(endpoint) {
        return Err(Stop::Route);
    }
    progress(Stage::Resolve);
    let clock = Timer(Instant::now());
    let preview =
        Direct::preview(attempt, endpoint, clock, SETUP_TIMEOUT_MS).map_err(|_| Stop::Route)?;
    let build = profile
        .build()
        .map_err(|_| Stop::Configuration(direct::Error::BuildDenied))?;
    let active = || {
        if !approved(attempt, endpoint) {
            return None;
        }
        Some(ActiveSetup {
            attempt,
            endpoint,
            unix_seconds: unix()?,
        })
    };
    // Only the exact object reconstructed from the pre-authorized manifest.
    progress(Stage::Approve);
    let opening = preview
        .begin(direct::Config {
            build: Some(&build),
            trust: Some(profile.trust()),
            authorize_build: &|value| std::ptr::eq(value, &build),
            approve: approved,
            active: &active,
            entropy: &os_nonce,
        })
        .map_err(Stop::Configuration)?;
    progress(Stage::Bind);
    if active().is_none() {
        return Err(Stop::Configuration(direct::Error::Cancelled));
    }
    let bind = if endpoint.is_ipv4() {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
    };
    let socket = UdpSocket::bind((bind, 0)).map_err(|_| Stop::Socket)?;
    socket.connect(endpoint).map_err(|_| Stop::Socket)?;
    let opening = UdpOpening::adopt_connected(opening, attempt, endpoint, socket)
        .map_err(|failure| Stop::Configuration(direct::Error::Transport(failure)))?;
    let trust = profile.trust();
    // Public pre-key framing only. Anyone can forge these frames.
    let config = Config {
        endpoint,
        build: Some(&build),
        inputs: Inputs {
            first_id: 0,
            placeholder_key: *br"c:\windows\syste",
            placeholder_nonce: *br"m\firewall32.cpl",
            pin: trust.pin,
            authorized_root: trust.authorized_root,
        },
        acks: AckConfig {
            first_ack_id: 0,
            client_id: 0,
        },
        approve: &|id, addr| approved(id, addr).then(os_nonce).flatten(),
        active: &active,
    };
    // Enter after direct approval. Never expose the loopback Flow::retry
    // transition or let a caller retain a second handle to the socket.
    let mut flow = Flow {
        config,
        attempt,
        clock,
        deadline_ms: SETUP_TIMEOUT_MS,
        identity_level: profile.identity_level(),
        state: State::Opening(opening),
    };
    let mut last = None;
    let mut proof = loop {
        if last != Some(flow.stage()) {
            last = Some(flow.stage());
            progress(flow.stage());
        }
        match flow.poll_staged() {
            Poll::Pending => std::thread::sleep(flow.poll_after()),
            Poll::Ready(Err(error)) => return Err(Stop::Setup(error)),
            Poll::Ready(Ok(staged)) => break staged,
        }
    };
    if !exchange {
        return Ok(());
    }
    progress(Stage::ConfirmKey);
    loop {
        match proof.poll(approved) {
            Poll::Pending => std::thread::sleep(flow.poll_after()),
            Poll::Ready(Err(cause)) => {
                return Err(Stop::Setup(FlowError {
                    stage: Stage::ConfirmKey,
                    cause,
                }))
            }
            Poll::Ready(Ok(receipt)) => {
                receipt.into_parts(attempt, endpoint).map_err(|failure| {
                    Stop::Setup(FlowError {
                        stage: Stage::ConfirmKey,
                        cause: failure.into(),
                    })
                })?;
                return Ok(());
            }
        }
    }
}
