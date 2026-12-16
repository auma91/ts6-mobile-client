//! The pre-identity part of Init1, based on HoneyBBQ's wire behavior.
//! See docs/init1.md and third-party/HoneyBBQ/LICENSE.
//!
//! This codec owns no socket. The backend must associate one exchange with
//! one approved connection, pass complete datagrams and cancel by dropping it.
//! An echoed nonce and a server challenge are NOT authentication. This code
//! cannot produce an AuthenticatedPeer, disclose a user key or submit a login.

use super::{Attempt, Failure};
use crate::ports::Clock;
use std::net::SocketAddr;
use std::num::NonZeroU32;

mod puzzle;
mod response;
pub use puzzle::{Puzzle, SolvedChallenge};
pub use response::{DisposableProvider, DisposablePublic, Response, ResponseOrigin};
pub mod udp;

#[cfg(test)]
mod puzzle_tests;
#[cfg(test)]
mod tests;

const CLIENT_HEADER: &[u8; 13] = b"TS3INIT1\x00\x65\x00\x00\x08";
const SERVER_HEADER: &[u8; 11] = b"TS3INIT1\x00\x65\x08";
const SERVER_HEADER_PREFIX: &[u8] = SERVER_HEADER.split_at(10).0;
const CHALLENGE_LEN: usize = 64 + 64 + 4 + 100;
const MAX_LEVEL: u32 = 4_000_000;
const RETRY_MS: u64 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientPlatform {
    Android,
    Ios,
    Windows,
}

// Keep existing mobile callers and synthetic vectors source-compatible.
pub use ClientPlatform as MobileOs;

impl ClientPlatform {
    fn for_target(os: &str) -> Option<Self> {
        match os {
            "android" => Some(Self::Android),
            "ios" => Some(Self::Ios),
            "windows" => Some(Self::Windows),
            _ => None,
        }
    }
}

/// Structurally checked build metadata, distinct from a user's identity.
/// The caller must establish authorization and authenticity separately. A
/// correctly sized signature alone provides neither. No fallback or defaults.
pub struct ClientBuild<'a> {
    platform: ClientPlatform,
    loopback_fixture: bool,
    version: &'a str,
    signature: &'a [u8; 64],
    revision: NonZeroU32,
}

impl<'a> ClientBuild<'a> {
    pub fn new(
        platform: ClientPlatform,
        version: &'a str,
        signature: &'a [u8],
        revision: u32,
    ) -> Result<Self, Failure> {
        let signature: &[u8; 64] = signature.try_into().map_err(|_| Failure::InvalidState)?;
        if version.trim().is_empty()
            || version.len() > 256
            || version.chars().any(char::is_control)
            || signature.iter().all(|&byte| byte == 0)
        {
            return Err(Failure::InvalidState);
        }
        Ok(Self {
            platform,
            loopback_fixture: false,
            version,
            signature,
            revision: NonZeroU32::new(revision).ok_or(Failure::InvalidState)?,
        })
    }

    /// Synthetic mobile vectors only. Never eligible for a non-loopback peer,
    /// even when the platform happens to match the executable.
    #[cfg(any(test, feature = "fixtures"))]
    pub fn loopback_fixture(
        platform: ClientPlatform,
        version: &'a str,
        signature: &'a [u8],
        revision: u32,
    ) -> Result<Self, Failure> {
        if !matches!(platform, ClientPlatform::Android | ClientPlatform::Ios) {
            return Err(Failure::InvalidState);
        }
        let mut build = Self::new(platform, version, signature, revision)?;
        build.loopback_fixture = true;
        Ok(build)
    }

    pub fn platform(&self) -> ClientPlatform {
        self.platform
    }

    /// Only an approved loopback route may carry a foreign fixture platform.
    /// Matching the executable target grants no build or peer authorization.
    pub(super) fn matches_platform(&self, endpoint: SocketAddr) -> bool {
        if self.loopback_fixture {
            return endpoint.ip().is_loopback();
        }
        ClientPlatform::for_target(std::env::consts::OS) == Some(self.platform)
    }

    pub fn version(&self) -> &str {
        self.version
    }
    pub fn signature(&self) -> &[u8; 64] {
        self.signature
    }
}

/// Untrusted input for [Opening::into_puzzle]. Receipt alone starts no work.
#[derive(PartialEq, Eq)]
pub struct Challenge {
    pub attempt: Attempt,
    pub endpoint: SocketAddr,
    pub deadline_ms: u64,
    pub x: [u8; 64],
    pub modulus: [u8; 64],
    pub level: u32,
    pub opaque: [u8; 100],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Hello,
    AwaitCookie,
    Echo,
    AwaitChallenge,
    Closed,
}

/// Create via the resolver with a fresh four-byte OS-random nonce and wall
/// time in Unix seconds. Deadlines use monotonic time.
pub struct Opening<C> {
    clock: C,
    revision: NonZeroU32,
    // Set only after creating the opening from a platform-matched ClientBuild.
    build_checked: bool,
    attempt: Attempt,
    endpoint: SocketAddr,
    deadline_ms: u64,
    retry_at: u64,
    state: State,
    // Bind the public, mutable return value to exactly what this socket received.
    received: Option<(Challenge, u8)>,
    // Fixed-size storage for the two client datagrams. Never a user secret.
    bytes: [u8; 38],
}

impl<C: Clock> Opening<C> {
    pub(super) fn new(
        clock: C,
        attempt: Attempt,
        endpoint: SocketAddr,
        deadline_ms: u64,
        build: &ClientBuild<'_>,
        unix_seconds: u32,
        nonce: [u8; 4],
    ) -> Result<Self, Failure> {
        if !build.matches_platform(endpoint) {
            return Err(Failure::InvalidState);
        }
        let mut opening = Self::from_revision(
            clock,
            attempt,
            endpoint,
            deadline_ms,
            build.revision,
            unix_seconds,
            nonce,
        );
        opening.build_checked = true;
        Ok(opening)
    }

    pub(super) fn from_revision(
        clock: C,
        attempt: Attempt,
        endpoint: SocketAddr,
        deadline_ms: u64,
        revision: NonZeroU32,
        unix_seconds: u32,
        nonce: [u8; 4],
    ) -> Self {
        let mut bytes = [0; 38];
        bytes[..13].copy_from_slice(CLIENT_HEADER);
        bytes[13..17].copy_from_slice(&revision.get().to_be_bytes());
        // Byte 17 is the initial step (0). The last eight hello bytes are reserved.
        bytes[18..22].copy_from_slice(&unix_seconds.to_be_bytes());
        bytes[22..26].copy_from_slice(&nonce);
        Self {
            clock,
            revision,
            build_checked: false,
            attempt,
            endpoint,
            deadline_ms,
            retry_at: 0,
            state: State::Hello,
            received: None,
            bytes,
        }
    }

    fn now(&mut self) -> Result<u64, Failure> {
        if self.state == State::Closed {
            return Err(Failure::InvalidState);
        }
        let now = self.clock.now_ms();
        if now >= self.deadline_ms {
            self.state = State::Closed;
            return Err(Failure::Timeout);
        }
        Ok(now)
    }

    /// Return at most one packet for immediate transmission on the approved
    /// socket. Retransmit only the current step, never extend the setup budget.
    pub fn outbound(&mut self) -> Result<Option<(SocketAddr, &[u8])>, Failure> {
        let now = self.now()?;
        if now < self.retry_at {
            return Ok(None);
        }
        let len = match self.state {
            State::Hello | State::AwaitCookie => {
                self.state = State::AwaitCookie;
                34
            }
            State::Echo | State::AwaitChallenge => {
                self.state = State::AwaitChallenge;
                38
            }
            State::Closed => return Err(Failure::InvalidState),
        };
        self.retry_at = now.saturating_add(RETRY_MS);
        Ok(Some((self.endpoint, &self.bytes[..len])))
    }

    /// Ignore unrelated, duplicate, malformed and out-of-order datagrams without
    /// resetting timers. Never start a new attempt on an unauthenticated packet.
    pub fn receive(
        &mut self,
        attempt: Attempt,
        source: SocketAddr,
        datagram: &[u8],
    ) -> Result<Option<Challenge>, Failure> {
        self.now()?;
        if attempt != self.attempt || source != self.endpoint {
            return Ok(None);
        }
        // Some servers explicitly mark pre-identity Init1 as unencrypted.
        // Accept that one flag only. Neither form authenticates the server.
        let Some([flag @ (0x08 | 0x88), body @ ..]) = datagram.strip_prefix(SERVER_HEADER_PREFIX)
        else {
            return Ok(None);
        };
        match (self.state, body) {
            (State::AwaitCookie, [1, reply @ ..]) if reply.len() == 20 => {
                // The server replies with the client's four random bytes reversed.
                if !reply[16..].iter().eq(self.bytes[22..26].iter().rev()) {
                    return Ok(None);
                }
                self.bytes[17] = 2;
                self.bytes[18..].copy_from_slice(reply);
                self.retry_at = 0;
                self.state = State::Echo;
                Ok(None)
            }
            (State::AwaitChallenge, [3, fields @ ..]) if fields.len() == CHALLENGE_LEN => {
                self.state = State::Closed;
                let (x, rest) = fields.split_at(64);
                let (modulus, rest) = rest.split_at(64);
                let (level, opaque) = rest.split_at(4);
                let level = u32::from_be_bytes(level.try_into().map_err(|_| Failure::Protocol)?);
                if level > MAX_LEVEL || modulus == [0; 64] {
                    return Err(Failure::Protocol);
                }
                let challenge = Challenge {
                    attempt,
                    endpoint: source,
                    deadline_ms: self.deadline_ms,
                    x: x.try_into().map_err(|_| Failure::Protocol)?,
                    modulus: modulus.try_into().map_err(|_| Failure::Protocol)?,
                    level,
                    opaque: opaque.try_into().map_err(|_| Failure::Protocol)?,
                };
                self.received = Some((Challenge { ..challenge }, *flag));
                Ok(Some(challenge))
            }
            _ => Ok(None),
        }
    }
}

/// Local pre-login opening. A challenge alone grants no authority.
/// A local caller must opt in separately to a disposable step 4.
pub struct LocalOpening<C>(Opening<C>);

impl<C: Clock> LocalOpening<C> {
    pub fn new(
        clock: C,
        attempt: Attempt,
        endpoint: SocketAddr,
        deadline_ms: u64,
        revision: NonZeroU32,
        unix_seconds: u32,
        nonce: [u8; 4],
    ) -> Self {
        Self(Opening::from_revision(
            clock,
            attempt,
            endpoint,
            deadline_ms,
            revision,
            unix_seconds,
            nonce,
        ))
    }

    pub fn outbound(&mut self) -> Result<Option<(SocketAddr, &[u8])>, Failure> {
        self.0.outbound()
    }

    pub fn receive(
        &mut self,
        attempt: Attempt,
        source: SocketAddr,
        packet: &[u8],
    ) -> Result<bool, Failure> {
        Ok(self.0.receive(attempt, source, packet)?.is_some())
    }

    /// Consume the original challenge without exposing mutable remote fields.
    pub fn into_puzzle(self) -> Result<Puzzle<C>, Failure> {
        let (challenge, _) = self.0.received.as_ref().ok_or(Failure::InvalidState)?;
        let issued = Challenge { ..*challenge };
        self.0.into_puzzle(issued)
    }
}
