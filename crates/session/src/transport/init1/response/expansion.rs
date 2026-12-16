//! Syntax only, based on HoneyBBQ's initivexpand2 fields. See
//! docs/init-expansion.md and third-party/HoneyBBQ/LICENSE.

use super::{check_scope, Attempt, Clock, Failure, Response, SocketAddr, State};
use std::collections::BTreeMap;

// Local pre-authentication budgets. The command limit includes escapes.
const MAX_COMMAND: usize = 16 * 1024;
const MAX_FIELDS: usize = 32;
const MAX_LICENSE: usize = 4096;
const MAX_OMEGA: usize = 512;
const MAX_PROOF: usize = 512;
const BETA_LEN: usize = 54;

/// One unverified server reply bound to the original connection. Drop on
/// cancellation. Never use this as evidence of peer identity.
pub struct UntrustedExpansion<C> {
    clock: C,
    attempt: Attempt,
    endpoint: SocketAddr,
    deadline_ms: u64,
    client_point: ([u8; 32], [u8; 32]),
    inputs: UntrustedInputs,
}

/// Only alpha came from the client. All other bytes are peer-controlled.
pub struct UntrustedInputs {
    pub alpha: [u8; 10],
    pub license: Vec<u8>,
    pub omega: Vec<u8>,
    pub proof: Vec<u8>,
    pub beta: [u8; BETA_LEN],
}

impl<C: Clock> Response<C> {
    /// Consume the issued response even on failure. Pass one complete deframed
    /// command, its original still-active attempt and its actual source.
    /// No key, license, signature or peer verification takes place here.
    ///
    /// ~~~
    /// use std::net::SocketAddr;
    /// use ts6_session::ports::Clock;
    /// use ts6_session::transport::{init1::Response, Attempt, Failure};
    ///
    /// fn receive<C: Clock>(
    ///     response: Response<C>,
    ///     active: Attempt,
    ///     source: SocketAddr,
    ///     command: &[u8],
    /// ) -> Result<(), Failure> {
    ///     let untrusted = response.into_expansion(active, source, command)?;
    ///     let inputs = untrusted.inputs(active, source)?;
    ///     let _original_alpha: &[u8; 10] = &inputs.alpha;
    ///     Ok(())
    /// }
    /// ~~~
    pub fn into_expansion(
        mut self,
        active: Attempt,
        source: SocketAddr,
        command: &[u8],
    ) -> Result<UntrustedExpansion<C>, Failure> {
        self.check_time()?;
        if !matches!(self.state, State::Issued) {
            return Err(Failure::InvalidState);
        }
        check_scope(self.attempt, self.endpoint, active, source)?;
        let inputs = parse(command, self.public.alpha);
        self.check_time()?;
        Ok(UntrustedExpansion {
            clock: self.clock,
            attempt: self.attempt,
            endpoint: self.endpoint,
            deadline_ms: self.deadline_ms,
            client_point: (self.public.x, self.public.y),
            inputs: inputs.ok_or(Failure::Protocol)?,
        })
    }
}

impl<C: Clock> UntrustedExpansion<C> {
    /// Exact local step-4 affine coordinates (x, y), unsigned big-endian.
    /// The provider remains responsible for validation and freshness.
    pub fn client_point(&self) -> &([u8; 32], [u8; 32]) {
        &self.client_point
    }

    /// Borrow for immediate use on the same live connection. The owner must
    /// discard the borrow on cancellation and enforce the deadline during work.
    pub fn inputs(
        &self,
        active: Attempt,
        endpoint: SocketAddr,
    ) -> Result<&UntrustedInputs, Failure> {
        check_scope(self.attempt, self.endpoint, active, endpoint)?;
        if self.clock.now_ms() >= self.deadline_ms {
            return Err(Failure::Timeout);
        }
        Ok(&self.inputs)
    }

    pub fn deadline_ms(&self) -> u64 {
        self.deadline_ms
    }
}

fn parse(command: &[u8], alpha: [u8; 10]) -> Option<UntrustedInputs> {
    if command.len() > MAX_COMMAND {
        return None;
    }
    let line = std::str::from_utf8(command).ok()?;
    let body = line.strip_prefix("initivexpand2 ")?;
    let mut fields = BTreeMap::new();
    let mut tokens = body.split(' ').peekable();
    let mut extension = false;
    while let Some(field) = tokens.next() {
        let (key, value) = match field.split_once('=') {
            Some(pair) => pair,
            None if !extension
                && tokens.peek().is_some()
                && !matches!(field, "l" | "omega" | "proof" | "beta" | "initivexpand2") =>
            {
                extension = true;
                (field, "")
            }
            None => return None,
        };
        let mut name = key.bytes();
        if fields.len() >= MAX_FIELDS
            || !name.next()?.is_ascii_lowercase()
            || !name.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            || !valid_value(value)
            || fields.insert(key, value).is_some()
        {
            return None;
        }
    }
    Some(UntrustedInputs {
        alpha,
        license: decode(fields.get("l")?, MAX_LICENSE)?,
        omega: decode(fields.get("omega")?, MAX_OMEGA)?,
        proof: decode(fields.get("proof")?, MAX_PROOF)?,
        beta: decode(fields.get("beta")?, BETA_LEN)?.try_into().ok()?,
    })
}

// Validate even discarded extensions. Split before interpreting escapes so
// escaped spaces and pipes cannot introduce fields or extra records.
fn valid_value(value: &str) -> bool {
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if !matches!(chars.next(), Some('/' | '\\' | 's' | 'p')) {
                return false;
            }
        } else if ch == '|' || ch.is_control() || ch.is_whitespace() {
            return false;
        }
    }
    true
}

fn sextet(byte: u8) -> Option<u8> {
    Some(match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    })
}

fn decode(value: &str, limit: usize) -> Option<Vec<u8>> {
    // Each quartet can occupy at most eight wire bytes. Only escaped slash
    // can represent a Base64 character. Any remaining backslash is invalid.
    if value.is_empty() || value.len() > limit.div_ceil(3) * 8 {
        return None;
    }
    let text = value.replace("\\/", "/");
    let (groups, tail) = text.as_bytes().as_chunks::<4>();
    if !tail.is_empty() || groups.len() > limit.div_ceil(3) {
        return None;
    }
    let mut bytes = Vec::with_capacity(groups.len() * 3);
    for (i, &[a, b, c, d]) in groups.iter().enumerate() {
        let last = i + 1 == groups.len();
        let (a, b) = (sextet(a)?, sextet(b)?);
        bytes.push(a << 2 | b >> 4);
        // Padding is legal only at the end, with all unused bits zero.
        if last && c == b'=' && d == b'=' && b & 15 == 0 {
            break;
        }
        let c = sextet(c)?;
        bytes.push(b << 4 | c >> 2);
        if last && d == b'=' && c & 3 == 0 {
            break;
        }
        bytes.push(c << 6 | sextet(d)?);
    }
    (bytes.len() <= limit).then_some(bytes)
}
