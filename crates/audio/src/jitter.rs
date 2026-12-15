use crate::{PcmFrame, FRAME_MS};

pub const JITTER_DELAY_MS: u64 = 40;
pub const JITTER_FRAMES: usize = 8;
const INITIAL_REORDER_FRAMES: u16 = (JITTER_DELAY_MS / FRAME_MS) as u16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketAdmission {
    Queued,
    Duplicate,
    Late,
    OutsideWindow,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JitterStats {
    pub duplicate_frames: u64,
    pub late_frames: u64,
    pub outside_window_frames: u64,
    pub lost_frames: u64,
    pub concealed_frames: u64,
    pub missed_deadlines: u64,
}

struct Packet {
    sequence: u16,
    pcm: PcmFrame,
}

struct Playhead {
    sequence: u16,
    deadline_ms: u64,
    initial_reorder: u16,
}

pub(crate) struct Jitter {
    slots: Box<[Option<Packet>]>,
    playhead: Option<Playhead>,
    last: Option<PcmFrame>,
    pub(crate) stats: JitterStats,
}

impl Jitter {
    pub(crate) fn new() -> Self {
        Self {
            slots: (0..JITTER_FRAMES).map(|_| None).collect(),
            playhead: None,
            last: None,
            stats: JitterStats::default(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.slots.fill_with(|| None);
        self.playhead = None;
        self.last = None;
    }

    pub(crate) fn push(
        &mut self,
        sequence: u16,
        pcm: PcmFrame,
        arrival_ms: u64,
        first_deadline_ms: u64,
    ) -> PacketAdmission {
        self.catch_up(arrival_ms);
        let playhead = self.playhead.get_or_insert(Playhead {
            sequence,
            deadline_ms: first_deadline_ms,
            initial_reorder: INITIAL_REORDER_FRAMES,
        });
        let behind = playhead.sequence.wrapping_sub(sequence);
        let mut ahead = sequence.wrapping_sub(playhead.sequence);
        if behind != 0 && behind <= playhead.initial_reorder && arrival_ms <= playhead.deadline_ms {
            if self
                .slots
                .iter()
                .flatten()
                .any(|packet| usize::from(packet.sequence.wrapping_sub(sequence)) >= JITTER_FRAMES)
            {
                self.stats.outside_window_frames += 1;
                return PacketAdmission::OutsideWindow;
            }
            playhead.sequence = sequence;
            playhead.initial_reorder -= behind;
            ahead = 0;
        }
        // In the backward half of the wrapping sequence space this frame has
        // already been passed. The forward window is far smaller than half.
        if ahead > u16::MAX / 2
            || arrival_ms
                > playhead
                    .deadline_ms
                    .saturating_add(u64::from(ahead) * FRAME_MS)
        {
            self.stats.late_frames += 1;
            return PacketAdmission::Late;
        }
        if usize::from(ahead) >= JITTER_FRAMES {
            self.stats.outside_window_frames += 1;
            return PacketAdmission::OutsideWindow;
        }
        let slot = &mut self.slots[slot_for(sequence)];
        if slot.is_some() {
            self.stats.duplicate_frames += 1;
            return PacketAdmission::Duplicate;
        }
        *slot = Some(Packet { sequence, pcm });
        PacketAdmission::Queued
    }

    /// Keep the latest scheduled tick for mixing, even between ticks. Only
    /// earlier ticks can be retired, whether a packet or the worker arrives first.
    fn catch_up(&mut self, now_ms: u64) {
        let Some(playhead) = &mut self.playhead else {
            return;
        };
        let missed = now_ms.saturating_sub(playhead.deadline_ms) / FRAME_MS;
        if missed == 0 {
            return;
        }
        self.stats.missed_deadlines = self.stats.missed_deadlines.saturating_add(missed);
        for slot in &mut self.slots {
            if slot.as_ref().is_some_and(|packet| {
                u64::from(packet.sequence.wrapping_sub(playhead.sequence)) < missed
            }) {
                *slot = None;
            }
        }
        playhead.sequence = playhead.sequence.wrapping_add(missed as u16);
        playhead.deadline_ms += missed * FRAME_MS;
        playhead.initial_reorder = 0;
        self.last = None;
    }

    /// Add a single due frame in the mixer's aligned cadence.
    pub(crate) fn mix_due(&mut self, now_ms: u64, gain: i32, sum: &mut [i32]) {
        self.catch_up(now_ms);
        let Some(playhead) = &mut self.playhead else {
            return;
        };
        if now_ms < playhead.deadline_ms {
            return;
        }
        let slot = &mut self.slots[slot_for(playhead.sequence)];
        let packet = slot.take();
        playhead.sequence = playhead.sequence.wrapping_add(1);
        playhead.initial_reorder = 0;
        if let Some(deadline_ms) = playhead.deadline_ms.checked_add(FRAME_MS) {
            playhead.deadline_ms = deadline_ms;
        } else {
            self.playhead = None;
            self.slots.fill_with(|| None);
        }
        if let Some(packet) = packet {
            add(sum, &packet.pcm, gain, 100);
            self.last = Some(packet.pcm);
        } else {
            self.stats.lost_frames += 1;
            if let Some(last) = self.last.take() {
                // Repeat once at half amplitude. A longer loss plays silence.
                add(sum, &last, gain, 200);
                self.stats.concealed_frames += 1;
            }
        }
    }
}

fn slot_for(sequence: u16) -> usize {
    // Eight slots divide the u16 sequence space, including at wraparound.
    usize::from(sequence) % JITTER_FRAMES
}

fn add(sum: &mut [i32], pcm: &PcmFrame, gain: i32, scale: i32) {
    for (mixed, sample) in sum.iter_mut().zip(pcm) {
        *mixed += i32::from(*sample) * gain / scale;
    }
}
