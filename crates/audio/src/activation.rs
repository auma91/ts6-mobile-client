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
    expected_start_ms: u64,
    crossing_start_ms: Option<u64>,
    last_slice: Option<(u64, usize)>,
    active: bool,
    remaining: u8,
}

impl Gate {
    pub(crate) fn new(settings: VoiceActivation) -> Self {
        Self {
            settings,
            frame_start_ms: 0,
            expected_start_ms: 0,
            crossing_start_ms: None,
            last_slice: None,
            active: false,
            remaining: 0,
        }
    }

    /// An integer timestamp at a fractional offset can fall on either
    /// adjacent millisecond. Return the closest valid sample offset.
    fn offset(start: u64, samples: usize, timestamp: u64) -> Option<u64> {
        let per_ms = SAMPLE_RATE_HZ / 1_000;
        // An extrapolated boundary can be one tick ahead of a real sample.
        // Actual callback timestamps must still be monotonic (see below).
        let elapsed = i128::from(timestamp) - i128::from(start);
        let expected = elapsed.clamp((samples / per_ms) as i128, samples.div_ceil(per_ms) as i128);
        (elapsed.abs_diff(expected) <= 1).then_some(expected as u64)
    }

    /// Check adjacent slices as well as accumulated timing within a frame.
    pub(crate) fn begin_slice(&mut self, timestamp: u64, pending: usize, length: usize) -> bool {
        // Check the entire slice before copying anything. A rounded frame
        // anchor can fit even when this callback runs past the clock limit.
        let duration_ms = length.div_ceil(SAMPLE_RATE_HZ / 1_000) as u64;
        if timestamp.checked_add(duration_ms).is_none() {
            return false;
        }
        if let Some((last, samples)) = self.last_slice {
            if timestamp < last || Self::offset(last, samples, timestamp).is_none() {
                return false;
            }
            let Some(offset) = Self::offset(self.expected_start_ms, pending, timestamp) else {
                return false;
            };
            if pending == 0 {
                self.expected_start_ms = timestamp;
                self.frame_start_ms = Self::align(self.frame_start_ms, timestamp);
            } else if length > FRAME_SAMPLES - pending {
                // This slice supplies the first sample of the next frame.
                // Carry its clock forward only when copying across the
                // boundary. A slice ending *at* the boundary cannot move it.
                self.crossing_start_ms = Some(timestamp.saturating_sub(offset));
            }
        } else {
            self.expected_start_ms = timestamp;
            self.frame_start_ms = timestamp;
        }
        self.last_slice = Some((timestamp, length));
        true
    }

    pub(crate) fn frame_start(&self) -> u64 {
        self.frame_start_ms
    }

    // Preserve the sample clock through rounding. Correct only accumulated
    // drift beyond one tick, before buffering the first sample of a frame.
    fn align(nominal: u64, observed: u64) -> u64 {
        nominal.clamp(observed.saturating_sub(1), observed.saturating_add(1))
    }

    pub(crate) fn decide(&mut self, pcm: &PcmFrame) -> Decision {
        let anchor = self
            .crossing_start_ms
            .take()
            .unwrap_or(self.expected_start_ms);
        let Some(next) = anchor.checked_add(FRAME_MS) else {
            return Decision::Close;
        };
        let Some(nominal) = self.frame_start_ms.checked_add(FRAME_MS) else {
            return Decision::Close;
        };
        self.frame_start_ms = Self::align(nominal, next);
        self.expected_start_ms = next;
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
