//! One local endpoint for the paired generated-speech lab.

use super::{PairGate, SpeechIo, SpeechSessionError};
use std::{
    sync::{
        Arc, Mutex, TryLockError, Weak,
        atomic::{AtomicU8, Ordering},
        mpsc as replies,
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot},
    time::sleep_until,
};
use ts6_audio::{FRAME_MS, PcmFrame};
use ts6_codec_probe::track::{Receiver, ReceiverReport};
use zeroize::Zeroizing;

pub const VOICE_INCOMING_CAPACITY: usize = 32;
const POLL: Duration = Duration::from_millis(10);
const FRAME: Duration = Duration::from_millis(FRAME_MS);
// Same minimum spacing as the Android lab pump. Never burst after a stall.
const MIN_GAP: Duration = Duration::from_millis(15);
const DRAIN_QUIET: Duration = Duration::from_millis(270);

fn following_tick(due: Option<Instant>, sent: Instant) -> Instant {
    (due.unwrap_or(sent) + FRAME).max(sent + MIN_GAP)
}

const FRESH: u8 = 0;
const BEGINNING: u8 = 1;
const TALKING: u8 = 2;
const SENDING: u8 = 3;
const SENT: u8 = 4;
const ENDED: u8 = 8;
const CANCELLED: u8 = 16;
const RELEASED: u8 = SENT | ENDED;
const FINISHED: u8 = 5 | ENDED;

pub type VoicePcm = Zeroizing<PcmFrame>;
type Reply = replies::SyncSender<Result<(), VoicePortError>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoicePortError {
    Closed,
    Stopped,
    Deadline,
    OutOfOrder,
    InvalidFrame,
    IncompleteSend,
    IncompleteReceive,
    IncomingFull,
    Speech(SpeechSessionError),
}

struct Request {
    pcm: Option<VoicePcm>,
    reply: Reply,
}

struct Shared {
    state: AtomicU8,
    next_send: Mutex<Option<Instant>>,
    gate: Arc<PairGate>,
    deadline: Instant,
}

impl Shared {
    fn state(&self) -> u8 {
        self.state.load(Ordering::Acquire)
    }

    fn check(&self) -> Result<(), VoicePortError> {
        let state = self.state();
        let phase = state & !CANCELLED;
        if phase & ENDED != 0 && phase != RELEASED && phase != FINISHED {
            return Err(VoicePortError::IncompleteSend);
        }
        if state & CANCELLED != 0 || self.gate.is_closed() {
            return Err(VoicePortError::Stopped);
        }
        if Instant::now() >= self.deadline {
            return Err(VoicePortError::Deadline);
        }
        Ok(())
    }

    fn transition(&self, expected: u8, next: u8) -> Result<(), VoicePortError> {
        self.check()?;
        if self
            .state
            .compare_exchange(expected, next, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.check()?;
            return Err(VoicePortError::OutOfOrder);
        }
        Ok(())
    }

    fn cancel(&self) {
        self.state.fetch_or(CANCELLED, Ordering::AcqRel);
        self.gate.revoke();
    }
}

/// Synchronous calls for the staged PCM driver. Run `begin_talk` and
/// `send_voice` on a control worker where bounded acknowledgement waits are
/// allowed. `take_voice` and `end_talk` do not wait for the pump.
pub struct VoicePort {
    shared: Arc<Shared>,
    requests: mpsc::Sender<Request>,
    incoming: Arc<Mutex<mpsc::Receiver<VoicePcm>>>,
}

pub struct VoicePump {
    shared: Arc<Shared>,
    requests: mpsc::Receiver<Request>,
    incoming: mpsc::Sender<VoicePcm>,
    consumer: Weak<Mutex<mpsc::Receiver<VoicePcm>>>,
}

/// The parent releases authorization only after both SDK endpoints are ready.
/// Sending or dropping `stop` cancels this endpoint.
pub struct VoiceSignals {
    pub ready: oneshot::Sender<()>,
    pub authorize: oneshot::Receiver<()>,
    pub stop: oneshot::Receiver<()>,
}

/// Use the same gate and deadline as `run_speech`. Supply a fresh bounded
/// incoming channel for this endpoint. The request queue has one slot,
/// including while the caller waits at the authorization barrier.
pub fn voice_port(
    gate: Arc<PairGate>,
    deadline: Instant,
    (incoming_tx, incoming_rx): (mpsc::Sender<VoicePcm>, mpsc::Receiver<VoicePcm>),
) -> Result<(VoicePort, VoicePump), VoicePortError> {
    if incoming_tx.max_capacity() > VOICE_INCOMING_CAPACITY
        || incoming_rx.max_capacity() != incoming_tx.max_capacity()
        || !incoming_rx.is_empty()
        || incoming_rx.is_closed()
    {
        return Err(VoicePortError::Closed);
    }
    let shared = Arc::new(Shared {
        state: AtomicU8::new(FRESH),
        next_send: Mutex::new(None),
        gate,
        deadline,
    });
    shared.check()?;
    let (request_tx, request_rx) = mpsc::channel(1);
    let incoming = Arc::new(Mutex::new(incoming_rx));
    let consumer = Arc::downgrade(&incoming);
    Ok((
        VoicePort {
            shared: shared.clone(),
            requests: request_tx,
            incoming,
        },
        VoicePump {
            shared,
            requests: request_rx,
            incoming: incoming_tx,
            consumer,
        },
    ))
}

impl VoicePort {
    pub fn begin_talk(&self) -> Result<(), VoicePortError> {
        self.request(FRESH, BEGINNING, None)
    }

    /// Return once the staged frame has been checked and enqueued by the owner.
    pub fn send_voice(&self, pcm: &[i16]) -> Result<(), VoicePortError> {
        let pcm: &PcmFrame = pcm.try_into().map_err(|_| VoicePortError::InvalidFrame)?;
        self.request(TALKING, SENDING, Some(Zeroizing::new(*pcm)))
    }

    pub fn take_voice(&self) -> Option<VoicePcm> {
        self.shared.check().ok()?;
        let mut incoming = self.incoming.try_lock().ok()?;
        let pcm = incoming.try_recv().ok()?;
        self.shared.check().ok()?;
        Some(pcm)
    }

    /// Seal outgoing admission immediately. After the last acknowledged frame
    /// the owner can keep receiving. Earlier release cancels the whole attempt.
    pub fn end_talk(&self) {
        let state = self.shared.state.fetch_or(ENDED, Ordering::AcqRel) | ENDED;
        if state != RELEASED && state != FINISHED {
            self.shared.gate.revoke();
        }
    }

    /// Cancel from any thread before sending the parent's stop signal.
    pub fn cancel(&self) {
        self.shared.cancel();
    }

    fn request(
        &self,
        expected: u8,
        pending: u8,
        pcm: Option<VoicePcm>,
    ) -> Result<(), VoicePortError> {
        self.shared.transition(expected, pending)?;
        // Pace the synchronous control worker, keeping the SDK event loop
        // available for inbound PCM and cancellation. A coarse async timer
        // on Windows used to add a clock tick to every subsequent frame.
        if pcm.is_some() {
            let due = *self
                .shared
                .next_send
                .lock()
                .map_err(|_| VoicePortError::Closed)?;
            if let Some(at) = due {
                std::thread::sleep(
                    at.min(self.shared.deadline)
                        .saturating_duration_since(Instant::now()),
                );
                self.shared.check()?;
            }
        }
        let (reply, result) = replies::sync_channel(1);
        if self.requests.try_send(Request { pcm, reply }).is_err() {
            let error = self.shared.check().err().unwrap_or(VoicePortError::Closed);
            self.cancel();
            return Err(error);
        }
        loop {
            if let Err(error) = self.shared.check() {
                self.cancel();
                return Err(error);
            }
            let wait = POLL.min(
                self.shared
                    .deadline
                    .saturating_duration_since(Instant::now()),
            );
            match result.recv_timeout(wait) {
                Ok(result) => return result.and_then(|()| self.shared.check()),
                Err(replies::RecvTimeoutError::Timeout) => {}
                Err(replies::RecvTimeoutError::Disconnected) => {
                    self.shared.check()?;
                    return Err(VoicePortError::Closed);
                }
            }
        }
    }
}

impl Drop for VoicePort {
    fn drop(&mut self) {
        if self.shared.state() != FINISHED {
            self.cancel();
        }
    }
}

impl VoicePump {
    /// Borrow the admitted speech endpoint through the receive drain. Leave
    /// the shared gate open on success so the Session owner can prove release.
    pub async fn run(
        mut self,
        io: &mut dyn SpeechIo,
        reference: Receiver,
        signals: VoiceSignals,
    ) -> Result<ReceiverReport, VoicePortError> {
        let result = self.pump(io, reference, signals).await;
        if result.is_err() {
            self.shared.cancel();
        }
        result
    }

    async fn pump(
        &mut self,
        io: &mut dyn SpeechIo,
        mut reference: Receiver,
        VoiceSignals {
            ready,
            mut authorize,
            mut stop,
        }: VoiceSignals,
    ) -> Result<ReceiverReport, VoicePortError> {
        self.check(&mut stop)?;
        ready.send(()).map_err(|_| VoicePortError::Closed)?;
        loop {
            self.check(&mut stop)?;
            tokio::select! {
                biased;
                _ = &mut stop => return Err(VoicePortError::Stopped),
                authorized = &mut authorize => {
                    authorized.map_err(|_| VoicePortError::Stopped)?;
                    break;
                }
                _ = self.tick() => {}
            }
        }

        let mut drain_until = None;
        loop {
            self.check(&mut stop)?;
            if self.shared.state() == RELEASED && drain_until.is_none() {
                self.requests.close();
                drain_until = Some(Instant::now() + DRAIN_QUIET);
            }
            for _ in 0..VOICE_INCOMING_CAPACITY {
                self.check(&mut stop)?;
                let Some(pcm) = io
                    .try_recv_pcm(&mut reference)
                    .map_err(VoicePortError::Speech)?
                else {
                    break;
                };
                self.check(&mut stop)?;
                self.incoming.try_send(pcm).map_err(|error| match error {
                    mpsc::error::TrySendError::Full(_) => VoicePortError::IncomingFull,
                    mpsc::error::TrySendError::Closed(_) => VoicePortError::Closed,
                })?;
                if drain_until.is_some() {
                    drain_until = Some(Instant::now() + DRAIN_QUIET);
                }
            }
            if self.receive_drained(drain_until, &mut stop)? {
                let report = reference
                    .finish()
                    .ok_or(VoicePortError::IncompleteReceive)?;
                self.check(&mut stop)?;
                if !self.shared.gate.admit() {
                    return Err(VoicePortError::Stopped);
                }
                self.shared.transition(RELEASED, FINISHED)?;
                return Ok(report);
            }
            let now = Instant::now();
            let wake = (now + POLL).min(self.shared.deadline);
            tokio::select! {
                biased;
                _ = &mut stop => return Err(VoicePortError::Stopped),
                request = self.requests.recv(), if drain_until.is_none() => {
                    self.check(&mut stop)?;
                    self.handle(io, request.ok_or(VoicePortError::Closed)?)?;
                }
                _ = sleep_until(wake.into()) => {}
            }
        }
    }

    fn handle(&self, io: &mut dyn SpeechIo, request: Request) -> Result<(), VoicePortError> {
        let Request { pcm, reply } = request;
        let result = match pcm {
            None => self.shared.transition(BEGINNING, TALKING),
            Some(pcm) => (|| {
                self.shared.check()?;
                if self.shared.state() != SENDING {
                    return Err(VoicePortError::OutOfOrder);
                }
                io.send_frame(&pcm).map_err(VoicePortError::Speech)?;
                let mut due = self
                    .shared
                    .next_send
                    .lock()
                    .map_err(|_| VoicePortError::Closed)?;
                *due = Some(following_tick(*due, Instant::now()));
                let next = if io.has_next_frame() { TALKING } else { SENT };
                self.shared.transition(SENDING, next)
            })(),
        };
        reply.try_send(result).map_err(|_| VoicePortError::Closed)?;
        result
    }

    fn check(&self, stop: &mut oneshot::Receiver<()>) -> Result<(), VoicePortError> {
        if !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
            return Err(VoicePortError::Stopped);
        }
        if self.incoming.is_closed() {
            return Err(VoicePortError::Closed);
        }
        self.shared.check()
    }

    fn receive_drained(
        &self,
        quiet_until: Option<Instant>,
        stop: &mut oneshot::Receiver<()>,
    ) -> Result<bool, VoicePortError> {
        if !quiet_until.is_some_and(|until| Instant::now() >= until) {
            return Ok(false);
        }
        self.check(stop)?;
        let consumer = self.consumer.upgrade().ok_or(VoicePortError::Closed)?;
        // A reader holds this lock through its final permission check.
        let incoming = match consumer.try_lock() {
            Ok(incoming) => incoming,
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Poisoned(_)) => return Err(VoicePortError::Closed),
        };
        Ok(incoming.is_empty())
    }

    async fn tick(&self) {
        sleep_until((Instant::now() + POLL).min(self.shared.deadline).into()).await;
    }
}

impl Drop for VoicePump {
    fn drop(&mut self) {
        if self.shared.state() != FINISHED {
            self.shared.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ts6_audio::FRAME_SAMPLES;

    #[test]
    fn cadence_absorbs_small_delays_without_bursting_after_a_stall() {
        let start = Instant::now();
        let due = following_tick(None, start);
        assert_eq!(due, start + FRAME);
        assert_eq!(
            following_tick(Some(due), due + Duration::from_millis(3)),
            due + FRAME
        );
        let late = due + 3 * FRAME;
        assert_eq!(following_tick(Some(due), late), late + MIN_GAP);
    }

    #[test]
    fn quiet_drain_waits_for_the_consumer_and_honors_stop() {
        let (port, pump) = voice_port(
            Arc::new(PairGate::default()),
            Instant::now() + Duration::from_secs(60),
            mpsc::channel(VOICE_INCOMING_CAPACITY),
        )
        .unwrap();
        port.shared.transition(FRESH, SENT).unwrap();
        port.end_talk();
        let quiet_until = Some(Instant::now());
        let (stop_tx, mut stop) = oneshot::channel();
        let late = [17; FRAME_SAMPLES];

        pump.incoming.try_send(Zeroizing::new(late)).unwrap();
        assert_eq!(pump.receive_drained(quiet_until, &mut stop), Ok(false));
        assert_eq!(port.take_voice().as_deref(), Some(&late));

        // Model a read after dequeuing but before releasing the consumer lock.
        let reading = port.incoming.try_lock().unwrap();
        assert!(reading.is_empty());
        assert_eq!(pump.receive_drained(quiet_until, &mut stop), Ok(false));
        drop(reading);
        assert_eq!(pump.receive_drained(quiet_until, &mut stop), Ok(true));

        pump.incoming.try_send(Zeroizing::new(late)).unwrap();
        assert_eq!(pump.receive_drained(quiet_until, &mut stop), Ok(false));
        stop_tx.send(()).unwrap();
        assert_eq!(
            pump.receive_drained(quiet_until, &mut stop),
            Err(VoicePortError::Stopped)
        );
    }

    #[test]
    fn end_talk_after_final_send_preserves_incoming_pcm() {
        let gate = Arc::new(PairGate::default());
        let (port, pump) = voice_port(
            gate.clone(),
            Instant::now() + Duration::from_secs(60),
            mpsc::channel(VOICE_INCOMING_CAPACITY),
        )
        .unwrap();
        port.shared.transition(FRESH, SENT).unwrap();
        port.end_talk();
        port.end_talk();
        assert_eq!(port.shared.state(), RELEASED);
        assert!(gate.admit());
        let late = [17; FRAME_SAMPLES];
        pump.incoming.try_send(Zeroizing::new(late)).unwrap();
        assert_eq!(port.take_voice().as_deref(), Some(&late));
        assert_eq!(port.send_voice(&late), Err(VoicePortError::OutOfOrder));
    }
}
