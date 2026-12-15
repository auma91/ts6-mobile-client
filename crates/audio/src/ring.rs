use crate::{PcmFrame, FRAME_SAMPLES, RING_FRAMES};
use std::sync::atomic::{AtomicI16, AtomicU64, AtomicUsize, Ordering};

const SLOTS: usize = RING_FRAMES + 1;
const CLOSED: usize = usize::MAX;

struct Slot {
    pcm: [AtomicI16; FRAME_SAMPLES],
    timestamp: AtomicU64,
}

/// Each owner exposes at most one producer and one consumer, both by &mut self.
/// The spare slot distinguishes full from empty. The write cursor and the
/// closed state share an atomic so closure defeats in-flight publication.
pub(crate) struct Ring {
    slots: Box<[Slot]>,
    write: AtomicUsize,
    read: AtomicUsize,
    overruns: AtomicU64,
}

impl Ring {
    pub(crate) fn new() -> Self {
        Self {
            slots: (0..SLOTS)
                .map(|_| Slot {
                    pcm: std::array::from_fn(|_| AtomicI16::new(0)),
                    timestamp: AtomicU64::new(0),
                })
                .collect(),
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
            overruns: AtomicU64::new(0),
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.write.load(Ordering::Acquire) != CLOSED
    }

    pub(crate) fn close(&self) {
        self.write.store(CLOSED, Ordering::Release);
    }

    pub(crate) fn overruns(&self) -> u64 {
        self.overruns.load(Ordering::Relaxed)
    }

    pub(crate) fn push(&self, pcm: &PcmFrame, timestamp: u64) -> bool {
        let write = self.write.load(Ordering::Relaxed);
        if write == CLOSED {
            return false;
        }
        let next = (write + 1) % SLOTS;
        // The consumer releases the slot only after reading all its samples.
        if next == self.read.load(Ordering::Acquire) {
            self.overruns.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let slot = &self.slots[write];
        for (cell, sample) in slot.pcm.iter().zip(pcm) {
            cell.store(*sample, Ordering::Relaxed);
        }
        slot.timestamp.store(timestamp, Ordering::Relaxed);
        self.write
            .compare_exchange(write, next, Ordering::Release, Ordering::Relaxed)
            .is_ok()
    }

    pub(crate) fn pop(&self, pcm: &mut PcmFrame) -> Option<u64> {
        let read = self.read.load(Ordering::Relaxed);
        // Publication covers the sample and timestamp stores in this slot.
        let write = self.write.load(Ordering::Acquire);
        if write == CLOSED || read == write {
            return None;
        }
        let slot = &self.slots[read];
        for (sample, cell) in pcm.iter_mut().zip(&slot.pcm) {
            *sample = cell.load(Ordering::Relaxed);
        }
        let timestamp = slot.timestamp.load(Ordering::Relaxed);
        self.read.store((read + 1) % SLOTS, Ordering::Release);
        self.is_open().then_some(timestamp)
    }
}
