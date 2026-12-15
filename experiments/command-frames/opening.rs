//! Receive only the first pre-key server Command. Anyone can forge these packets.

use super::{
    CommandCipher, Datagram, BOUNDARY, DATAGRAM_LIMIT, MODERN_COMMAND, SERVER_HEADER_LEN, TAG_LEN,
};
use eax::aead::{AeadInPlace, KeyInit};
use zeroize::Zeroizing;

const OVERHEAD: usize = TAG_LEN + SERVER_HEADER_LEN;
const MAX_COMMAND: usize = 16 * 1024;
const MAX_PACKETS: usize = MAX_COMMAND.div_ceil(DATAGRAM_LIMIT - OVERHEAD);
const PREFIX: &[u8] = b"initivexpand2 ";

#[derive(Debug, PartialEq, Eq)]
pub enum OpeningError {
    InvalidLength,
    UnexpectedPacketId,
    ConflictingReplay,
    UnsupportedHeader,
    InvalidTag,
    LimitExceeded,
    InvalidEnvelope,
    Incomplete,
    Delivered,
    Failed,
}

/// Peer-controlled bytes for the separate expansion parser. No proof of origin.
pub struct UntrustedCommand(Zeroizing<Vec<u8>>);

impl UntrustedCommand {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

pub enum OpeningEvent {
    Pending,
    Retransmission,
    Complete(UntrustedCommand),
}

enum State {
    Receiving(Zeroizing<Vec<u8>>),
    Delivered,
    Failed,
}

/// One attempt, one known initial packet ID, at most one delivery.
/// Never run this on a failed protected frame or resume after cancellation.
pub struct OpeningReceiver {
    first_id: u16,
    key: Zeroizing<[u8; 16]>,
    nonce: Zeroizing<[u8; 16]>,
    accepted: Vec<Datagram>,
    state: State,
}

impl OpeningReceiver {
    /// Both placeholders are public. Supply them explicitly for this mode alone.
    pub fn new(first_id: u16, placeholder_key: [u8; 16], placeholder_nonce: [u8; 16]) -> Self {
        Self {
            first_id,
            key: Zeroizing::new(placeholder_key),
            nonce: Zeroizing::new(placeholder_nonce),
            accepted: Vec::with_capacity(MAX_PACKETS),
            state: State::Receiving(Zeroizing::new(Vec::with_capacity(MAX_COMMAND))),
        }
    }

    /// Supply a whole datagram from the original live attempt and endpoint.
    /// Gaps and bad tags at the next ID consume nothing. Never skip a packet.
    /// A conflicting copy of any accepted datagram ends this attempt.
    pub fn receive(&mut self, datagram: &[u8]) -> Result<OpeningEvent, OpeningError> {
        if matches!(self.state, State::Failed) {
            return Err(OpeningError::Failed);
        }
        if !(OVERHEAD + 1..=DATAGRAM_LIMIT).contains(&datagram.len()) {
            return Err(self.fail(OpeningError::InvalidLength));
        }
        let (tag, packet) = datagram.split_at(TAG_LEN);
        let (header, ciphertext) = packet.split_at(SERVER_HEADER_LEN);
        let id = u16::from_be_bytes([header[0], header[1]]);
        // At most 34 distinct IDs, even if the sequence crosses zero.
        let index = usize::from(id.wrapping_sub(self.first_id));
        if let Some(previous) = self.accepted.get(index) {
            return if previous.as_bytes() == datagram {
                Ok(OpeningEvent::Retransmission)
            } else {
                Err(self.fail(OpeningError::ConflictingReplay))
            };
        }
        let State::Receiving(bytes) = &mut self.state else {
            return Err(OpeningError::Delivered);
        };
        if index != self.accepted.len() {
            return Err(OpeningError::UnexpectedPacketId);
        }
        let boundary = match header[2] {
            MODERN_COMMAND => false,
            BOUNDARY => true,
            _ => return Err(self.fail(OpeningError::UnsupportedHeader)),
        };

        // The public key and nonce stay fixed. The ID participates only in AAD.
        let cipher = CommandCipher::new((&*self.key).into());
        let mut body = Zeroizing::new(ciphertext.to_vec());
        cipher
            .decrypt_in_place_detached((&*self.nonce).into(), header, &mut body, tag.into())
            .map_err(|_| OpeningError::InvalidTag)?;

        // Single or final. Every other packet must leave room for a nonempty end.
        let complete = if index == 0 { !boundary } else { boundary };
        let reserve = usize::from(!complete);
        if index + 1 + reserve > MAX_PACKETS || bytes.len() + body.len() + reserve > MAX_COMMAND {
            return Err(self.fail(OpeningError::LimitExceeded));
        }
        bytes.extend_from_slice(&body);
        let known = bytes.len().min(PREFIX.len());
        if bytes[..known] != PREFIX[..known]
            || (complete && !single_envelope(bytes, &self.accepted))
        {
            return Err(self.fail(OpeningError::InvalidEnvelope));
        }
        self.accepted
            .push(Datagram(Zeroizing::new(datagram.to_vec())));
        if !complete {
            return Ok(OpeningEvent::Pending);
        }
        let command = UntrustedCommand(std::mem::take(bytes));
        self.state = State::Delivered;
        Ok(OpeningEvent::Complete(command))
    }

    /// Consume on timeout, cancellation or end of input. No prefix can be resumed.
    pub fn finish(self) -> Result<(), OpeningError> {
        match self.state {
            State::Receiving(_) => Err(OpeningError::Incomplete),
            State::Delivered => Ok(()),
            State::Failed => Err(OpeningError::Failed),
        }
    }

    fn fail(&mut self, error: OpeningError) -> OpeningError {
        self.state = State::Failed;
        self.accepted.clear();
        error
    }
}

// Check one record only. Leave field semantics, escapes and decoding to the bridge.
fn single_envelope(bytes: &[u8], preceding: &[Datagram]) -> bool {
    let Some(fields) = bytes.strip_prefix(PREFIX) else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(fields) else {
        return false;
    };
    // A new command can look like the tail of a field. Check the joined bytes
    // at every continuation, including when a second name spans packets.
    let mut offset = 0;
    for packet in preceding {
        offset += packet.as_bytes().len() - OVERHEAD;
        if offset < PREFIX.len() {
            continue;
        }
        let rest = &bytes[offset..];
        if let Some(space) = rest.iter().position(|&b| b == b' ') {
            if is_name(&rest[..space]) && !completes_beta(&bytes[..offset], &rest[..space]) {
                return false;
            }
        }
    }
    text.split(' ').all(|field| {
        let Some((key, value)) = field.split_once('=') else {
            return false;
        };
        is_name(key.as_bytes())
            && !value
                .chars()
                .any(|c| c == '|' || c.is_whitespace() || c.is_control())
    })
}

// A 54-byte beta needs exactly 72 unpadded Base64 characters. A split
// inside that field cannot follow a complete expansion. Keep rejecting
// ambiguous suffixes in variable-length fields and after complete beta.
fn completes_beta(prefix: &[u8], suffix: &[u8]) -> bool {
    let Some(value) = prefix
        .rsplit(|&b| b == b' ')
        .next()
        .and_then(|s| s.strip_prefix(b"beta="))
    else {
        return false;
    };
    let mut bytes = value.iter().chain(suffix).copied();
    let mut count = 0;
    while let Some(b) = bytes.next() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' => {}
            b'\\' if bytes.next() == Some(b'/') => {}
            _ => return false,
        }
        count += 1;
    }
    count == 72
}

fn is_name(bytes: &[u8]) -> bool {
    bytes.first().is_some_and(u8::is_ascii_lowercase)
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

#[cfg(test)]
mod tests;
