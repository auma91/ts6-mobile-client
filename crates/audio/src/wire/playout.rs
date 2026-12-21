//! Bounded receive playout on the serialized session worker.

use super::{IncomingPacket, MappedSpeaker, OpusFrame, Room, Scope, Speech, MAX_OPUS_BYTES};
use crate::{
    Mixer, PacketAdmission, PcmFrame, SpeakerGain, FRAME_MS, FRAME_SAMPLES, JITTER_DELAY_MS,
    JITTER_FRAMES, MAX_SPEAKERS,
};
use std::num::{NonZeroU16, NonZeroU64};
use ts6_session::roster::MemberId;

const INITIAL_REORDER_FRAMES: u16 = (JITTER_DELAY_MS / FRAME_MS) as u16;

/// Packet-specific evidence from the adapter. Generations increase per mapped
/// speaker. Every packet in a generation carries the same first sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Burst {
    pub generation: NonZeroU64,
    pub first_sequence: u16,
}

/// Keep the receive route and burst attached from ingress through delivery.
pub struct Packet<'a> {
    pub voice: IncomingPacket<'a>,
    pub route: NonZeroU64,
    pub burst: Burst,
}

/// Caller-supplied decoder on the worker. Reset discards all history for the
/// member. Decode must validate Opus and report exactly one 48 kHz mono frame.
pub trait Decoder {
    fn reset(&mut self, member: MemberId);
    fn decode(
        &mut self,
        member: MemberId,
        opus: OpusFrame<'_>,
        output: &mut PcmFrame,
    ) -> Option<usize>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Wire(super::Error),
    StaleRoute,
    SlotConflict,
    SpeakerLimit,
    RetiredBurst,
    AmbiguousBurst,
    Clock,
}

struct Encoded {
    offset: u16,
    len: usize,
    bytes: [u8; MAX_OPUS_BYTES],
}

struct Schedule {
    first_offset: u16,
    first_ms: u64,
    earliest_offset: u16,
}

impl Schedule {
    fn offset_at(&self, tick_ms: u64) -> Option<u64> {
        let elapsed = tick_ms.checked_sub(self.first_ms)?;
        Some(u64::from(self.first_offset) + elapsed / FRAME_MS)
    }
}

struct Timeline {
    burst: Burst,
    schedule: Option<Schedule>,
    end: Option<u16>,
    highest_audio: Option<u16>,
    min_offset: u16,
    play_through: Option<u16>,
    slots: [Option<Encoded>; JITTER_FRAMES],
    invalid: bool,
}

impl Timeline {
    fn new(burst: Burst) -> Self {
        Self {
            burst,
            schedule: None,
            end: None,
            highest_audio: None,
            min_offset: 0,
            play_through: None,
            slots: std::array::from_fn(|_| None),
            invalid: false,
        }
    }

    fn retire_schedule(&mut self, now_ms: u64) {
        if let Some(expired) = self
            .schedule
            .take()
            .and_then(|schedule| schedule.offset_at(now_ms))
        {
            self.min_offset = self
                .min_offset
                .max((expired + 1).min(u64::from(u16::MAX)) as u16);
        }
        if let Some(highest) = self.highest_audio {
            self.min_offset = self.min_offset.max(highest + 1);
        }
        if let Some(end) = self.end {
            self.min_offset = self.min_offset.max(end);
        }
        self.play_through = None;
    }

    fn queue(
        &mut self,
        sequence: u16,
        speech: Speech<'_>,
        next_tick_ms: u64,
        now_ms: u64,
    ) -> Result<PacketAdmission, Error> {
        let offset = sequence.wrapping_sub(self.burst.first_sequence);
        if (self.end == Some(offset) && speech == Speech::End)
            || self.slots[slot_for(offset)]
                .as_ref()
                .is_some_and(|frame| frame.offset == offset && matches!(speech, Speech::Audio(_)))
        {
            return Ok(PacketAdmission::Duplicate);
        }
        let contradicts_end = match speech {
            Speech::Audio(_) => self.end.is_some_and(|end| offset >= end),
            Speech::End => {
                self.end.is_some() || self.play_through.is_some_and(|last| offset <= last)
            }
        };
        if contradicts_end {
            return Err(Error::AmbiguousBurst);
        }
        if speech == Speech::End {
            // Even a late or out-of-window marker closes the sequence range.
            // Only an in-window marker can prove additional playout ticks.
            self.end = Some(offset);
        } else {
            // The final offset belongs to the end marker. Audio may not
            // consume a position that will alias the start on the next step.
            if offset == u16::MAX {
                return Err(Error::AmbiguousBurst);
            }
            self.highest_audio = self.highest_audio.max(Some(offset));
        }
        if offset < self.min_offset {
            return Ok(PacketAdmission::Late);
        }
        if self.schedule.is_none() {
            self.schedule = Some(Schedule {
                first_offset: offset,
                first_ms: first_tick(next_tick_ms, now_ms)?,
                earliest_offset: self
                    .min_offset
                    .max(offset.saturating_sub(INITIAL_REORDER_FRAMES)),
            });
        }
        let schedule = self.schedule.as_mut().expect("schedule initialized above");
        if offset < schedule.first_offset {
            if offset < schedule.earliest_offset
                || now_ms > schedule.first_ms
                || next_tick_ms > schedule.first_ms
            {
                return Ok(PacketAdmission::Late);
            }
            if self
                .play_through
                .is_some_and(|last| usize::from(last.saturating_sub(offset)) >= JITTER_FRAMES)
            {
                return Ok(PacketAdmission::OutsideWindow);
            }
            schedule.first_offset = offset;
        }
        let deadline = schedule
            .first_ms
            .checked_add(u64::from(offset - schedule.first_offset) * FRAME_MS)
            .ok_or(Error::Clock)?;
        if deadline < now_ms || deadline < next_tick_ms {
            return Ok(PacketAdmission::Late);
        }
        let head = schedule.first_ms.max(tick_at(next_tick_ms, now_ms));
        if deadline - head >= JITTER_FRAMES as u64 * FRAME_MS {
            return Ok(PacketAdmission::OutsideWindow);
        }
        match speech {
            Speech::Audio(opus) => {
                let body = opus.as_bytes();
                let mut frame = Encoded {
                    offset,
                    len: body.len(),
                    bytes: [0; MAX_OPUS_BYTES],
                };
                frame.bytes[..body.len()].copy_from_slice(body);
                self.slots[slot_for(offset)] = Some(frame);
                self.play_through = self.play_through.max(Some(offset));
            }
            Speech::End => self.play_through = offset.checked_sub(1),
        }
        Ok(PacketAdmission::Queued)
    }
}

struct Speaker {
    mapped: MappedSpeaker,
    timeline: Timeline,
    last_decoded: Option<u16>,
    // None until a packet is queued for this speaker on the current binding.
    gain: Option<SpeakerGain>,
}

impl Speaker {
    fn reset_decoder(&mut self, decoder: &mut impl Decoder) {
        if self.last_decoded.take().is_some() {
            decoder.reset(self.mapped.member);
        }
    }

    fn clear(&mut self, decoder: &mut impl Decoder, mixer: &mut Mixer) {
        self.reset_decoder(decoder);
        self.timeline.slots.fill_with(|| None);
        mixer.remove(self.mapped.member.0);
    }

    fn prepare_tick(&mut self, tick_ms: u64, decoder: &mut impl Decoder, mixer: &mut Mixer) {
        let Some(gain) = self.gain else {
            return;
        };
        let Some(offset) = self
            .timeline
            .schedule
            .as_ref()
            .and_then(|schedule| schedule.offset_at(tick_ms))
        else {
            return;
        };
        if self.timeline.invalid
            || self
                .timeline
                .play_through
                .is_none_or(|last| offset > u64::from(last))
        {
            // With no evidence of another tick, stop the jitter playhead
            // before it can conceal an end marker or an unproven tail.
            self.clear(decoder, mixer);
            return;
        }
        let offset = offset as u16;
        for frame in &mut self.timeline.slots {
            if frame.as_ref().is_some_and(|frame| frame.offset < offset) {
                *frame = None;
            }
        }
        let slot = &mut self.timeline.slots[slot_for(offset)];
        if !slot.as_ref().is_some_and(|frame| frame.offset == offset) {
            // Mixer supplies its existing loss behavior for an evidenced gap.
            self.reset_decoder(decoder);
            return;
        }
        let frame = slot.take().expect("matching slot checked above");
        if self.last_decoded != offset.checked_sub(1) {
            self.reset_decoder(decoder);
        }
        let member = self.mapped.member;
        let mut pcm = [0; FRAME_SAMPLES];
        self.last_decoded = Some(offset);
        if decoder.decode(member, OpusFrame(&frame.bytes[..frame.len]), &mut pcm)
            != Some(FRAME_SAMPLES)
        {
            self.reset_decoder(decoder);
            return;
        }
        mixer.set_gain(member.0, gain);
        // Encoded admission already applied the jitter delay and deadline.
        // Seed a new PCM playhead at this aligned tick, without a second delay.
        let admission = mixer.push(
            member.0,
            offset,
            pcm,
            tick_ms.saturating_sub(JITTER_DELAY_MS),
        );
        debug_assert_eq!(admission, Some(PacketAdmission::Queued));
    }
}

/// Owns the mixer and at most one bounded encoded timeline per mapped slot.
/// The host synchronizes authority and revokes any device queue separately.
pub struct Playout<D: Decoder> {
    decoder: D,
    mixer: Mixer,
    speakers: Vec<Speaker>,
    binding: Option<(Scope, NonZeroU64)>,
    speaker_scope: Option<Scope>,
    last_route: Option<NonZeroU64>,
    blocked: bool,
    next_tick_ms: Option<u64>,
    last_ms: u64,
}

impl<D: Decoder> Playout<D> {
    pub fn new(decoder: D) -> Self {
        Self {
            decoder,
            mixer: Mixer::new(0),
            speakers: Vec::with_capacity(MAX_SPEAKERS),
            binding: None,
            speaker_scope: None,
            last_route: None,
            blocked: false,
            next_tick_ms: None,
            last_ms: 0,
        }
    }

    /// Synchronize immediately on room/roster changes or route replacement.
    /// Pass None whenever Room::current cannot grant receive authority.
    /// Use increasing IDs for new routes. A retired route cannot be rebound.
    pub fn sync(
        &mut self,
        room: Option<&Room<'_>>,
        route: NonZeroU64,
        now_ms: u64,
    ) -> Result<(), Error> {
        let stale_route = room.is_some()
            && self.binding.is_none_or(|(_, active)| route != active)
            && self.last_route.is_some_and(|last| route <= last);
        let binding = room
            .filter(|_| !stale_route)
            .map(|room| (room.scope(), route));
        if self.binding != binding {
            self.retire_playout(now_ms);
            self.mixer.reset_playout(now_ms);
            if let Some((scope, _)) = binding {
                if self.speaker_scope != Some(scope) {
                    self.speakers.clear();
                    self.speaker_scope = Some(scope);
                    self.blocked = false;
                }
                self.last_route = Some(route);
            }
            self.binding = binding;
            self.next_tick_ms = binding.map(|_| now_ms);
            self.last_ms = now_ms;
        }
        if stale_route {
            return Err(Error::StaleRoute);
        }
        Ok(())
    }

    fn retire_playout(&mut self, now_ms: u64) {
        for speaker in &mut self.speakers {
            speaker.clear(&mut self.decoder, &mut self.mixer);
            speaker.timeline.retire_schedule(now_ms);
            speaker.gain = None;
        }
    }

    /// Set gain for an exact speaker already admitted on the active binding.
    /// The target and route must be the ones observed when the intent was made.
    pub fn set_gain(
        &mut self,
        target: MappedSpeaker,
        route: NonZeroU64,
        gain: SpeakerGain,
    ) -> bool {
        if self.blocked || self.binding != Some((target.scope, route)) {
            return false;
        }
        let Some(current) = self
            .speakers
            .iter_mut()
            .find(|speaker| speaker.mapped == target)
            .and_then(|speaker| speaker.gain.as_mut())
        else {
            return false;
        };
        *current = gain;
        // Apply to existing PCM history too, including the next concealed frame.
        // Leave PCM registration to the first successful decode.
        if self.mixer.stats(target.member.0).is_some() {
            self.mixer.set_gain(target.member.0, gain);
        }
        true
    }

    pub fn receive(
        &mut self,
        room: &Room<'_>,
        packet: Packet<'_>,
        lookup: impl FnOnce(NonZeroU16) -> Option<MappedSpeaker>,
        now_ms: u64,
    ) -> Result<PacketAdmission, Error> {
        if self.binding != Some((room.scope(), packet.route)) {
            return Err(Error::StaleRoute);
        }
        if self.blocked {
            return Err(Error::SlotConflict);
        }
        let next = self.next_tick_ms.ok_or(Error::Clock)?;
        if now_ms < self.last_ms {
            return Err(Error::Clock);
        }
        self.last_ms = now_ms;
        room.receive_mapped(packet.voice, lookup, |mapped, sequence, speech| {
            self.queue(mapped, packet.burst, sequence, speech, next, now_ms)
        })
        .map_err(Error::Wire)?
    }

    fn queue(
        &mut self,
        mapped: MappedSpeaker,
        burst: Burst,
        sequence: u16,
        speech: Speech<'_>,
        next_tick_ms: u64,
        now_ms: u64,
    ) -> Result<PacketAdmission, Error> {
        let index = self.speakers.iter().position(|speaker| {
            speaker.mapped.slot == mapped.slot || speaker.mapped.member == mapped.member
        });
        let speaker = if let Some(index) = index {
            if self.speakers[index].mapped != mapped {
                // Slot changes require a fresh roster observation, even if
                // both purported occupants are in the room.
                self.retire_playout(now_ms);
                self.blocked = true;
                return Err(Error::SlotConflict);
            }
            &mut self.speakers[index]
        } else {
            if self.speakers.len() == MAX_SPEAKERS {
                return Err(Error::SpeakerLimit);
            }
            self.speakers.push(Speaker {
                mapped,
                timeline: Timeline::new(burst),
                last_decoded: None,
                gain: None,
            });
            self.speakers.last_mut().expect("speaker registered above")
        };
        if burst.generation < speaker.timeline.burst.generation {
            return Err(Error::RetiredBurst);
        }
        if burst.generation > speaker.timeline.burst.generation {
            speaker.clear(&mut self.decoder, &mut self.mixer);
            speaker.timeline = Timeline::new(burst);
        }
        let result = if speaker.timeline.burst == burst && !speaker.timeline.invalid {
            speaker
                .timeline
                .queue(sequence, speech, next_tick_ms, now_ms)
        } else {
            Err(Error::AmbiguousBurst)
        };
        if result == Err(Error::AmbiguousBurst) {
            speaker.clear(&mut self.decoder, &mut self.mixer);
            speaker.timeline.invalid = true;
        }
        if result == Ok(PacketAdmission::Queued) {
            speaker.gain.get_or_insert(SpeakerGain::UNITY);
        }
        result
    }

    /// Decode at most one packet per speaker for the latest due 20 ms tick.
    /// The output is untouched when there is no current room or tick.
    pub fn mix_due(&mut self, room: &Room<'_>, now_ms: u64, output: &mut PcmFrame) -> bool {
        let Some(next_tick_ms) = self.next_tick_ms else {
            return false;
        };
        if !self.binding.is_some_and(|(scope, _)| scope == room.scope()) || now_ms < self.last_ms {
            return false;
        }
        self.last_ms = now_ms;
        if now_ms < next_tick_ms {
            return false;
        }
        let tick_ms = tick_at(next_tick_ms, now_ms);
        if tick_ms != next_tick_ms {
            // The worker missed ticks. Discard PCM concealment history and
            // align the mixer before submitting the current due frame.
            self.mixer.reset_playout(tick_ms);
        }
        if !self.blocked {
            for speaker in &mut self.speakers {
                speaker.prepare_tick(tick_ms, &mut self.decoder, &mut self.mixer);
            }
        }
        self.next_tick_ms = tick_ms.checked_add(FRAME_MS);
        self.mixer.mix_due(tick_ms, output)
    }
}

fn slot_for(offset: u16) -> usize {
    usize::from(offset) % JITTER_FRAMES
}

fn tick_at(next_tick_ms: u64, now_ms: u64) -> u64 {
    next_tick_ms + now_ms.saturating_sub(next_tick_ms) / FRAME_MS * FRAME_MS
}

fn first_tick(next_tick_ms: u64, now_ms: u64) -> Result<u64, Error> {
    let target = now_ms.checked_add(JITTER_DELAY_MS).ok_or(Error::Clock)?;
    let ticks = target.saturating_sub(next_tick_ms).div_ceil(FRAME_MS);
    let delay = ticks.checked_mul(FRAME_MS).ok_or(Error::Clock)?;
    next_tick_ms.checked_add(delay).ok_or(Error::Clock)
}

#[cfg(test)]
mod tests;
