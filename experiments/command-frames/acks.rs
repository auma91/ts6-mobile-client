//! Opt-in regular Command ACKs for one established session only.

use super::{
    CommandFrames, Datagram, Direction, FrameError, PacketKind, Plaintext, Position,
    CLIENT_PAYLOAD, COMMAND_LIMIT, FRAGMENT_LIMIT, SERVER_HEADER_LEN, TAG_LEN,
};
use eax::aead::AeadInPlace;
use std::collections::VecDeque;
use zeroize::Zeroizing;

const FIRST_SERVER_ACK: Position = Position {
    generation: 0,
    packet_id: 0,
};

pub enum CommandEvent {
    Pending,
    Complete(Plaintext),
    Retransmission,
}

/// Transport bookkeeping only. Neither outcome proves application success or identity.
#[derive(Debug, PartialEq, Eq)]
pub enum AckEvent {
    Matched(u16),
    Unmatched,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BatchError {
    AcksPending,
    Frame(FrameError),
}

struct Accepted {
    command: Datagram,
    ack: Datagram,
}

/// One unacknowledged client batch and a rolling window of accepted server packets.
/// The caller owns the deadline and retry budget for this session.
pub struct CommandsWithAcks {
    frames: CommandFrames,
    inbound_ack: Option<Position>,
    outbound_ack: Option<Position>,
    accepted: VecDeque<Accepted>,
    pending: Vec<Datagram>,
}

impl CommandsWithAcks {
    /// Supply four independent, first-unused positions at fresh session boundaries.
    pub fn new(
        iv: Zeroizing<[u8; 64]>,
        client_id: u16,
        inbound_command: Position,
        outbound_command: Position,
        inbound_ack: Position,
        outbound_ack: Position,
    ) -> Self {
        Self {
            frames: CommandFrames::new(iv, client_id, inbound_command, outbound_command),
            inbound_ack: Some(inbound_ack),
            outbound_ack: Some(outbound_ack),
            accepted: VecDeque::with_capacity(FRAGMENT_LIMIT),
            pending: Vec::new(),
        }
    }

    /// Initialize framing after sending clientek using this attempt's fresh IV.
    /// The caller must enforce peer pinning, scope and consent.
    pub fn clientek_sent(
        iv: Zeroizing<[u8; 64]>,
        opening: super::opening::OpeningPositions,
    ) -> Self {
        Self::new(
            iv,
            0,
            opening.inbound_command,
            Position {
                generation: 0,
                packet_id: 2,
            },
            FIRST_SERVER_ACK,
            opening.outbound_ack,
        )
    }

    /// Consume the first server ACK only under this attempt's fresh IV.
    /// Require an exact acknowledgement of the just-sent clientek (Command 1).
    /// Keep the resulting positions for clientinit. This checks the session
    /// key only. The owner must enforce peer pinning, scope and consent.
    /// Never try opening placeholders on failure.
    pub fn after_clientek(
        iv: Zeroizing<[u8; 64]>,
        opening: super::opening::OpeningPositions,
        datagram: &[u8],
    ) -> Result<Self, FrameError> {
        let mut owner = Self::clientek_sent(iv, opening);
        if owner.open_ack(FIRST_SERVER_ACK, datagram)? != 1 {
            return Err(FrameError::UnexpectedPacketId);
        }
        owner.inbound_ack = FIRST_SERVER_ACK.successor();
        Ok(owner)
    }

    /// Send the borrowed batch in order before processing further input.
    pub fn seal_command(&mut self, command: &[u8]) -> Result<&[Datagram], BatchError> {
        if self.frames.failed {
            return Err(BatchError::Frame(FrameError::SessionFailed));
        }
        if !self.pending.is_empty() {
            return Err(BatchError::AcksPending);
        }
        if command.is_empty() || command.len() > COMMAND_LIMIT {
            return Err(BatchError::Frame(FrameError::InvalidLength));
        }
        // A batch must fit both the Command stream and the best-case ACK stream.
        Position::check_capacity(self.inbound_ack, command.len().div_ceil(CLIENT_PAYLOAD))
            .map_err(BatchError::Frame)?;
        self.pending = match self.frames.seal_command(command) {
            Ok(packets) => packets,
            Err(FrameError::EncryptionFailed) => return Err(BatchError::Frame(self.fail())),
            Err(error) => return Err(BatchError::Frame(error)),
        };
        Ok(&self.pending)
    }

    /// Exact outstanding bytes, still in send order. Never reseal for retry.
    pub fn pending(&self) -> &[Datagram] {
        &self.pending
    }

    pub(super) fn at_command_boundary(&self) -> bool {
        !self.frames.failed && self.frames.pending.is_none()
    }

    // Only future seals read this field. Both retry windows retain their
    // original authenticated headers, even across the provisional transition.
    pub(super) fn confirm_client_id(&mut self, assigned: std::num::NonZeroU16) -> bool {
        if self.frames.client_id != 0 && self.frames.client_id != assigned.get() {
            return false;
        }
        self.frames.client_id = assigned.get();
        true
    }

    // Only for the consuming teardown path. Keep the original outbound
    // cursor even when prior writes still await transport acknowledgements.
    pub(super) fn seal_disconnect(&mut self) -> Result<Datagram, FrameError> {
        self.frames
            .seal(b"clientdisconnect reasonid=8 reasonmsg=Shutdown")
    }

    /// Each newly accepted server fragment gets one ACK. Exact retries borrow
    /// that same ACK even after the command was delivered or the cursor exhausted.
    pub fn receive(&mut self, datagram: &[u8]) -> Result<(CommandEvent, &Datagram), FrameError> {
        if let Some(index) = self
            .accepted
            .iter()
            .position(|entry| entry.command.as_bytes() == datagram)
        {
            return Ok((CommandEvent::Retransmission, &self.accepted[index].ack));
        }
        let pos = self.outbound_ack.ok_or(self.frames.closed_error())?;
        let command = self.frames.inbound.ok_or(self.frames.closed_error())?;
        let event = match self.frames.receive(datagram) {
            Ok(Some(body)) => CommandEvent::Complete(body),
            Ok(None) if pos.successor().is_some() => CommandEvent::Pending,
            // Never acknowledge a prefix that cannot have an acknowledged end.
            Ok(None) | Err(FrameError::SessionFailed) => return Err(self.fail()),
            Err(error) => return Err(error),
        };

        self.outbound_ack = pos.successor();
        let ack = self
            .frames
            .encrypt_packet(pos, PacketKind::Ack, &command.packet_id.to_be_bytes())
            .map_err(|_| self.fail())?;
        if self.accepted.len() == FRAGMENT_LIMIT {
            self.accepted.pop_front();
        }
        self.accepted.push_back(Accepted {
            command: Datagram(Zeroizing::new(datagram.to_vec())),
            ack,
        });
        Ok((event, &self.accepted.back().unwrap().ack))
    }

    /// Consume exactly the next authenticated ACK position, even for an
    /// unmatched target. Never let such a packet match a future send on replay.
    pub fn receive_ack(&mut self, datagram: &[u8]) -> Result<AckEvent, FrameError> {
        let pos = self.inbound_ack.ok_or(self.frames.closed_error())?;
        let id = self.open_ack(pos, datagram)?;
        self.inbound_ack = pos.successor();

        // One batch has at most 135 consecutive IDs, distinct even across zero.
        let target = id.to_be_bytes();
        if let Some(index) = self
            .pending
            .iter()
            .position(|packet| packet.as_bytes()[TAG_LEN..TAG_LEN + 2] == target)
        {
            self.pending.remove(index);
            return Ok(AckEvent::Matched(id));
        }
        // Only an unmatched ACK can reduce the available positions faster
        // than the number of packets still awaiting acknowledgement.
        if Position::check_capacity(self.inbound_ack, self.pending.len()).is_err() {
            return Err(self.fail());
        }
        Ok(AckEvent::Unmatched)
    }

    fn open_ack(&self, pos: Position, datagram: &[u8]) -> Result<u16, FrameError> {
        if datagram.len() != TAG_LEN + SERVER_HEADER_LEN + 2 {
            return Err(FrameError::InvalidLength);
        }
        let (tag, packet) = datagram.split_at(TAG_LEN);
        let (header, ciphertext) = packet.split_at(SERVER_HEADER_LEN);
        if header[2] != PacketKind::Ack as u8 {
            return Err(FrameError::UnsupportedHeader);
        }
        if header[..2] != pos.packet_id.to_be_bytes() {
            return Err(FrameError::UnexpectedPacketId);
        }
        let mut body = Zeroizing::new([ciphertext[0], ciphertext[1]]);
        let (cipher, nonce) = self
            .frames
            .derive_for(Direction::FromServer, pos, PacketKind::Ack);
        cipher
            .decrypt_in_place_detached((&*nonce).into(), header, &mut body[..], tag.into())
            .map_err(|_| FrameError::AuthenticationFailed)?;
        Ok(u16::from_be_bytes(*body))
    }

    fn fail(&mut self) -> FrameError {
        self.accepted.clear();
        self.pending.clear();
        self.inbound_ack = None;
        self.outbound_ack = None;
        self.frames.fail_session()
    }

    /// Discard both windows. Report unfinished input or outstanding transport ACKs.
    pub fn finish(self) -> Result<(), BatchError> {
        self.frames.finish().map_err(BatchError::Frame)?;
        if self.pending.is_empty() {
            Ok(())
        } else {
            Err(BatchError::AcksPending)
        }
    }
}
