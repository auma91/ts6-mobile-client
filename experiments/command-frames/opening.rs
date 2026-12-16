//! First pre-key server Command and optional ACKs. Anyone can forge these packets.

use super::{
    CommandCipher, Datagram, Position, BOUNDARY, DATAGRAM_LIMIT, MODERN_COMMAND, SERVER_HEADER_LEN,
    TAG_LEN,
};
use eax::aead::{AeadInPlace, KeyInit};
use zeroize::Zeroizing;

const OVERHEAD: usize = TAG_LEN + SERVER_HEADER_LEN;
const MAX_COMMAND: usize = 16 * 1024;
const MAX_PACKETS: usize = MAX_COMMAND.div_ceil(DATAGRAM_LIMIT - OVERHEAD);
const PREFIX: &[u8] = b"initivexpand2 ";
const ACK: u8 = 6;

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
        self.accept(datagram).map(|(event, _)| event)
    }

    // The index identifies the same accepted packet on every exact retry.
    fn accept(&mut self, datagram: &[u8]) -> Result<(OpeningEvent, usize), OpeningError> {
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
                Ok((OpeningEvent::Retransmission, index))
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
            // TS6 can omit NewProtocol on the initial expansion. Preserve
            // the exact header as AAD and reject a switch within a batch.
            0x02 | MODERN_COMMAND => false,
            0x12 | BOUNDARY => true,
            _ => return Err(self.fail(OpeningError::UnsupportedHeader)),
        };

        if self
            .accepted
            .first()
            .is_some_and(|first| (first.as_bytes()[TAG_LEN + 2] ^ header[2]) & 0x20 != 0)
        {
            return Err(self.fail(OpeningError::UnsupportedHeader));
        }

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
        if !single_envelope(bytes, &self.accepted, complete) {
            return Err(self.fail(OpeningError::InvalidEnvelope));
        }
        self.accepted
            .push(Datagram(Zeroizing::new(datagram.to_vec())));
        if !complete {
            return Ok((OpeningEvent::Pending, index));
        }
        let command = UntrustedCommand(std::mem::take(bytes));
        self.state = State::Delivered;
        Ok((OpeningEvent::Complete(command), index))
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

/// First unused positions in the two streams consumed by an acknowledged opening.
#[derive(Clone, Copy)]
pub struct OpeningPositions {
    pub inbound_command: Position,
    pub outbound_ack: Position,
}

/// Opt in at the start of one pre-key attempt. ACKs convey no trust.
pub struct OpeningWithAcks {
    receiver: OpeningReceiver,
    first_ack_id: u16,
    client_id: u16,
    acks: Vec<Datagram>,
}

impl OpeningWithAcks {
    /// The server Command and client ACK sequences have independent starting IDs.
    pub fn new(
        first_command_id: u16,
        first_ack_id: u16,
        client_id: u16,
        placeholder_key: [u8; 16],
        placeholder_nonce: [u8; 16],
    ) -> Self {
        Self {
            receiver: OpeningReceiver::new(first_command_id, placeholder_key, placeholder_nonce),
            first_ack_id,
            client_id,
            acks: Vec::with_capacity(MAX_PACKETS),
        }
    }

    /// Send the returned ACK on this attempt only. Exact repeats borrow the
    /// original ACK, including after delivery. No error returns an ACK.
    pub fn receive(&mut self, datagram: &[u8]) -> Result<(OpeningEvent, &Datagram), OpeningError> {
        let (event, index) = match self.receiver.accept(datagram) {
            Ok(accepted) => accepted,
            Err(error) => {
                if matches!(self.receiver.state, State::Failed) {
                    self.acks.clear();
                }
                return Err(error);
            }
        };
        if !matches!(event, OpeningEvent::Retransmission) {
            let Some(ack) = self.make_ack(index as u16) else {
                self.acks.clear();
                return Err(self.receiver.fail(OpeningError::Failed));
            };
            self.acks.push(ack);
        }
        Ok((event, &self.acks[index]))
    }

    /// Framing bookkeeping only. Both streams start in generation zero.
    /// The transport must still write the final ACK and complete agreement
    /// before handing these positions to the subsequent exchange.
    pub fn completed_positions(&self) -> Option<OpeningPositions> {
        if !matches!(self.receiver.state, State::Delivered) {
            return None;
        }
        // One cached ACK per distinct accepted frame, including the final one.
        let next = |packet_id| {
            let start = Position {
                generation: 0,
                packet_id,
            };
            self.acks.iter().try_fold(start, |pos, _| pos.successor())
        };
        Some(OpeningPositions {
            inbound_command: next(self.receiver.first_id)?,
            outbound_ack: next(self.first_ack_id)?,
        })
    }

    // One slot per accepted packet (at most 34). Only the two-byte ID is sealed.
    fn make_ack(&self, index: u16) -> Option<Datagram> {
        let [hi, lo] = self.first_ack_id.wrapping_add(index).to_be_bytes();
        let [client_hi, client_lo] = self.client_id.to_be_bytes();
        let header = [hi, lo, client_hi, client_lo, ACK];
        let mut body = self.receiver.first_id.wrapping_add(index).to_be_bytes();
        let tag = CommandCipher::new((&*self.receiver.key).into())
            .encrypt_in_place_detached((&*self.receiver.nonce).into(), &header, &mut body)
            .ok()?;
        Some(Datagram(Zeroizing::new(
            [tag.as_slice(), &header, &body].concat(),
        )))
    }

    /// End the attempt and discard all cached ACKs.
    pub fn finish(self) -> Result<(), OpeningError> {
        self.receiver.finish()
    }
}

// Check one record only. Leave field semantics, escapes and decoding to the bridge.
fn single_envelope(bytes: &[u8], preceding: &[Datagram], complete: bool) -> bool {
    let Some(fields) = bytes.strip_prefix(PREFIX) else {
        return !complete && PREFIX.starts_with(bytes);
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
    // Only the last field can still be extended. Reject known malformed
    // prefixes before acknowledging a fragment, even with a valid public tag.
    let mut extension = false;
    let mut fields = fields.split(|&b| b == b' ').peekable();
    while let Some(field) = fields.next() {
        let partial = !complete && fields.peek().is_none();
        let Some(eq) = field.iter().position(|&b| b == b'=') else {
            if fields.peek().is_none() {
                return partial && (field.is_empty() || is_name(field));
            }
            // A server may omit the equals sign on an empty extension.
            // Keep the field in the envelope for duplicate/required checks.
            if extension
                || !is_name(field)
                || matches!(
                    field,
                    b"l" | b"omega" | b"proof" | b"beta" | b"initivexpand2"
                )
            {
                return false;
            }
            extension = true;
            continue;
        };
        if !is_name(&field[..eq]) || !valid_value(&field[eq + 1..], partial) {
            return false;
        }
    }
    true
}

fn valid_value(value: &[u8], partial: bool) -> bool {
    let mut text = std::str::from_utf8(value);
    if let Err(error) = text {
        // Only an unfinished scalar at the very end may straddle datagrams.
        if !partial || error.error_len().is_some() {
            return false;
        }
        text = std::str::from_utf8(&value[..error.valid_up_to()]);
    }
    text.is_ok_and(|s| {
        s.chars()
            .all(|c| c != '|' && !c.is_whitespace() && !c.is_control())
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
