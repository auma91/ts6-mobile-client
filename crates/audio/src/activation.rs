use crate::{PcmFrame, FRAME_MS, FRAME_SAMPLES};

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
    next_frame_ms: Option<u64>,
    remaining: u8,
}

impl Gate {
    pub(crate) fn new(settings: VoiceActivation) -> Self {
        Self {
            settings,
            next_frame_ms: None,
            remaining: 0,
        }
    }

    pub(crate) fn decide(&mut self, pcm: &PcmFrame, timestamp: u64) -> Decision {
        // A gap must not extend an old talk burst. Slice timestamps and
        // intra-slice sample offsets are independently rounded down to ms.
        if self
            .next_frame_ms
            .is_some_and(|next| next.abs_diff(timestamp) > 1)
        {
            return Decision::Close;
        }
        let Some(next) = timestamp.checked_add(FRAME_MS) else {
            return Decision::Close;
        };
        // Compare squared RMS without division or rounding. Even i16::MIN
        // squares in i32, and the 960-sample sum is at most 960 * 2^30.
        let energy: u64 = pcm.iter().map(|&s| i32::from(s).pow(2) as u64).sum();
        if self.next_frame_ms.is_none() && energy < self.settings.open_energy {
            return Decision::Wait;
        }
        if energy >= self.settings.hold_energy {
            self.remaining = self.settings.tail_frames;
        } else if energy != 0 && self.remaining > 0 {
            self.remaining -= 1;
        } else {
            return Decision::Close;
        }
        self.next_frame_ms = Some(next);
        Decision::Publish
    }
}
