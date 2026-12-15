//! Deframed TeamSpeak room speech. See `docs/voice-wire.md` for the adapter contract.

use crate::{AudioCapture, CaptureSender, CaptureSource, PcmFrame, MAX_CAPTURE_AGE_MS};
use std::collections::BTreeMap;
use std::num::{NonZeroU16, NonZeroU64};
use ts6_session::{
    control::{Context, Control, Cursor, Outcome},
    ports::{AudioSource, Clock, Transport},
    roster::{self, Member, MemberId, Roster},
    ChannelId,
};

pub mod playout;

pub const MAX_OPUS_BYTES: usize = 484;
const OPUS_VOICE: u8 = 4;
const CLIENT_HEADER_BYTES: usize = 3;
const SERVER_HEADER_BYTES: usize = 5;
pub const MAX_CLIENT_PAYLOAD_BYTES: usize = CLIENT_HEADER_BYTES + MAX_OPUS_BYTES;
pub const MAX_SERVER_PAYLOAD_BYTES: usize = SERVER_HEADER_BYTES + MAX_OPUS_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Whisper,
    Truncated,
    Oversized,
    UnsupportedCodec,
    EmptyAudio,
    OutputTooSmall,
    EncodeFailed,
    Roster(roster::Error),
    MembershipUnavailable,
    StaleScope,
    MissingPacketOrigin,
    PacketOriginMismatch,
    LocalIdentity,
    InvalidSpeaker,
    UnmappedSpeaker,
    PendingMove,
    Deafened,
}

/// Opaque encoded speech bytes. The Opus decoder validates the bitstream.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct OpusFrame<'a>(&'a [u8]);

impl std::fmt::Debug for OpusFrame<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpusFrame").finish_non_exhaustive()
    }
}

impl<'a> OpusFrame<'a> {
    pub fn new(bytes: &'a [u8]) -> Result<Self, Error> {
        if bytes.is_empty() {
            return Err(Error::EmptyAudio);
        }
        if bytes.len() > MAX_OPUS_BYTES {
            return Err(Error::Oversized);
        }
        Ok(Self(bytes))
    }

    pub fn as_bytes(self) -> &'a [u8] {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speech<'a> {
    Audio(OpusFrame<'a>),
    End,
}

/// The authenticated parent packet kind, supplied by the transport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketKind {
    Voice,
    Whisper,
}

/// The local slot and UID-derived member bound to this authenticated connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalSlot {
    pub context: Context,
    pub slot: NonZeroU16,
    pub member: MemberId,
}

/// The exact admitted connection, Control cursor and roster observation.
/// Keep the original stamp on any delayed packet or slot evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    cursor: Cursor,
    channel: ChannelId,
    membership_sequence: NonZeroU64,
    local: LocalSlot,
}

/// Provenance authenticated for this specific parent packet before queuing.
/// The room, sender and slot describe the original transmission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketOrigin {
    pub scope: Scope,
    pub room: ChannelId,
    pub sender: MemberId,
    pub slot: NonZeroU16,
}

/// Parsed room speech bound to its original authenticated packet evidence.
pub struct IncomingPacket<'a> {
    origin: PacketOrigin,
    sequence: u16,
    speech: Speech<'a>,
}

impl<'a> IncomingPacket<'a> {
    /// Construct at authenticated ingress before queuing speech. The origin
    /// must come from the authenticated parent carrying these deframed bytes.
    /// A scope sampled on arrival and an identity inferred from the current
    /// slot map cannot supply this evidence.
    pub fn from_authenticated_parent(
        kind: PacketKind,
        bytes: &'a [u8],
        origin: Option<PacketOrigin>,
    ) -> Result<Self, Error> {
        if kind == PacketKind::Whisper {
            return Err(Error::Whisper);
        }
        let origin = origin.ok_or(Error::MissingPacketOrigin)?;
        if origin.room != origin.scope.channel {
            return Err(Error::PacketOriginMismatch);
        }
        if bytes.len() > MAX_SERVER_PAYLOAD_BYTES {
            return Err(Error::Oversized);
        }
        let ([seq_hi, seq_lo, slot_hi, slot_lo, codec], body) = bytes
            .split_first_chunk::<SERVER_HEADER_BYTES>()
            .ok_or(Error::Truncated)?;
        if *codec != OPUS_VOICE {
            return Err(Error::UnsupportedCodec);
        }
        let slot = NonZeroU16::new(u16::from_be_bytes([*slot_hi, *slot_lo]))
            .filter(|slot| *slot != origin.scope.local.slot)
            .ok_or(Error::InvalidSpeaker)?;
        if origin.slot != slot {
            return Err(Error::PacketOriginMismatch);
        }
        if origin.sender == origin.scope.local.member {
            return Err(Error::InvalidSpeaker);
        }
        let speech = if body.is_empty() {
            Speech::End
        } else {
            Speech::Audio(OpusFrame(body))
        };
        Ok(Self {
            origin,
            sequence: u16::from_be_bytes([*seq_hi, *seq_lo]),
            speech,
        })
    }
}

/// Evidence from the authenticated adapter's slot-to-UID map for this scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MappedSpeaker {
    pub scope: Scope,
    pub slot: NonZeroU16,
    pub member: MemberId,
}

/// A verified room view held on the serialized session owner.
pub struct Room<'a> {
    scope: Scope,
    members: &'a BTreeMap<MemberId, Member>,
}

impl<'a> Room<'a> {
    /// Borrow a current membership view. Roster reconciliation belongs on the
    /// session owner, outside the packet codec and device callback.
    pub fn current(
        control: &'a Control<impl Transport, impl AudioSource, impl Clock>,
        roster: &'a mut Roster,
        local: LocalSlot,
    ) -> Result<Self, Error> {
        let state = control.snapshot();
        if local.context != state.context {
            return Err(Error::StaleScope);
        }
        if state.view.deafened {
            return Err(Error::Deafened);
        }
        if state
            .view
            .movement
            .is_some_and(|receipt| receipt.outcome == Outcome::Pending)
        {
            return Err(Error::PendingMove);
        }
        let view = roster.snapshot(control).map_err(Error::Roster)?;
        let membership = view.membership.ok_or(Error::MembershipUnavailable)?;
        let membership_sequence =
            NonZeroU64::new(membership.sequence).ok_or(Error::MembershipUnavailable)?;
        if local.member != membership.local {
            return Err(Error::LocalIdentity);
        }
        Ok(Self {
            scope: Scope {
                cursor: view.cursor,
                channel: view.channel,
                membership_sequence,
                local,
            },
            members: membership.members,
        })
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// Revalidate the original packet evidence against the adapter's current
    /// authenticated slot map and serialize handoff with roster and Control
    /// updates.
    pub fn receive<R>(
        &self,
        packet: IncomingPacket<'_>,
        lookup: impl FnOnce(NonZeroU16) -> Option<MappedSpeaker>,
        deliver: impl FnOnce(MemberId, u16, Speech<'_>) -> R,
    ) -> Result<R, Error> {
        self.receive_mapped(packet, lookup, |speaker, sequence, speech| {
            deliver(speaker.member, sequence, speech)
        })
    }

    fn receive_mapped<R>(
        &self,
        packet: IncomingPacket<'_>,
        lookup: impl FnOnce(NonZeroU16) -> Option<MappedSpeaker>,
        deliver: impl FnOnce(MappedSpeaker, u16, Speech<'_>) -> R,
    ) -> Result<R, Error> {
        let origin = packet.origin;
        if origin.scope != self.scope {
            return Err(Error::StaleScope);
        }
        let speaker = lookup(origin.slot).ok_or(Error::UnmappedSpeaker)?;
        if speaker.scope != self.scope
            || speaker.slot != origin.slot
            || speaker.member != origin.sender
            || !self
                .members
                .get(&origin.sender)
                .is_some_and(|member| member.channel == self.scope.channel)
        {
            return Err(Error::UnmappedSpeaker);
        }
        Ok(deliver(speaker, packet.sequence, packet.speech))
    }

    /// Encode and send one admitted PCM frame through the existing capture
    /// path. The encoder writes into a 484-byte slice and reports its length.
    /// Use the device's monotonic capture clock. The parent reserves the packet
    /// ID and sends synchronously in `send`.
    pub fn transmit_next<R>(
        &self,
        control: &Control<impl Transport, CaptureSource, impl Clock>,
        sender: &mut CaptureSender,
        capture_clock: &impl Clock,
        parent_packet_id: u16,
        encode: impl FnOnce(&PcmFrame, &mut [u8]) -> Option<usize>,
        send: impl FnOnce(&[u8]) -> R,
    ) -> Result<Option<R>, Error> {
        if control.snapshot().cursor() != self.scope.cursor {
            return Err(Error::StaleScope);
        }
        let mut output = [0; MAX_CLIENT_PAYLOAD_BYTES];
        let admitted_ms = capture_clock.now_ms();
        let Some(Some(length)) = sender.transmit_next(control, admitted_ms, |pcm, captured_ms| {
            let started_ms = capture_clock.now_ms();
            if !capture_is_fresh(captured_ms, admitted_ms, started_ms) {
                return None;
            }
            let length = encode(pcm, &mut output[CLIENT_HEADER_BYTES..]);
            let finished_ms = capture_clock.now_ms();
            capture_is_fresh(captured_ms, started_ms, finished_ms).then_some(length)
        }) else {
            return Ok(None);
        };
        // Encoding can overlap a callback closing this capture ring.
        if !sender.can_transmit(control) {
            return Ok(None);
        }
        let length = length.ok_or(Error::EncodeFailed)?;
        let body = &output[CLIENT_HEADER_BYTES..];
        OpusFrame::new(body.get(..length).ok_or(Error::Oversized)?)?;
        let packet = &mut output[..CLIENT_HEADER_BYTES + length];
        write_client_header(packet, parent_packet_id);
        Ok(Some(send(packet)))
    }

    /// Send an end marker for the original native capture registration.
    /// Check ring ownership and liveness immediately before the synchronous send.
    pub fn transmit_capture_end<R>(
        &self,
        control: &Control<impl Transport, CaptureSource, impl Clock>,
        sender: &CaptureSender,
        parent_packet_id: u16,
        send: impl FnOnce(&[u8]) -> R,
    ) -> Result<Option<R>, Error> {
        self.transmit_end_if(
            control.snapshot().cursor(),
            parent_packet_id,
            || sender.can_transmit(control),
            send,
        )
    }

    /// Send a header-only end marker while its original capture token is
    /// still authorized. A closed mic gate suppresses the marker.
    pub fn transmit_end<R>(
        &self,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        capture: AudioCapture,
        parent_packet_id: u16,
        send: impl FnOnce(&[u8]) -> R,
    ) -> Result<Option<R>, Error> {
        self.transmit_end_if(
            control.snapshot().cursor(),
            parent_packet_id,
            || control.can_transmit_audio(capture),
            send,
        )
    }

    fn transmit_end_if<R>(
        &self,
        cursor: Cursor,
        parent_packet_id: u16,
        authorized: impl FnOnce() -> bool,
        send: impl FnOnce(&[u8]) -> R,
    ) -> Result<Option<R>, Error> {
        if cursor != self.scope.cursor {
            return Err(Error::StaleScope);
        }
        let mut output = [0; CLIENT_HEADER_BYTES];
        write_client_header(&mut output, parent_packet_id);
        Ok(authorized().then(|| send(&output)))
    }
}

fn capture_is_fresh(captured_ms: u64, previous_ms: u64, now_ms: u64) -> bool {
    now_ms >= previous_ms
        && now_ms
            .checked_sub(captured_ms)
            .is_some_and(|age| age <= MAX_CAPTURE_AGE_MS)
}

/// Serialize an encoded frame or end marker into caller-owned space. This
/// only writes bytes. Use the room's transmit methods at the send boundary.
pub fn encode_client_payload<'out>(
    parent_packet_id: u16,
    speech: Speech<'_>,
    output: &'out mut [u8],
) -> Result<&'out [u8], Error> {
    let body = match speech {
        Speech::Audio(frame) => frame.as_bytes(),
        Speech::End => &[],
    };
    let packet = output
        .get_mut(..CLIENT_HEADER_BYTES + body.len())
        .ok_or(Error::OutputTooSmall)?;
    write_client_header(packet, parent_packet_id);
    packet[CLIENT_HEADER_BYTES..].copy_from_slice(body);
    Ok(packet)
}

fn write_client_header(packet: &mut [u8], parent_packet_id: u16) {
    packet[..2].copy_from_slice(&parent_packet_id.to_be_bytes());
    packet[2] = OPUS_VOICE;
}

#[cfg(test)]
mod tests;
