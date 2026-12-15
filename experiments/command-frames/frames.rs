//! Established Command framing and a separate untrusted opening receiver.
#![forbid(unsafe_code)]

pub mod acks;
pub mod clientek;
pub mod established;
pub mod opening;
pub mod voice;

use aes::Aes128;
use eax::{
    aead::{consts::U8, AeadInPlace, KeyInit},
    Eax,
};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

type CommandCipher = Eax<Aes128, U8>;

const MODERN_COMMAND: u8 = 0x20 | 2;
const BOUNDARY: u8 = MODERN_COMMAND | 0x10;
const DATAGRAM_LIMIT: usize = 500;
const TAG_LEN: usize = 8;
const SERVER_HEADER_LEN: usize = 3;
const CLIENT_HEADER_LEN: usize = 5;
const CLIENT_PAYLOAD: usize = DATAGRAM_LIMIT - TAG_LEN - CLIENT_HEADER_LEN;
const COMMAND_LIMIT: usize = 64 * 1024;
const FRAGMENT_LIMIT: usize = COMMAND_LIMIT.div_ceil(CLIENT_PAYLOAD);

enum Direction {
    FromServer = 0x30,
    FromClient = 0x31,
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum PacketKind {
    Voice = 0,
    Command = MODERN_COMMAND,
    Boundary = BOUNDARY,
    Ack = 6,
}

fn derive_packet(
    iv: &[u8; 64],
    direction: Direction,
    pos: Position,
    kind: PacketKind,
) -> (CommandCipher, Zeroizing<[u8; 16]>) {
    // Only the low type nibble participates in derivation. Flags are AAD.
    let mut digest = Sha256::new()
        .chain_update([direction as u8, kind as u8 & 0x0f])
        .chain_update(pos.generation.to_be_bytes())
        .chain_update(iv.as_slice())
        .finalize();
    let [hi, lo] = pos.packet_id.to_be_bytes();
    digest[0] ^= hi;
    digest[1] ^= lo;
    let mut key = Zeroizing::new([0; 16]);
    let mut nonce = Zeroizing::new([0; 16]);
    key.copy_from_slice(&digest[..16]);
    nonce.copy_from_slice(&digest[16..]);
    digest.as_mut_slice().zeroize();
    (CommandCipher::new((&*key).into()), nonce)
}

#[derive(Debug, PartialEq, Eq)]
pub enum FrameError {
    InvalidLength,
    UnsupportedHeader,
    UnexpectedPacketId,
    AuthenticationFailed,
    EncryptionFailed,
    Exhausted,
    AssemblyPending,
    IncompleteCommand,
    SessionFailed,
}

/// The first unused packet in one direction, supplied by session establishment.
#[derive(Clone, Copy)]
pub struct Position {
    pub generation: u32,
    pub packet_id: u16,
}

impl Position {
    fn check_capacity(mut next: Option<Self>, count: usize) -> Result<(), FrameError> {
        for _ in 0..count {
            next = next.ok_or(FrameError::Exhausted)?.successor();
        }
        Ok(())
    }

    fn successor(self) -> Option<Self> {
        let (packet_id, wrapped) = self.packet_id.overflowing_add(1);
        Some(Self {
            generation: self.generation.checked_add(u32::from(wrapped))?,
            packet_id,
        })
    }
}

/// The caller can retain these exact bytes for retransmission.
pub struct Datagram(Zeroizing<Vec<u8>>);

impl Datagram {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Authenticated opaque bytes. Command syntax and permissions are out of scope.
pub struct Plaintext(Zeroizing<Vec<u8>>);

impl Plaintext {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

struct Assembly {
    bytes: Zeroizing<Vec<u8>>,
    fragments: usize,
}

/// Sole owner of both cursors for one established client session.
pub struct CommandFrames {
    iv: Zeroizing<[u8; 64]>,
    client_id: u16,
    inbound: Option<Position>,
    outbound: Option<Position>,
    pending: Option<Assembly>,
    failed: bool,
}

impl CommandFrames {
    /// Construct once per fresh IV at known command boundaries in both directions.
    pub fn new(
        iv: Zeroizing<[u8; 64]>,
        client_id: u16,
        next_inbound: Position,
        next_outbound: Position,
    ) -> Self {
        Self {
            iv,
            client_id,
            inbound: Some(next_inbound),
            outbound: Some(next_outbound),
            pending: None,
            failed: false,
        }
    }

    fn derive(&self, direction: Direction, pos: Position) -> (CommandCipher, Zeroizing<[u8; 16]>) {
        self.derive_for(direction, pos, PacketKind::Command)
    }

    fn derive_for(
        &self,
        direction: Direction,
        pos: Position,
        kind: PacketKind,
    ) -> (CommandCipher, Zeroizing<[u8; 16]>) {
        derive_packet(&self.iv, direction, pos, kind)
    }

    /// Seal a complete command that fits in one client packet.
    pub fn seal(&mut self, command: &[u8]) -> Result<Datagram, FrameError> {
        if command.is_empty() || command.len() > CLIENT_PAYLOAD {
            return Err(FrameError::InvalidLength);
        }
        self.seal_packet(command, PacketKind::Command)
    }

    /// Seal a whole command. Retain the ordered datagrams for exact retransmission.
    pub fn seal_command(&mut self, command: &[u8]) -> Result<Vec<Datagram>, FrameError> {
        if command.is_empty() || command.len() > COMMAND_LIMIT {
            return Err(FrameError::InvalidLength);
        }
        let chunks = command.chunks(CLIENT_PAYLOAD);
        let count = chunks.len();
        // Prove every position exists before using the first nonce.
        Position::check_capacity(self.outbound, count).map_err(|_| self.closed_error())?;

        let mut packets = Vec::with_capacity(count);
        for (i, chunk) in chunks.enumerate() {
            let boundary = count > 1 && (i == 0 || i + 1 == count);
            let kind = if boundary {
                PacketKind::Boundary
            } else {
                PacketKind::Command
            };
            packets.push(self.seal_packet(chunk, kind)?);
        }
        Ok(packets)
    }

    fn seal_packet(&mut self, command: &[u8], kind: PacketKind) -> Result<Datagram, FrameError> {
        // An unexpected encryption error must never make this nonce reusable.
        let pos = self.outbound.take().ok_or(self.closed_error())?;
        let packet = self.encrypt_packet(pos, kind, command)?;
        self.outbound = pos.successor();
        Ok(packet)
    }

    fn encrypt_packet(
        &self,
        pos: Position,
        kind: PacketKind,
        payload: &[u8],
    ) -> Result<Datagram, FrameError> {
        const OVERHEAD: usize = TAG_LEN + CLIENT_HEADER_LEN;
        let (cipher, nonce) = self.derive_for(Direction::FromClient, pos, kind);
        let mut frame = Zeroizing::new(Vec::with_capacity(OVERHEAD + payload.len()));
        frame.extend_from_slice(&[0; TAG_LEN]);
        frame.extend_from_slice(&pos.packet_id.to_be_bytes());
        frame.extend_from_slice(&self.client_id.to_be_bytes());
        frame.push(kind as u8);
        frame.extend_from_slice(payload);

        let (prefix, body) = frame.split_at_mut(OVERHEAD);
        let (tag, header) = prefix.split_at_mut(TAG_LEN);
        let mac = cipher
            .encrypt_in_place_detached((&*nonce).into(), header, body)
            .map_err(|_| FrameError::EncryptionFailed)?;
        tag.copy_from_slice(&mac);
        Ok(Datagram(frame))
    }

    /// Single-packet compatibility path. Never consume a boundary or continuation.
    pub fn open(&mut self, datagram: &[u8]) -> Result<Plaintext, FrameError> {
        if self.pending.is_some() {
            return Err(FrameError::AssemblyPending);
        }
        self.open_packet(datagram, false).map(|(_, body)| body)
    }

    /// Accept the next server packet. None consumes a fragment without delivering bytes.
    /// On timeout or ambiguous truncation, drop the entire session.
    pub fn receive(&mut self, datagram: &[u8]) -> Result<Option<Plaintext>, FrameError> {
        let (boundary, body) = self.open_packet(datagram, true)?;
        if self.pending.is_none() && !boundary {
            return Ok(Some(body));
        }

        let last = boundary && self.pending.is_some();
        let mut assembly = self.pending.take().unwrap_or_else(|| Assembly {
            // Never reallocate and leave an old plaintext allocation behind.
            bytes: Zeroizing::new(Vec::with_capacity(COMMAND_LIMIT)),
            fragments: 0,
        });
        assembly.fragments += 1;
        let total = assembly.bytes.len() + body.as_bytes().len();
        // A non-final fragment must leave space and a packet ID for the end marker.
        let reserve = usize::from(!last);
        if total + reserve > COMMAND_LIMIT
            || assembly.fragments + reserve > FRAGMENT_LIMIT
            || (!last && self.inbound.is_none())
        {
            return Err(self.fail_session());
        }
        assembly.bytes.extend_from_slice(body.as_bytes());
        if last {
            Ok(Some(Plaintext(assembly.bytes)))
        } else {
            self.pending = Some(assembly);
            Ok(None)
        }
    }

    /// Consume the session at end of input or on cancellation. Never resume a prefix.
    pub fn finish(self) -> Result<(), FrameError> {
        if self.failed {
            Err(FrameError::SessionFailed)
        } else if self.pending.is_some() {
            Err(FrameError::IncompleteCommand)
        } else {
            Ok(())
        }
    }

    fn fail_session(&mut self) -> FrameError {
        self.pending = None;
        self.inbound = None;
        self.outbound = None;
        self.iv.zeroize();
        self.failed = true;
        FrameError::SessionFailed
    }

    fn closed_error(&self) -> FrameError {
        if self.failed {
            FrameError::SessionFailed
        } else {
            FrameError::Exhausted
        }
    }

    fn open_packet(
        &mut self,
        datagram: &[u8],
        allow_fragments: bool,
    ) -> Result<(bool, Plaintext), FrameError> {
        let pos = self.inbound.ok_or(self.closed_error())?;
        if datagram.len() < TAG_LEN + SERVER_HEADER_LEN || datagram.len() > DATAGRAM_LIMIT {
            return Err(FrameError::InvalidLength);
        }
        let (tag, packet) = datagram
            .split_first_chunk::<TAG_LEN>()
            .ok_or(FrameError::InvalidLength)?;
        let (header, ciphertext) = packet.split_at(SERVER_HEADER_LEN);
        let boundary = header[2] == BOUNDARY;
        if boundary && !allow_fragments {
            return Err(FrameError::UnsupportedHeader);
        }
        let invalid = if ciphertext.is_empty() {
            Some(FrameError::InvalidLength)
        } else if !boundary && header[2] != MODERN_COMMAND {
            Some(FrameError::UnsupportedHeader)
        } else {
            None
        };
        if header[..2] != pos.packet_id.to_be_bytes() {
            return Err(invalid.unwrap_or(FrameError::UnexpectedPacketId));
        }

        let (cipher, nonce) = self.derive(Direction::FromServer, pos);
        let mut body = Zeroizing::new(ciphertext.to_vec());
        if cipher
            .decrypt_in_place_detached((&*nonce).into(), header, &mut body, tag.into())
            .is_err()
        {
            return Err(invalid.unwrap_or(FrameError::AuthenticationFailed));
        }
        // Only authenticated input can make a framing error terminal.
        if invalid.is_some() {
            return Err(self.fail_session());
        }
        self.inbound = pos.successor();
        Ok((boundary, Plaintext(body)))
    }
}

#[cfg(test)]
mod tests;
