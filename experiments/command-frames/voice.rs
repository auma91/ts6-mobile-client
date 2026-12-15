//! Established, encrypted room Voice only. See `docs/voice-wire.md` and the
//! pinned HoneyBBQ packet.ts and handler.ts references in this lab's README.
//! The owner must verify session and source, serialize access and discard this
//! state on teardown. No opening mode, plaintext signature, ACK or retry.

use super::{
    derive_packet, Direction, FrameError, PacketKind, Position, CLIENT_HEADER_LEN, CLIENT_PAYLOAD,
    DATAGRAM_LIMIT, SERVER_HEADER_LEN, TAG_LEN,
};
use eax::aead::AeadInPlace;
use std::num::NonZeroU16;
use zeroize::Zeroizing;

const OPUS_VOICE: u8 = 4;
const CLIENT_PREFIX: usize = TAG_LEN + CLIENT_HEADER_LEN;
const SERVER_PREFIX: usize = TAG_LEN + SERVER_HEADER_LEN;
const SERVER_PAYLOAD: usize = DATAGRAM_LIMIT - SERVER_PREFIX;

/// One encrypted client datagram for immediate send.
pub struct SealedVoice {
    bytes: Zeroizing<[u8; DATAGRAM_LIMIT]>,
    len: usize,
}

impl SealedVoice {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// The outer server position and exact deframed payload. Neither establishes
/// the original room, stable speaker identity or burst.
pub struct ServerVoice {
    position: Position,
    bytes: Zeroizing<[u8; SERVER_PAYLOAD]>,
    len: usize,
}

impl ServerVoice {
    pub fn position(&self) -> Position {
        self.position
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// Bit zero denotes the high water mark. Each higher bit represents one
/// earlier position, including positions in the preceding generation.
struct ReceiveWindow {
    highest: Position,
    seen: u64,
}

impl ReceiveWindow {
    fn new(first: Position) -> Self {
        Self {
            highest: first,
            seen: !1, // First is still available. Everything before it is closed.
        }
    }

    // Predict exactly one generation. Never search adjacent keys on a bad tag.
    fn candidate(&self, packet_id: u16) -> Result<(Position, Self), FrameError> {
        let high = self.highest;
        let delta = packet_id.wrapping_sub(high.packet_id) as i16;
        if delta > 0 {
            let generation = high
                .generation
                .checked_add(u32::from(packet_id < high.packet_id))
                .ok_or(FrameError::Exhausted)?;
            let pos = Position {
                generation,
                packet_id,
            };
            let next = Self {
                highest: pos,
                seen: self.seen.checked_shl(delta as u32).unwrap_or(0) | 1,
            };
            return Ok((pos, next));
        }

        // Also rejects the ambiguous half-range distance and old replays.
        let bit = 1u64
            .checked_shl(u32::from(delta.unsigned_abs()))
            .ok_or(FrameError::UnexpectedPacketId)?;
        if self.seen & bit != 0 {
            return Err(FrameError::UnexpectedPacketId);
        }
        let generation = high
            .generation
            .checked_sub(u32::from(packet_id > high.packet_id))
            .ok_or(FrameError::UnexpectedPacketId)?;
        let pos = Position {
            generation,
            packet_id,
        };
        let next = Self {
            highest: high,
            seen: self.seen | bit,
        };
        Ok((pos, next))
    }
}

/// Sole owner of the two Voice positions, independent of Command and ACK.
pub struct VoiceFrames {
    iv: Zeroizing<[u8; 64]>,
    client_id: NonZeroU16,
    inbound: ReceiveWindow,
    outbound: Option<Position>,
}

impl VoiceFrames {
    /// Construct once per fresh established IV with the assigned local client
    /// ID and first unused Voice positions. Never reset or fork for this IV,
    /// even across changes of room, microphone policy or talk burst.
    pub fn new(
        iv: Zeroizing<[u8; 64]>,
        client_id: NonZeroU16,
        next_inbound: Position,
        next_outbound: Position,
    ) -> Self {
        Self {
            iv,
            client_id,
            inbound: ReceiveWindow::new(next_inbound),
            outbound: Some(next_outbound),
        }
    }

    /// The local client slot used by this framing owner.
    pub fn client_id(&self) -> NonZeroU16 {
        self.client_id
    }

    /// Supply this ID to the room encoder on the same serialized send turn.
    pub fn next_packet_id(&self) -> Result<u16, FrameError> {
        Ok(self.outbound.ok_or(FrameError::Exhausted)?.packet_id)
    }

    /// Seal one admitted payload, including a possible header-only end marker.
    /// Caller must enforce current placement and mic policy through send.
    pub fn seal(&mut self, payload: &[u8]) -> Result<SealedVoice, FrameError> {
        if !(3..=CLIENT_PAYLOAD).contains(&payload.len()) {
            return Err(FrameError::InvalidLength);
        }
        let pos = self.outbound.ok_or(FrameError::Exhausted)?;
        let id = pos.packet_id.to_be_bytes();
        if payload[..2] != id {
            return Err(FrameError::UnexpectedPacketId);
        }
        if payload[2] != OPUS_VOICE {
            return Err(FrameError::UnsupportedHeader);
        }

        // Fail closed on encryption error. No send outcome can rewind a nonce.
        self.outbound = None;
        let mut packet = SealedVoice {
            bytes: Zeroizing::new([0; DATAGRAM_LIMIT]),
            len: CLIENT_PREFIX + payload.len(),
        };
        let (prefix, body) = packet.bytes[..packet.len].split_at_mut(CLIENT_PREFIX);
        let (tag, header) = prefix.split_at_mut(TAG_LEN);
        header[..2].copy_from_slice(&id);
        header[2..4].copy_from_slice(&self.client_id.get().to_be_bytes());
        header[4] = PacketKind::Voice as u8;
        body.copy_from_slice(payload);
        let (cipher, nonce) =
            derive_packet(&self.iv, Direction::FromClient, pos, PacketKind::Voice);
        let mac = cipher
            .encrypt_in_place_detached((&*nonce).into(), header, body)
            .map_err(|_| FrameError::EncryptionFailed)?;
        tag.copy_from_slice(&mac);
        self.outbound = pos.successor();
        Ok(packet)
    }

    /// Open a whole datagram. Allow advances of 1..=32767 and up to 63 late
    /// positions. The speaker's inner sequence is independent of this window.
    /// Withhold playback without separate packet-specific origin, roster,
    /// placement and burst checks. Opus validation belongs to the decoder.
    pub fn open(&mut self, datagram: &[u8]) -> Result<ServerVoice, FrameError> {
        if !(SERVER_PREFIX + 5..=DATAGRAM_LIMIT).contains(&datagram.len()) {
            return Err(FrameError::InvalidLength);
        }
        let (tag, packet) = datagram.split_at(TAG_LEN);
        let (header, ciphertext) = packet.split_at(SERVER_HEADER_LEN);
        if header[2] != PacketKind::Voice as u8 {
            return Err(FrameError::UnsupportedHeader);
        }
        let id = u16::from_be_bytes([header[0], header[1]]);
        let (position, next) = self.inbound.candidate(id)?;
        let (cipher, nonce) =
            derive_packet(&self.iv, Direction::FromServer, position, PacketKind::Voice);
        let mut voice = ServerVoice {
            position,
            bytes: Zeroizing::new([0; SERVER_PAYLOAD]),
            len: ciphertext.len(),
        };
        let body = &mut voice.bytes[..voice.len];
        body.copy_from_slice(ciphertext);
        cipher
            .decrypt_in_place_detached((&*nonce).into(), header, body, tag.into())
            .map_err(|_| FrameError::AuthenticationFailed)?;

        // An authenticated outer position counts even if its payload is unsupported.
        self.inbound = next;
        let slot = u16::from_be_bytes([body[2], body[3]]);
        if slot == 0 || slot == self.client_id.get() || body[4] != OPUS_VOICE {
            return Err(FrameError::UnsupportedHeader);
        }
        Ok(voice)
    }
}

#[cfg(test)]
mod tests;
