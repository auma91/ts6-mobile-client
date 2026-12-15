use crate::{PcmFrame, FRAME_MS, FRAME_SAMPLES, SAMPLE_RATE_HZ};

/// Immutable thresholds for one opt-in capture registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceActivation {
    open_energy: u64,
    hold_energy: u64,
    tail_frames: u8,
}

impl VoiceActivation {
    /// Both thresholds are inclusive RMS amplitudes in signed 16-bit PCM
    /// units. Require 1 <= hold < open <= 32768 and 0..=5 tail frames.
    /// After opening, exact silence closes immediately even during the tail.
    pub fn new(open: u16, hold: u16, tail_frames: u8) -> Option<Self> {
        if hold == 0 || hold >= open || open > 32_768 || tail_frames > 5 {
            return None;
        }
        let energy = |level: u16| u64::from(level).pow(2) * FRAME_SAMPLES as u64;
        Some(Self {
            open_energy: energy(open),
            hold_energy: energy(hold),
            tail_frames,
        })
    }
}

pub(crate) enum Decision {
    Wait,
    Publish,
    Close,
}

pub(crate) struct Gate {
    settings: VoiceActivation,
    frame_start_ms: u64,
    active: bool,
    remaining: u8,
}

impl Gate {
    pub(crate) fn new(settings: VoiceActivation) -> Self {
        Self {
            settings,
            frame_start_ms: 0,
            active: false,
            remaining: 0,
        }
    }

    /// Compare the device timestamp once, before accepting even one sample.
    /// Advance the frame clock by exact frame durations, never by adding an
    /// offset to a fragment timestamp that has already been rounded down.
    pub(crate) fn begin_slice(&mut self, timestamp: u64, pending: usize) -> bool {
        if !self.active && pending == 0 {
            self.frame_start_ms = timestamp;
        }
        let offset_ms = (pending / (SAMPLE_RATE_HZ / 1_000)) as u64;
        self.frame_start_ms
            .checked_add(offset_ms)
            .is_some_and(|expected| expected.abs_diff(timestamp) <= 1)
    }

    pub(crate) fn decide(&mut self, pcm: &PcmFrame, timestamp: u64) -> Decision {
        let Some(next) = self.frame_start_ms.checked_add(FRAME_MS) else {
            return Decision::Close;
        };
        if timestamp.checked_add(FRAME_MS).is_none() {
            return Decision::Close;
        }
        self.frame_start_ms = next;
        // Compare squared RMS without division or rounding. Even i16::MIN
        // squares in i32, and the 960-sample sum is at most 960 * 2^30.
        let energy: u64 = pcm.iter().map(|&s| i32::from(s).pow(2) as u64).sum();
        if !self.active && energy < self.settings.open_energy {
            return Decision::Wait;
        }
        if energy >= self.settings.hold_energy {
            self.remaining = self.settings.tail_frames;
        } else if energy != 0 && self.remaining > 0 {
            self.remaining -= 1;
        } else {
            return Decision::Close;
        }
        self.active = true;
        Decision::Publish
    }
}
