//! Synchronous room voice on one independently authenticated connection.

use std::{cell::Cell, net::SocketAddr, num::NonZeroU16};
use ts6_audio::{
    wire::{
        self, playout::Burst, IncomingPacket, LocalSlot, MappedSpeaker, PacketKind, PacketOrigin,
        Room, Speech,
    },
    CaptureSender, CaptureSource, PcmFrame,
};
use ts6_command_frames::{
    established::Binding,
    voice::{SealedVoice, VoiceFrames},
    FrameError, Position,
};
use ts6_session::{
    control::{Control, Phase, Snapshot},
    ports::{AudioSource, Clock, Transport},
    roster::{MemberId, Roster},
};

/// Independent evidence for the original encrypted parent, including its
/// full Voice position. Keep the original datagram with this record. Arrival
/// order, the local roster, and the wire speaker slot cannot supply the record.
pub struct PacketEvidence<'a> {
    pub binding: Binding,
    pub position: Position,
    pub datagram: &'a [u8],
    pub origin: PacketOrigin,
    pub burst: Burst,
}

/// Binding and actual source reported by the established ingress path.
pub struct ReceivedVoice<'a> {
    pub binding: Binding,
    pub source: SocketAddr,
    pub datagram: &'a [u8],
    pub evidence: Option<PacketEvidence<'a>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Inactive,
    LocalSlotMismatch,
    WrongSource,
    MissingEvidence,
    EvidenceMismatch,
    Framing(FrameError),
    Room(wire::Error),
}

/// Own the connection's Voice positions on the serialized session owner.
/// Keep this owner across room and capture changes. Drop it on teardown.
pub struct Media<'a> {
    binding: Binding,
    local: LocalSlot,
    current: &'a Cell<Option<Binding>>,
    frames: Option<VoiceFrames>,
}

impl<'a> Media<'a> {
    /// Move the sole framing owner for the verified binding and local slot.
    /// Reject a framing client ID that differs from the local slot. Publish
    /// the live binding independently on this owner and clear it on withdrawal
    /// or uncertainty.
    /// Use a fresh binding and fresh framing after reconnect.
    pub fn new(
        binding: Binding,
        local: LocalSlot,
        current: &'a Cell<Option<Binding>>,
        frames: VoiceFrames,
    ) -> Result<Self, Error> {
        if current.get() != Some(binding)
            || binding.epoch != local.context.epoch.get()
            || binding.peer.port() == 0
            || binding.peer.ip().is_unspecified()
        {
            return Err(Error::Inactive);
        }
        if frames.client_id() != local.slot {
            return Err(Error::LocalSlotMismatch);
        }
        Ok(Self {
            binding,
            local,
            current,
            frames: Some(frames),
        })
    }

    /// The send callback performs one immediate write on the supplied binding.
    /// Keep it synchronous and callback-free through that write.
    pub fn transmit_next<R>(
        &mut self,
        control: &Control<impl Transport, CaptureSource, impl Clock>,
        roster: &mut Roster,
        sender: &mut CaptureSender,
        capture_clock: &impl Clock,
        encode: impl FnOnce(&PcmFrame, &mut [u8]) -> Option<usize>,
        send: impl FnOnce(Binding, &[u8]) -> R,
    ) -> Result<Option<R>, Error> {
        let local = self.local;
        let frames = self.live_frames(control.snapshot())?;
        let room = Room::current(control, roster, local).map_err(Error::Room)?;
        let id = frames.next_packet_id().map_err(Error::Framing)?;
        let sealed = room.transmit_next(control, sender, capture_clock, id, encode, |payload| {
            frames.seal(payload)
        });
        self.send_sealed(control.snapshot(), sender, sealed, send)
    }

    /// Send an end marker only while the original capture remains authorized.
    /// The write uses the same synchronous boundary as an audio frame.
    pub fn transmit_capture_end<R>(
        &mut self,
        control: &Control<impl Transport, CaptureSource, impl Clock>,
        roster: &mut Roster,
        sender: &CaptureSender,
        send: impl FnOnce(Binding, &[u8]) -> R,
    ) -> Result<Option<R>, Error> {
        let local = self.local;
        let frames = self.live_frames(control.snapshot())?;
        let room = Room::current(control, roster, local).map_err(Error::Room)?;
        let id = frames.next_packet_id().map_err(Error::Framing)?;
        let sealed = room.transmit_capture_end(control, sender, id, |payload| frames.seal(payload));
        self.send_sealed(control.snapshot(), sender, sealed, send)
    }

    fn send_sealed<R>(
        &mut self,
        state: Snapshot,
        sender: &CaptureSender,
        sealed: Result<Option<Result<SealedVoice, FrameError>>, wire::Error>,
        send: impl FnOnce(Binding, &[u8]) -> R,
    ) -> Result<Option<R>, Error> {
        self.live_frames(state)?;
        let packet = sealed
            .map_err(Error::Room)?
            .transpose()
            .map_err(Error::Framing)?;
        // Room already checked the token and ring ownership. Control remains
        // borrowed on this owner, but the device callback can close the ring
        // during sealing. Read liveness again immediately before the write.
        Ok(packet
            .filter(|_| !sender.is_closed())
            .map(|packet| send(self.binding, packet.as_bytes())))
    }

    /// Verify framing and original packet evidence before handing off speech.
    /// The slot lookup supplies the current authenticated map independently.
    /// Burst evidence passes through unchanged for the consumer's playout checks.
    pub fn receive<R>(
        &mut self,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        roster: &mut Roster,
        incoming: ReceivedVoice<'_>,
        lookup: impl FnOnce(NonZeroU16) -> Option<MappedSpeaker>,
        deliver: impl FnOnce(MemberId, u16, Speech<'_>, Burst) -> R,
    ) -> Result<R, Error> {
        let binding = self.binding;
        let frames = self.live_frames(control.snapshot())?;
        if incoming.binding != binding || incoming.source != binding.peer {
            return Err(Error::WrongSource);
        }
        let voice = frames.open(incoming.datagram).map_err(Error::Framing)?;
        let evidence = incoming.evidence.ok_or(Error::MissingEvidence)?;
        let position = voice.position();
        if evidence.binding != binding
            || evidence.position.generation != position.generation
            || evidence.position.packet_id != position.packet_id
            || evidence.datagram != incoming.datagram
        {
            return Err(Error::EvidenceMismatch);
        }
        let room = Room::current(control, roster, self.local).map_err(Error::Room)?;
        let packet = IncomingPacket::from_authenticated_parent(
            PacketKind::Voice,
            voice.as_bytes(),
            Some(evidence.origin),
        )
        .map_err(Error::Room)?;
        room.receive(packet, lookup, |member, sequence, speech| {
            self.live_frames(control.snapshot())?;
            Ok(deliver(member, sequence, speech, evidence.burst))
        })
        .map_err(Error::Room)?
    }

    fn live_frames(&mut self, state: Snapshot) -> Result<&mut VoiceFrames, Error> {
        if self.current.get() != Some(self.binding)
            || state.context != self.local.context
            || state.view.phase != Phase::Ready
        {
            self.frames = None;
        }
        self.frames.as_mut().ok_or(Error::Inactive)
    }
}

#[cfg(test)]
mod tests;
