use crate::{
    activation::{Decision, Gate},
    ring::Ring,
    AudioCapture, AudioSource, PcmFrame, VoiceActivation, FRAME_SAMPLES, RING_FRAMES,
    SAMPLE_RATE_HZ,
};
use std::sync::{Arc, Mutex, PoisonError};
use ts6_session::{
    control::{Control, Error},
    ports::{Clock, Transport},
};

pub const MAX_CAPTURE_AGE_MS: u64 = 80;

type Registration = (CaptureCallback, CaptureSender);
type Handoff = Arc<Mutex<Option<Registration>>>;

/// Device audio port owned by the session. A start creates an isolated ring.
pub struct CaptureSource {
    handoff: Handoff,
    active: Option<Arc<Ring>>,
    playback: Option<crate::playback::PlaybackGuard>,
}

/// Non-real-time handoff from a successful session capture start.
pub struct CaptureRegistrations(Handoff);

/// Unique input endpoint bound to the original session capture token.
pub struct CaptureCallback {
    ring: Arc<Ring>,
    registration: AudioCapture,
    activation: Option<Gate>,
    pending: PcmFrame,
    pending_samples: usize,
    first_sample_ms: u64,
}

/// Unique drain endpoint. PCM is delivered only through a gated send.
pub struct CaptureSender {
    ring: Arc<Ring>,
    registration: AudioCapture,
    expired_frames: u64,
}

/// Dropping this guard closes only the original registration's ring and
/// invalidates its buffered PCM, including while the callback is publishing.
#[must_use]
pub struct CaptureGuard(Arc<Ring>);

impl CaptureGuard {
    pub fn is_closed(&self) -> bool {
        !self.0.is_open()
    }
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        self.0.close();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureStats {
    pub overrun_frames: u64,
    pub expired_frames: u64,
}

pub fn capture_source() -> (CaptureSource, CaptureRegistrations) {
    let handoff = Handoff::default();
    (
        CaptureSource {
            handoff: Arc::clone(&handoff),
            active: None,
            playback: None,
        },
        CaptureRegistrations(handoff),
    )
}

impl AudioSource for CaptureSource {
    fn capture_is_live(&self) -> bool {
        self.active.as_deref().is_some_and(Ring::is_open)
    }

    fn stop_playback(&mut self) {
        self.playback = None;
    }

    fn start(&mut self, registration: AudioCapture) -> Result<(), Error> {
        self.stop_and_purge();
        let ring = Arc::new(Ring::new());
        let endpoints = (
            CaptureCallback {
                ring: Arc::clone(&ring),
                registration,
                activation: None,
                pending: [0; FRAME_SAMPLES],
                pending_samples: 0,
                first_sample_ms: 0,
            },
            CaptureSender {
                ring: Arc::clone(&ring),
                registration,
                expired_frames: 0,
            },
        );
        self.active = Some(ring);
        *self.handoff.lock().unwrap_or_else(PoisonError::into_inner) = Some(endpoints);
        Ok(())
    }

    fn stop_and_purge(&mut self) {
        if let Some(ring) = self.active.take() {
            ring.close();
        }
        self.handoff
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }
}

impl ts6_session::ports::DuplexAudio for CaptureSource {
    type Route = (crate::PlaybackWriter, crate::PlaybackCallback);

    fn start_playback(&mut self) -> Self::Route {
        let (writer, callback) = crate::playback();
        self.playback = Some(writer.guard());
        (writer, callback)
    }
}

impl Drop for CaptureSource {
    fn drop(&mut self) {
        self.stop_and_purge();
    }
}

impl CaptureRegistrations {
    /// Claim one PTT callback and one sender after the session accepts a fresh
    /// press. This control-plane handoff may take a lock.
    pub fn take(&mut self) -> Option<(CaptureCallback, CaptureSender)> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Claim the pending PTT endpoints only while this control owns their live,
    /// authorized capture. A rejected claim leaves the handoff intact.
    pub fn take_for(
        &mut self,
        control: &Control<impl Transport, CaptureSource, impl Clock>,
    ) -> Option<(CaptureCallback, CaptureSender)> {
        let mut pending = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (_, sender) = pending.as_ref()?;
        if !sender.can_transmit(control) {
            return None;
        }
        pending.take()
    }

    /// Arm voice activation on a fresh, session-authorized registration.
    /// No audio is published before onset. Silence after onset, tail expiry
    /// or overflow retires both endpoints and invalidates queued PCM.
    /// Once open, frame starts must be 20 ms apart (±1 ms for rounding).
    /// Release the old registration through the session and press again to
    /// rearm, switch modes or change settings. Discard old device PCM.
    pub fn take_voice_activation(
        &mut self,
        settings: VoiceActivation,
    ) -> Option<(CaptureCallback, CaptureSender)> {
        let (mut callback, sender) = self.take()?;
        callback.activation = Some(Gate::new(settings));
        Some((callback, sender))
    }
}

impl CaptureCallback {
    pub fn registration(&self) -> AudioCapture {
        self.registration
    }

    /// Copy device PCM. Timestamp the slice's first sample on the sender's
    /// monotonic clock, in milliseconds. Return complete frames published.
    pub fn capture(&mut self, mut pcm: &[i16], first_sample_ms: u64) -> usize {
        if let Some(gate) = &mut self.activation {
            if !pcm.is_empty()
                && !gate.begin_slice(first_sample_ms, self.pending_samples, pcm.len())
            {
                self.ring.close();
                return 0;
            }
        }
        let mut copied = 0;
        let mut published = 0;
        while !pcm.is_empty() && self.ring.is_open() {
            if self.pending_samples == 0 {
                self.first_sample_ms = match &self.activation {
                    Some(gate) => gate.frame_start(),
                    None => {
                        first_sample_ms.saturating_add((copied / (SAMPLE_RATE_HZ / 1_000)) as u64)
                    }
                };
            }
            let count = (FRAME_SAMPLES - self.pending_samples).min(pcm.len());
            let end = self.pending_samples + count;
            self.pending[self.pending_samples..end].copy_from_slice(&pcm[..count]);
            self.pending_samples = end;
            copied += count;
            pcm = &pcm[count..];
            if end == FRAME_SAMPLES {
                published += usize::from(self.publish_frame());
                self.pending_samples = 0;
            }
        }
        published
    }

    fn publish_frame(&mut self) -> bool {
        // Decide even when full so that a closing frame revokes the backlog.
        if let Some(gate) = &mut self.activation {
            match gate.decide(&self.pending) {
                Decision::Wait => return false,
                Decision::Close => {
                    self.ring.close();
                    return false;
                }
                Decision::Publish => {}
            }
        }
        let published = self.ring.push(&self.pending, self.first_sample_ms);
        if !published && self.activation.is_some() {
            self.ring.close();
        }
        published
    }
}

impl Drop for CaptureCallback {
    fn drop(&mut self) {
        self.ring.close();
    }
}

impl CaptureSender {
    /// Bind a revocation guard while this sender owns the authorized capture.
    pub fn guard(
        &self,
        control: &Control<impl Transport, CaptureSource, impl Clock>,
    ) -> Option<CaptureGuard> {
        self.can_transmit(control)
            .then(|| CaptureGuard(Arc::clone(&self.ring)))
    }

    pub(crate) fn can_transmit(
        &self,
        session: &Control<impl Transport, CaptureSource, impl Clock>,
    ) -> bool {
        session.can_transmit_audio_from(self.registration, |source| {
            source
                .active
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &self.ring))
        }) && !self.is_closed()
    }

    /// Terminal for this registration. On local closure the owner must
    /// release the still-current session capture before arming another.
    pub fn is_closed(&self) -> bool {
        !self.ring.is_open()
    }

    /// Invoke a synchronous send on the serialized session owner. The closure
    /// performs the actual send. A deferred transport must revalidate the
    /// original registration, ring ownership and liveness at its final send boundary.
    pub fn transmit_next<T: Transport, C: Clock, R>(
        &mut self,
        session: &Control<T, CaptureSource, C>,
        now_ms: u64,
        send: impl FnOnce(&PcmFrame, u64) -> R,
    ) -> Option<R> {
        if !self.can_transmit(session) {
            return None;
        }
        let mut pcm = [0; FRAME_SAMPLES];
        // A concurrent producer can refill the ring. Limit work per poll.
        for _ in 0..RING_FRAMES {
            let timestamp = self.ring.pop(&mut pcm)?;
            if !now_ms
                .checked_sub(timestamp)
                .is_some_and(|age| age <= MAX_CAPTURE_AGE_MS)
            {
                self.expired_frames = self.expired_frames.saturating_add(1);
                continue;
            }
            if self.can_transmit(session) {
                return Some(send(&pcm, timestamp));
            }
            break;
        }
        None
    }

    pub fn stats(&self) -> CaptureStats {
        CaptureStats {
            overrun_frames: self.ring.overruns(),
            expired_frames: self.expired_frames,
        }
    }
}

impl Drop for CaptureSender {
    fn drop(&mut self) {
        self.ring.close();
    }
}
