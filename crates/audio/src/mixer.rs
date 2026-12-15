use crate::{
    jitter::Jitter, JitterStats, PacketAdmission, PcmFrame, FRAME_MS, FRAME_SAMPLES,
    JITTER_DELAY_MS,
};
use std::num::NonZeroU64;

pub const MAX_SPEAKERS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpeakerGain(u8);

impl SpeakerGain {
    pub const MUTED: Self = Self(0);
    pub const UNITY: Self = Self(100);

    pub const fn from_percent(percent: u8) -> Option<Self> {
        if percent <= 200 {
            Some(Self(percent))
        } else {
            None
        }
    }
}

struct Speaker {
    id: NonZeroU64,
    gain: SpeakerGain,
    jitter: Jitter,
}

/// Fixed-delay PCM playout on the non-real-time worker. The adapter owns
/// speaker identity and scope and must remove departed or replaced sources.
pub struct Mixer {
    speakers: Vec<Speaker>,
    next_tick_ms: Option<u64>,
}

impl Mixer {
    pub fn new(first_tick_ms: u64) -> Self {
        Self {
            speakers: Vec::with_capacity(MAX_SPEAKERS),
            next_tick_ms: Some(first_tick_ms),
        }
    }

    /// Set gain or register a speaker. False means the speaker limit is reached.
    pub fn set_gain(&mut self, id: NonZeroU64, gain: SpeakerGain) -> bool {
        if let Some(speaker) = self.speakers.iter_mut().find(|speaker| speaker.id == id) {
            speaker.gain = gain;
            return true;
        }
        if self.speakers.len() == MAX_SPEAKERS {
            return false;
        }
        self.speakers.push(Speaker {
            id,
            gain,
            jitter: Jitter::new(),
        });
        true
    }

    pub fn remove(&mut self, id: NonZeroU64) {
        self.speakers.retain(|speaker| speaker.id != id);
    }

    /// Discard inbound PCM on deafen or a route change while retaining gain.
    pub fn reset_playout(&mut self, first_tick_ms: u64) {
        for speaker in &mut self.speakers {
            speaker.jitter.clear();
        }
        self.next_tick_ms = Some(first_tick_ms);
    }

    /// Enqueue one decoded frame with its monotonic arrival timestamp. The
    /// sequence advances once per 20 ms slot, including loss. Reset or replace
    /// the speaker if the adapter begins a new sequence.
    pub fn push(
        &mut self,
        id: NonZeroU64,
        sequence: u16,
        pcm: PcmFrame,
        arrival_ms: u64,
    ) -> Option<PacketAdmission> {
        let next_tick_ms = self.next_tick_ms?;
        let target = arrival_ms.saturating_add(JITTER_DELAY_MS);
        let ticks = target.saturating_sub(next_tick_ms).div_ceil(FRAME_MS);
        let first_deadline_ms = next_tick_ms.saturating_add(ticks.saturating_mul(FRAME_MS));
        let speaker = self.speakers.iter_mut().find(|speaker| speaker.id == id)?;
        Some(
            speaker
                .jitter
                .push(sequence, pcm, arrival_ms, first_deadline_ms),
        )
    }

    /// Produce at most one frame per playout tick. A late worker drops elapsed
    /// ticks and mixes the current one without bursting old audio into playback.
    /// Leave the destination untouched when no tick is due.
    pub fn mix_due(&mut self, now_ms: u64, output: &mut PcmFrame) -> bool {
        let Some(elapsed) = self.next_tick_ms.and_then(|tick| now_ms.checked_sub(tick)) else {
            return false;
        };
        self.next_tick_ms = (now_ms - elapsed % FRAME_MS).checked_add(FRAME_MS);
        let mut sum = [0; FRAME_SAMPLES];
        for speaker in &mut self.speakers {
            speaker
                .jitter
                .mix_due(now_ms, i32::from(speaker.gain.0), &mut sum);
        }
        for (sample, mixed) in output.iter_mut().zip(sum) {
            *sample = mixed.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        }
        true
    }

    pub fn stats(&self, id: NonZeroU64) -> Option<JitterStats> {
        self.speakers
            .iter()
            .find(|speaker| speaker.id == id)
            .map(|speaker| speaker.jitter.stats)
    }
}
