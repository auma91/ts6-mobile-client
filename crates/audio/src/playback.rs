use crate::{ring::Ring, PcmFrame, FRAME_SAMPLES};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

struct Route {
    ring: Ring,
    underrun_samples: AtomicU64,
}

/// PCM producer owned by the non-real-time playout worker.
pub struct PlaybackWriter(Arc<Route>);

/// A session owner can revoke playback without borrowing the playout worker.
/// Dropping this guard permanently silences this route, including partial PCM.
#[must_use]
pub(crate) struct PlaybackGuard(Arc<Route>);

impl Drop for PlaybackGuard {
    fn drop(&mut self) {
        self.0.ring.close();
    }
}

/// Unique device output endpoint. Use one callback at a time.
pub struct PlaybackCallback {
    route: Arc<Route>,
    pcm: PcmFrame,
    offset: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaybackStats {
    pub overrun_frames: u64,
    pub underrun_samples: u64,
}

/// Allocate a new output route before registering the device callback.
pub fn playback() -> (PlaybackWriter, PlaybackCallback) {
    let route = Arc::new(Route {
        ring: Ring::new(),
        underrun_samples: AtomicU64::new(0),
    });
    (
        PlaybackWriter(Arc::clone(&route)),
        PlaybackCallback {
            route,
            pcm: [0; FRAME_SAMPLES],
            offset: FRAME_SAMPLES,
        },
    )
}

impl PlaybackWriter {
    /// Keep the guard until the session or route is retired. Dropping any
    /// guard or endpoint closes the same ring, even during a concurrent push.
    pub(crate) fn guard(&self) -> PlaybackGuard {
        PlaybackGuard(Arc::clone(&self.0))
    }

    /// Queue one mixed frame. Drops the newest frame if the ring is full.
    pub fn queue(&mut self, pcm: &PcmFrame) -> bool {
        self.0.ring.push(pcm, 0)
    }

    /// Invalidate queued and partially rendered PCM when deafening or changing
    /// routes. The host must quiesce the old callback before dropping its
    /// endpoint and handle PCM already submitted to the native device. A fresh
    /// route is required to listen again.
    pub fn stop(&mut self) {
        self.0.ring.close();
    }

    pub fn stats(&self) -> PlaybackStats {
        PlaybackStats {
            overrun_frames: self.0.ring.overruns(),
            underrun_samples: self.0.underrun_samples.load(Ordering::Relaxed),
        }
    }
}

impl Drop for PlaybackWriter {
    fn drop(&mut self) {
        self.stop();
    }
}

impl PlaybackCallback {
    /// Fill any device buffer size. Return the number of PCM samples rendered.
    pub fn render(&mut self, output: &mut [i16]) -> usize {
        let mut rendered = 0;
        if self.route.ring.is_open() {
            while rendered < output.len() {
                if self.offset == FRAME_SAMPLES {
                    if self.route.ring.pop(&mut self.pcm).is_none() {
                        break;
                    }
                    self.offset = 0;
                }
                let count = (FRAME_SAMPLES - self.offset).min(output.len() - rendered);
                output[rendered..rendered + count]
                    .copy_from_slice(&self.pcm[self.offset..self.offset + count]);
                rendered += count;
                self.offset += count;
            }
        }
        if !self.route.ring.is_open() {
            output.fill(0);
            return 0;
        }
        output[rendered..].fill(0);
        self.route
            .underrun_samples
            .fetch_add((output.len() - rendered) as u64, Ordering::Relaxed);
        rendered
    }
}

impl Drop for PlaybackCallback {
    fn drop(&mut self) {
        self.route.ring.close();
    }
}
