//! Synchronous room voice on one independently authenticated connection.

use std::{cell::Cell, net::SocketAddr};
use ts6_audio::{
    wire::{
        self, playout::Burst, IncomingPacket, LocalSlot, MappedSpeaker, PacketKind, PacketOrigin,
        Room, Speech,
    },
    CaptureGuard, CaptureSender, CaptureSource, PcmFrame,
};
use ts6_command_frames::{
    established::Binding,
    voice::{SealedVoice, VoiceFrames},
    FrameError, Position,
};
use ts6_session::{
    control::{Control, Phase, Snapshot},
    ports::{AudioSource, Clock, Transport},
    roster::{MemberId, Roster, Stamp},
};

/// Independent evidence for the original encrypted parent, including its
/// full Voice position. Keep the original datagram with this record. Arrival
/// order, the local roster, and the wire speaker slot cannot supply the record.
pub struct PacketEvidence<'a> {
    pub binding: Binding,
    pub position: Position,
    pub datagram: &'a [u8],
    pub origin: PacketOrigin,
    /// Original completed enter-view stamp for the authenticated slot map.
    pub roster_stamp: Stamp,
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
    active: Option<Active>,
}

struct Active {
    frames: VoiceFrames,
    capture: Option<CaptureGuard>,
}

impl Active {
    fn capture_frames(
        &mut self,
        control: &Control<impl Transport, CaptureSource, impl Clock>,
        sender: &CaptureSender,
    ) -> &mut VoiceFrames {
        // Control closes the previous ring before issuing a fresh registration.
        if self.capture.as_ref().is_none_or(CaptureGuard::is_closed) {
            self.capture = sender.guard(control);
        }
        &mut self.frames
    }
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
            active: Some(Active {
                frames,
                capture: None,
            }),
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
        let active = self.live(control.snapshot())?;
        let room = Room::current(control, roster, local).map_err(Error::Room)?;
        let frames = active.capture_frames(control, sender);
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
        let active = self.live(control.snapshot())?;
        let room = Room::current(control, roster, local).map_err(Error::Room)?;
        let frames = active.capture_frames(control, sender);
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
        self.live(state)?;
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
    /// Resolve slots against the roster's exact authenticated observation.
    /// Burst evidence passes through unchanged for the consumer's playout checks.
    pub fn receive<R>(
        &mut self,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        roster: &mut Roster,
        incoming: ReceivedVoice<'_>,
        deliver: impl FnOnce(MemberId, u16, Speech<'_>, Burst) -> R,
    ) -> Result<R, Error> {
        let binding = self.binding;
        let active = self.live(control.snapshot())?;
        if incoming.binding != binding || incoming.source != binding.peer {
            return Err(Error::WrongSource);
        }
        let voice = active
            .frames
            .open(incoming.datagram)
            .map_err(Error::Framing)?;
        let evidence = incoming.evidence.ok_or(Error::MissingEvidence)?;
        let position = voice.position();
        if evidence.binding != binding
            || evidence.position.generation != position.generation
            || evidence.position.packet_id != position.packet_id
            || evidence.datagram != incoming.datagram
        {
            return Err(Error::EvidenceMismatch);
        }
        let local = self.local;
        let stamp = evidence.roster_stamp;
        let slot = evidence.origin.slot;
        let speaker = roster
            .resolve_slot(control, stamp, local.slot)
            .filter(|identity| identity.member.id == local.member)
            .and_then(|_| roster.resolve_slot(control, stamp, slot))
            .map(|identity| identity.member.id);
        let room = Room::current(control, roster, local).map_err(Error::Room)?;
        let packet = IncomingPacket::from_authenticated_parent(
            PacketKind::Voice,
            voice.as_bytes(),
            Some(evidence.origin),
        )
        .map_err(Error::Room)?;
        let mapped = speaker.map(|member| MappedSpeaker {
            scope: room.scope(),
            slot,
            member,
        });
        room.receive(
            packet,
            |_| mapped,
            |member, sequence, speech| {
                self.live(control.snapshot())?;
                Ok(deliver(member, sequence, speech, evidence.burst))
            },
        )
        .map_err(Error::Room)?
    }

    fn live(&mut self, state: Snapshot) -> Result<&mut Active, Error> {
        if self.current.get() != Some(self.binding)
            || state.context != self.local.context
            || state.view.phase != Phase::Ready
        {
            self.active = None;
        }
        self.active.as_mut().ok_or(Error::Inactive)
    }
}

#[cfg(test)]
mod tests;
