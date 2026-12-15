//! Isolated client-side framing for established, modern Command traffic.
#![forbid(unsafe_code)]

use aes::Aes128;
use eax::{
    aead::{consts::U8, AeadInPlace, KeyInit},
    Eax,
};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

type CommandCipher = Eax<Aes128, U8>;

const COMMAND: u8 = 2;
const MODERN_COMMAND: u8 = 0x20 | COMMAND;
const DATAGRAM_LIMIT: usize = 500;
const TAG_LEN: usize = 8;
const SERVER_HEADER_LEN: usize = 3;
const CLIENT_HEADER_LEN: usize = 5;

enum Direction {
    FromServer = 0x30,
    FromClient = 0x31,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FrameError {
    InvalidLength,
    UnsupportedHeader,
    UnexpectedPacketId,
    AuthenticationFailed,
    EncryptionFailed,
    Exhausted,
}

/// The first unused packet in one direction, supplied by session establishment.
#[derive(Clone, Copy)]
pub struct Position {
    pub generation: u32,
    pub packet_id: u16,
}

impl Position {
    fn successor(self) -> Option<Self> {
        let (packet_id, wrapped) = self.packet_id.overflowing_add(1);
        Some(Self {
            generation: self.generation.checked_add(u32::from(wrapped))?,
            packet_id,
        })
    }
}

/// The caller can retain these exact bytes for retransmission.
pub struct Datagram(Vec<u8>);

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

/// Sole owner of both cursors for one established client session.
pub struct CommandFrames {
    iv: Zeroizing<[u8; 64]>,
    client_id: u16,
    inbound: Option<Position>,
    outbound: Option<Position>,
}

impl CommandFrames {
    /// Construct once per fresh IV. Never reconstruct from a prior session snapshot.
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
        }
    }

    fn derive(&self, direction: Direction, pos: Position) -> (CommandCipher, Zeroizing<[u8; 16]>) {
        let mut digest = Sha256::new()
            .chain_update([direction as u8, COMMAND])
            .chain_update(pos.generation.to_be_bytes())
            .chain_update(self.iv.as_slice())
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

    /// Seal the next client packet. Length errors leave its position unused.
    pub fn seal(&mut self, command: &[u8]) -> Result<Datagram, FrameError> {
        const OVERHEAD: usize = TAG_LEN + CLIENT_HEADER_LEN;
        if command.is_empty() || command.len() > DATAGRAM_LIMIT - OVERHEAD {
            return Err(FrameError::InvalidLength);
        }

        // An unexpected encryption error must never make this nonce reusable.
        let pos = self.outbound.take().ok_or(FrameError::Exhausted)?;
        let (cipher, nonce) = self.derive(Direction::FromClient, pos);
        let mut frame = Vec::with_capacity(OVERHEAD + command.len());
        frame.extend_from_slice(&[0; TAG_LEN]);
        frame.extend_from_slice(&pos.packet_id.to_be_bytes());
        frame.extend_from_slice(&self.client_id.to_be_bytes());
        frame.push(MODERN_COMMAND);
        frame.extend_from_slice(command);

        let (prefix, body) = frame.split_at_mut(OVERHEAD);
        let (tag, header) = prefix.split_at_mut(TAG_LEN);
        let result = cipher.encrypt_in_place_detached((&*nonce).into(), header, body);
        match result {
            Ok(mac) => tag.copy_from_slice(&mac),
            Err(_) => {
                frame.zeroize();
                return Err(FrameError::EncryptionFailed);
            }
        }
        self.outbound = pos.successor();
        Ok(Datagram(frame))
    }

    /// Accept only the next server packet. Failed opens leave the cursor untouched.
    pub fn open(&mut self, datagram: &[u8]) -> Result<Plaintext, FrameError> {
        let pos = self.inbound.ok_or(FrameError::Exhausted)?;
        if datagram.len() <= TAG_LEN + SERVER_HEADER_LEN || datagram.len() > DATAGRAM_LIMIT {
            return Err(FrameError::InvalidLength);
        }
        let (tag, packet) = datagram
            .split_first_chunk::<TAG_LEN>()
            .ok_or(FrameError::InvalidLength)?;
        let (header, ciphertext) = packet.split_at(SERVER_HEADER_LEN);
        if header[2] != MODERN_COMMAND {
            return Err(FrameError::UnsupportedHeader);
        }
        if header[..2] != pos.packet_id.to_be_bytes() {
            return Err(FrameError::UnexpectedPacketId);
        }

        let (cipher, nonce) = self.derive(Direction::FromServer, pos);
        let mut body = Zeroizing::new(ciphertext.to_vec());
        cipher
            .decrypt_in_place_detached((&*nonce).into(), header, &mut body, tag.into())
            .map_err(|_| FrameError::AuthenticationFailed)?;
        self.inbound = pos.successor();
        Ok(Plaintext(body))
    }
}

#[cfg(test)]
mod tests;
