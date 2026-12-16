//! Init1 step 4, adapted from HoneyBBQ. See docs/init1.md and
//! third-party/HoneyBBQ/LICENSE. No socket, identity lookup or key operations.

use super::{
    Attempt, Clock, Failure, SocketAddr, SolvedChallenge, CHALLENGE_LEN, CLIENT_HEADER,
    SERVER_HEADER_PREFIX,
};

mod expansion;
use std::sync::Arc;

/// Opaque identity of one step-4 response, even if a faulty provider
/// repeats every public input. This conveys no peer authentication.
#[derive(Clone)]
pub struct ResponseOrigin(Arc<()>);

impl ResponseOrigin {
    pub fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The provider must securely generate a disposable P-256 point per connection,
/// validate it, and draw ten independent fresh random bytes. Never supply a
/// saved identity or reuse either value. Return None on any failure.
pub trait DisposableProvider {
    fn fresh(&mut self) -> Option<DisposablePublic>;
}

/// Public inputs only. Fixed widths do not establish freshness or curve membership.
pub struct DisposablePublic {
    x: [u8; 32],
    y: [u8; 32],
    alpha: [u8; 10],
}

impl DisposablePublic {
    /// Supply the validated affine coordinates in unsigned big-endian order.
    pub fn new(x: [u8; 32], y: [u8; 32], alpha: [u8; 10]) -> Self {
        Self { x, y, alpha }
    }
}

enum State {
    Ready,
    Issued,
    Expired,
}

/// One cached datagram. Drop on cancellation or connection change.
pub struct Response<C> {
    origin: ResponseOrigin,
    clock: C,
    attempt: Attempt,
    endpoint: SocketAddr,
    deadline_ms: u64,
    state: State,
    step3_flag: u8,
    public: DisposablePublic,
    packet: Vec<u8>,
}

fn check_scope(
    original: Attempt,
    endpoint: SocketAddr,
    active: Attempt,
    destination: SocketAddr,
) -> Result<(), Failure> {
    if original != active {
        return Err(Failure::Stale);
    }
    if endpoint != destination {
        return Err(Failure::Endpoint);
    }
    Ok(())
}

impl<C: Clock> SolvedChallenge<C> {
    /// Consume once, even if the active connection changed or generation fails.
    /// The provider gets no server input, identity handle or command text.
    pub fn into_response(
        self,
        active: Attempt,
        destination: SocketAddr,
        provider: &mut impl DisposableProvider,
    ) -> Result<Response<C>, Failure> {
        let c = &self.challenge;
        check_scope(c.attempt, c.endpoint, active, destination)?;
        if self.clock.now_ms() >= c.deadline_ms {
            return Err(Failure::Timeout);
        }
        let public = provider.fresh();
        if self.clock.now_ms() >= c.deadline_ms {
            return Err(Failure::Timeout);
        }
        let public = public.ok_or(Failure::InvalidState)?;
        // Even if every Base64 character needs escaping, the packet fits in 600 bytes.
        let mut packet = Vec::with_capacity(600);
        packet.extend_from_slice(CLIENT_HEADER);
        packet.extend(self.revision.get().to_be_bytes());
        packet.push(4);
        packet.extend(c.x);
        packet.extend(c.modulus);
        packet.extend(c.level.to_be_bytes());
        packet.extend(c.opaque);
        packet.extend(self.answer);
        packet.extend_from_slice(b"clientinitiv alpha=");
        escaped_base64(&mut packet, &public.alpha);
        packet.extend_from_slice(b" omega=");
        escaped_base64(&mut packet, &omega(&public.x, &public.y));
        packet.extend_from_slice(b" ot=1 ip=");
        if self.clock.now_ms() >= c.deadline_ms {
            return Err(Failure::Timeout);
        }
        Ok(Response {
            origin: ResponseOrigin(Arc::new(())),
            clock: self.clock,
            attempt: c.attempt,
            endpoint: c.endpoint,
            deadline_ms: c.deadline_ms,
            state: State::Ready,
            step3_flag: self.step3_flag,
            public,
            packet,
        })
    }
}

impl<C> Response<C> {
    pub fn origin(&self) -> ResponseOrigin {
        self.origin.clone()
    }
}

impl<C: Clock> Response<C> {
    fn check_time(&mut self) -> Result<(), Failure> {
        if matches!(self.state, State::Expired) {
            return Err(Failure::InvalidState);
        }
        if self.clock.now_ms() >= self.deadline_ms {
            self.state = State::Expired;
            return Err(Failure::Timeout);
        }
        Ok(())
    }

    /// Borrow the initial packet once for the active connection.
    pub fn first(
        &mut self,
        active: Attempt,
        destination: SocketAddr,
    ) -> Result<(SocketAddr, &[u8]), Failure> {
        self.check_time()?;
        check_scope(self.attempt, self.endpoint, active, destination)?;
        if !matches!(self.state, State::Ready) {
            return Err(Failure::InvalidState);
        }
        self.state = State::Issued;
        Ok((self.endpoint, &self.packet))
    }

    /// Pass the original callback attempt, actual source and complete datagram.
    /// Only an exact repeat of step 3 after first use can elicit the cached bytes.
    pub fn replay(
        &mut self,
        attempt: Attempt,
        source: SocketAddr,
        datagram: &[u8],
    ) -> Result<Option<(SocketAddr, &[u8])>, Failure> {
        self.check_time()?;
        if !matches!(self.state, State::Issued)
            || attempt != self.attempt
            || source != self.endpoint
        {
            return Ok(None);
        }
        let Some([flag, 3, fields @ ..]) = datagram.strip_prefix(SERVER_HEADER_PREFIX) else {
            return Ok(None);
        };
        // Step 4 echoes every step-3 field immediately after header, revision and step.
        let start = CLIENT_HEADER.len() + 4 + 1;
        if *flag != self.step3_flag || fields != &self.packet[start..start + CHALLENGE_LEN] {
            return Ok(None);
        }
        Ok(Some((self.endpoint, &self.packet)))
    }
}

fn omega(x: &[u8; 32], y: &[u8; 32]) -> Vec<u8> {
    // SEQUENCE, BIT STRING (seven unused bits), INTEGER 32, then X and Y.
    let mut der = vec![0x30, 0, 3, 2, 7, 0, 2, 1, 32];
    for coordinate in [x, y] {
        let mut magnitude = coordinate.as_slice();
        while let [0, _, ..] = magnitude {
            magnitude = &magnitude[1..];
        }
        let sign_pad = magnitude[0] & 0x80 != 0;
        der.extend([2, magnitude.len() as u8 + u8::from(sign_pad)]);
        if sign_pad {
            der.push(0);
        }
        der.extend_from_slice(magnitude);
    }
    // At most 77 content bytes, so all DER lengths use short form.
    der[1] = (der.len() - 2) as u8;
    der
}

fn escaped_base64(packet: &mut Vec<u8>, bytes: &[u8]) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in bytes.chunks(3) {
        let mut block = [0; 4];
        block[1..=chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes(block);
        for shift in [18, 12, 6, 0].into_iter().take(chunk.len() + 1) {
            let byte = ALPHABET[((bits >> shift) & 63) as usize];
            if byte == b'/' {
                packet.push(b'\\');
            }
            packet.push(byte);
        }
        packet.extend(std::iter::repeat_n(b'=', 3 - chunk.len()));
    }
}

#[cfg(test)]
mod tests;
