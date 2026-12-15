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
    observed_start_ms: u64,
    last_slice: Option<(u64, usize)>,
    active: bool,
    remaining: u8,
}

impl Gate {
    pub(crate) fn new(settings: VoiceActivation) -> Self {
        Self {
            settings,
            frame_start_ms: 0,
            observed_start_ms: 0,
            last_slice: None,
            active: false,
            remaining: 0,
        }
    }

    /// An integer timestamp at a fractional offset can fall on either
    /// adjacent millisecond. Return the closest valid sample offset.
    fn offset(start: u64, samples: usize, timestamp: u64) -> Option<u64> {
        let per_ms = SAMPLE_RATE_HZ / 1_000;
        let elapsed = timestamp.checked_sub(start)?;
        let expected = elapsed.clamp((samples / per_ms) as u64, samples.div_ceil(per_ms) as u64);
        (elapsed.abs_diff(expected) <= 1).then_some(expected)
    }

    /// Check adjacent slices as well as accumulated timing within a frame.
    pub(crate) fn begin_slice(&mut self, timestamp: u64, pending: usize, length: usize) -> bool {
        if let Some((last, samples)) = self.last_slice {
            if Self::offset(last, samples, timestamp).is_none() {
                return false;
            }
            // A rounded observation can shorten the current lifetime, but it
            // must never refresh a frame that was already due to start.
            if pending == 0 {
                if self.frame_start_ms.abs_diff(timestamp) > 1 {
                    return false;
                }
                self.frame_start_ms = self.frame_start_ms.min(timestamp);
            }
            let Some(offset) = Self::offset(self.frame_start_ms, pending, timestamp) else {
                return false;
            };
            self.observed_start_ms = timestamp.saturating_sub(offset);
        } else {
            self.observed_start_ms = timestamp;
            self.frame_start_ms = timestamp;
        }
        self.last_slice = Some((timestamp, length));
        true
    }

    pub(crate) fn frame_start(&self) -> u64 {
        self.frame_start_ms
    }

    pub(crate) fn decide(&mut self, pcm: &PcmFrame) -> Decision {
        let Some(next) = self.observed_start_ms.checked_add(FRAME_MS) else {
            return Decision::Close;
        };
        if self.frame_start_ms.checked_add(FRAME_MS).is_none() {
            return Decision::Close;
        }
        // Correct drift only at a frame boundary, never retime buffered PCM.
        self.frame_start_ms = next;
        self.observed_start_ms = next;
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
