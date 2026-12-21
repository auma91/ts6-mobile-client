//! One local endpoint for the paired generated-speech lab.

use super::{PairGate, SpeechIo, SpeechSessionError};
use std::{
    sync::{
        Arc, Mutex, TryLockError, Weak,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc as replies,
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, mpsc, oneshot},
    time::sleep_until,
};
use ts6_audio::{FRAME_MS, PcmFrame};
use ts6_codec_probe::track::{Receiver, ReceiverReport};
use tsclient_rs::AbortSignal;
use zeroize::Zeroizing;

pub const VOICE_INCOMING_CAPACITY: usize = 32;
const POLL: Duration = Duration::from_millis(10);
const FRAME: Duration = Duration::from_millis(FRAME_MS);
// Same minimum spacing as the Android lab pump. Never burst after a stall.
const MIN_GAP: Duration = Duration::from_millis(15);
const DRAIN_QUIET: Duration = Duration::from_millis(270);
const PCM_SETTLE_LIMIT: Duration = Duration::from_millis(1);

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
type TimedPcm = (Instant, VoicePcm);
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

#[repr(u8)]
enum PcmCancelStage {
    BeforeDequeue = 0x10,
    BeforeCompute = 0x20,
    AfterCompute = 0x30,
}

#[repr(u8)]
enum PcmCancelCause {
    GateClosed = 1,
    PendingReservation = 2,
    StaleTiming = 3,
    Deadline = 4,
}

impl PairGate {
    fn pcm_admission_failure(&self) -> Option<PcmCancelCause> {
        let state = self.admission_failure()?;
        Some(if Self::snapshot_is_closed(state) {
            PcmCancelCause::GateClosed
        } else {
            PcmCancelCause::PendingReservation
        })
    }
}

struct Request {
    pcm: Option<VoicePcm>,
    reply: Reply,
}

pub(super) struct Shared {
    state: AtomicU8,
    next_send: Mutex<Option<Instant>>,
    receive_busy: AtomicBool,
    gate: Arc<PairGate>,
    deadline: Instant,
    publication: Mutex<()>,
    abort_signal: AbortSignal,
    stopped: Notify,
}

// The local owner and consumer can both defer without waiting. SDK callbacks
// still reserve PairGate independently.
struct ReceiveTurn<'a> {
    shared: &'a Shared,
}

impl Drop for ReceiveTurn<'_> {
    fn drop(&mut self) {
        // A panic must fence quiet completion before another turn can start.
        if std::thread::panicking() {
            self.shared.gate.revoke();
        }
        self.shared.receive_busy.store(false, Ordering::Release);
    }
}

impl Shared {
    fn new(gate: Arc<PairGate>, deadline: Instant) -> Self {
        Self {
            state: AtomicU8::new(FRESH),
            next_send: Mutex::new(None),
            receive_busy: AtomicBool::new(false),
            gate,
            deadline,
            publication: Mutex::new(()),
            abort_signal: AbortSignal::new(),
            stopped: Notify::new(),
        }
    }

    fn try_receive_turn(&self) -> Option<ReceiveTurn<'_>> {
        self.receive_busy
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()?;
        Some(ReceiveTurn { shared: self })
    }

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
        {
            let _publication = self
                .publication
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.gate.revoke();
            self.state.fetch_or(CANCELLED, Ordering::AcqRel);
        }
        // Waking waiters can reenter the port.
        self.abort_signal.abort();
        self.stopped.notify_one();
    }

    pub(super) fn abort_signal(&self) -> &AbortSignal {
        &self.abort_signal
    }

    /// Order a duplex handoff against Stop and the absolute deadline. Normal
    /// gate retirement still permits the release acknowledgement and report.
    pub(super) fn commit_handoff(&self) -> Result<(), SpeechSessionError> {
        {
            let _publication = self
                .publication
                .lock()
                .map_err(|_| SpeechSessionError::Scope)?;
            if self.state() & CANCELLED != 0 || self.abort_signal.is_aborted() {
                return Err(SpeechSessionError::Scope);
            }
            if Instant::now() < self.deadline {
                return Ok(());
            }
        }
        self.cancel();
        Err(SpeechSessionError::Deadline)
    }

    pub(super) fn send_handoff<T>(
        &self,
        sender: oneshot::Sender<T>,
        value: T,
    ) -> Result<(), SpeechSessionError> {
        self.commit_handoff()?;
        // A synchronous wake (or a dropped value) can reenter Stop. Receivers
        // commit independently because the transport can still deliver late.
        sender.send(value).map_err(|_| SpeechSessionError::Scope)?;
        self.commit_handoff()
    }
}

/// Synchronous calls for the staged PCM driver. Run `begin_talk` and
/// `send_voice` on a control worker where bounded acknowledgement waits are
/// allowed. `consume_voice` and `end_talk` do not wait for the pump.
pub struct VoicePort {
    shared: Arc<Shared>,
    requests: mpsc::Sender<Request>,
    incoming: Arc<Mutex<mpsc::Receiver<TimedPcm>>>,
    first_pcm_cancel_code: AtomicU8,
}

pub struct VoicePump {
    shared: Arc<Shared>,
    requests: mpsc::Receiver<Request>,
    incoming: mpsc::Sender<TimedPcm>,
    consumer: Weak<Mutex<mpsc::Receiver<TimedPcm>>>,
}

/// The parent releases authorization only after both SDK endpoints are ready.
/// Use `VoicePort::cancel` to revoke authorization and wake the pump.
pub struct VoiceSignals {
    pub ready: oneshot::Sender<()>,
    pub authorize: oneshot::Receiver<()>,
}

/// Use the same gate and deadline as `run_speech`. Each endpoint owns its
/// bounded incoming queue. The request queue has one slot, including while
/// the caller waits at the authorization barrier.
pub fn voice_port(
    gate: Arc<PairGate>,
    deadline: Instant,
) -> Result<(VoicePort, VoicePump), VoicePortError> {
    let shared = Arc::new(Shared::new(gate, deadline));
    shared.check()?;
    let (request_tx, request_rx) = mpsc::channel(1);
    let (incoming_tx, incoming_rx) = mpsc::channel(VOICE_INCOMING_CAPACITY);
    let incoming = Arc::new(Mutex::new(incoming_rx));
    let consumer = Arc::downgrade(&incoming);
    Ok((
        VoicePort {
            shared: shared.clone(),
            requests: request_tx,
            incoming,
            first_pcm_cancel_code: AtomicU8::new(0),
        },
        VoicePump {
            shared,
            requests: request_rx,
            incoming: incoming_tx,
            consumer,
        },
    ))
}

enum PcmSettleStep {
    Retry,
    Cleared,
}

fn pcm_settle_budget(
    mut now: impl FnMut() -> Instant,
    mut retry: impl FnMut(),
) -> impl FnMut(PcmSettleStep) -> bool {
    let mut until = None;
    move |step| {
        let now = now();
        if now >= *until.get_or_insert_with(|| now + PCM_SETTLE_LIMIT) {
            return false;
        }
        if matches!(step, PcmSettleStep::Retry) {
            retry();
        }
        true
    }
}

fn spin_pcm_settle_budget() -> impl FnMut(PcmSettleStep) -> bool {
    pcm_settle_budget(Instant::now, std::hint::spin_loop)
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

    /// Process one borrowed frame when the endpoint's receive turn is free.
    /// Pending observations share a short settle budget across admissions.
    /// Keep `consume` immediate and bounded. Publish effects only from an
    /// accepted result, and use a zeroizing result for derived private data.
    pub fn consume_voice<T>(&self, consume: impl FnOnce(&PcmFrame) -> T) -> Option<T> {
        self.consume_voice_with_budget(consume, spin_pcm_settle_budget())
    }

    #[cfg(test)]
    fn consume_voice_with_settle<T>(
        &self,
        consume: impl FnOnce(&PcmFrame) -> T,
        mut settle: impl FnMut() -> bool,
    ) -> Option<T> {
        self.consume_voice_with_budget(consume, |step| match step {
            PcmSettleStep::Retry => settle(),
            PcmSettleStep::Cleared => true,
        })
    }

    fn consume_voice_with_budget<T>(
        &self,
        consume: impl FnOnce(&PcmFrame) -> T,
        mut settle: impl FnMut(PcmSettleStep) -> bool,
    ) -> Option<T> {
        self.shared.check().ok()?;
        let _turn = self.shared.try_receive_turn()?;
        let mut incoming = self.incoming.try_lock().ok()?;
        if incoming.is_empty() {
            return None;
        }
        if let Some(cause) = self.shared.gate.pcm_admission_failure() {
            // The receive turn keeps the front frame queued during settlement.
            drop(incoming);
            if !matches!(cause, PcmCancelCause::PendingReservation) || !settle(PcmSettleStep::Retry)
            {
                self.cancel_pcm(PcmCancelStage::BeforeDequeue, cause);
                return None;
            }
            self.check_pcm_admission(None, PcmCancelStage::BeforeDequeue, true, &mut settle)?;
            incoming = self.incoming.try_lock().ok()?;
        }
        let (received_at, pcm) = incoming.try_recv().ok()?;
        drop(incoming);

        self.check_pcm_admission(
            Some(received_at),
            PcmCancelStage::BeforeCompute,
            false,
            &mut settle,
        )?;
        let result = consume(&pcm);
        // A failed observation revokes the gate before releasing its reservation.
        // A successful one can finish before this admission.
        self.check_pcm_admission(
            Some(received_at),
            PcmCancelStage::AfterCompute,
            false,
            &mut settle,
        )?;
        Some(result)
    }

    #[cfg(test)]
    fn check_pcm(&self, received_at: Instant, stage: PcmCancelStage) -> Option<()> {
        self.check_pcm_admission(Some(received_at), stage, false, spin_pcm_settle_budget())
    }

    fn check_pcm_admission(
        &self,
        received_at: Option<Instant>,
        stage: PcmCancelStage,
        mut was_pending: bool,
        mut settle: impl FnMut(PcmSettleStep) -> bool,
    ) -> Option<()> {
        let cause = loop {
            let permission = self.shared.check();
            let cause = if received_at.is_some_and(|at| !super::is_recent(at)) {
                Some(PcmCancelCause::StaleTiming)
            } else if permission == Err(VoicePortError::Deadline) {
                // Before dequeue, use the same deadline handling as entry.
                received_at.map(|_| PcmCancelCause::Deadline)
            } else {
                self.shared.gate.pcm_admission_failure()
            };
            match cause {
                Some(PcmCancelCause::PendingReservation)
                    if permission.is_ok() && settle(PcmSettleStep::Retry) =>
                {
                    was_pending = true;
                }
                Some(cause) => break cause,
                // Check after the gate snapshot so scheduling delays during
                // settlement cannot turn a late clearance into admission.
                None if was_pending && permission.is_ok() && !settle(PcmSettleStep::Cleared) => {
                    break PcmCancelCause::PendingReservation;
                }
                None => return permission.ok(),
            }
        };
        // Revoke while the consumer still excludes quiet completion.
        self.cancel_pcm(stage, cause);
        None
    }

    fn cancel_pcm(&self, stage: PcmCancelStage, cause: PcmCancelCause) {
        let code = stage as u8 | cause as u8;
        let _ = self.first_pcm_cancel_code.compare_exchange(
            0,
            code,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        self.shared.cancel();
    }

    /// The first cancellation recorded by the local PCM consumer.
    /// The high nibble is 1 before dequeue, 2 before computation, or 3 after
    /// computation. The low nibble is 1 for a closed gate, 2 for a pending
    /// reservation on an open gate, 3 for stale timing, or 4 for the deadline.
    pub fn first_pcm_cancel_code(&self) -> Option<u8> {
        let code = self.first_pcm_cancel_code.load(Ordering::Relaxed);
        (code != 0).then_some(code)
    }

    /// Seal outgoing admission immediately. After the last acknowledged frame
    /// the owner can keep receiving. Earlier release cancels the whole attempt.
    pub fn end_talk(&self) {
        let state = self.shared.state.fetch_or(ENDED, Ordering::AcqRel) | ENDED;
        if state != RELEASED && state != FINISHED {
            self.shared.gate.revoke();
        }
    }

    /// Revoke authorization and wake the pump and duplex waiters from any thread.
    pub fn cancel(&self) {
        self.shared.cancel();
    }

    pub(super) fn handoff(&self) -> &Shared {
        &self.shared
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
    pub(super) fn handoff(&self) -> Arc<Shared> {
        self.shared.clone()
    }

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
        reference: Receiver,
        VoiceSignals {
            ready,
            mut authorize,
        }: VoiceSignals,
    ) -> Result<ReceiverReport, VoicePortError> {
        self.announce_ready(io, ready)?;
        loop {
            self.check()?;
            tokio::select! {
                biased;
                _ = self.shared.stopped.notified() => return Err(VoicePortError::Stopped),
                authorized = &mut authorize => {
                    authorized.map_err(|_| VoicePortError::Stopped)?;
                    self.check()?;
                    break;
                }
                _ = self.tick() => {}
            }
        }

        let mut reference = Some(reference);
        let mut drain_until = None;
        loop {
            if let Some(report) = self.poll_receive(
                &mut drain_until,
                &mut reference,
                |reference| io.try_recv_timed_pcm(reference),
                Receiver::finish,
                Instant::now,
            )? {
                return Ok(report);
            }
            let now = Instant::now();
            let wake = (now + POLL).min(self.shared.deadline);
            tokio::select! {
                biased;
                _ = self.shared.stopped.notified() => return Err(VoicePortError::Stopped),
                request = self.requests.recv(), if drain_until.is_none() => {
                    self.check()?;
                    self.handle(io, request.ok_or(VoicePortError::Closed)?)?;
                }
                _ = sleep_until(wake.into()) => {}
            }
        }
    }

    fn poll_receive<R, T>(
        &mut self,
        drain_until: &mut Option<Instant>,
        reference: &mut Option<R>,
        mut receive: impl FnMut(&mut R) -> Result<Option<TimedPcm>, SpeechSessionError>,
        finish: impl FnOnce(R) -> Option<T>,
        now: impl Fn() -> Instant,
    ) -> Result<Option<T>, VoicePortError> {
        self.check()?;
        if self.shared.state() == RELEASED && drain_until.is_none() {
            self.requests.close();
            *drain_until = Some(now() + DRAIN_QUIET);
        }
        for _ in 0..VOICE_INCOMING_CAPACITY {
            self.check()?;
            let active = reference
                .as_mut()
                .ok_or(VoicePortError::IncompleteReceive)?;
            let received = {
                let Some(_turn) = self.shared.try_receive_turn() else {
                    return Ok(None);
                };
                receive(active).map_err(VoicePortError::Speech)?
            };
            let Some(timed_pcm) = received else {
                break;
            };
            self.check()?;
            self.incoming
                .try_send(timed_pcm)
                .map_err(|error| match error {
                    mpsc::error::TrySendError::Full(_) => VoicePortError::IncomingFull,
                    mpsc::error::TrySendError::Closed(_) => VoicePortError::Closed,
                })?;
            if drain_until.is_some() {
                *drain_until = Some(now() + DRAIN_QUIET);
            }
        }
        if !drain_until.is_some_and(|until| now() >= until) || !self.receive_drained()? {
            return Ok(None);
        }
        let report = reference
            .take()
            .and_then(finish)
            .ok_or(VoicePortError::IncompleteReceive)?;
        self.check()?;
        self.shared.transition(RELEASED, FINISHED)?;
        // Use the same atomic admission boundary as the SDK send.
        if !self.shared.gate.admit() {
            return Err(VoicePortError::Stopped);
        }
        Ok(Some(report))
    }

    fn announce_ready(
        &self,
        io: &dyn SpeechIo,
        ready: oneshot::Sender<()>,
    ) -> Result<(), VoicePortError> {
        if !io.owns_gate(&self.shared.gate) {
            return Err(VoicePortError::Speech(SpeechSessionError::Scope));
        }
        self.check()?;
        ready.send(()).map_err(|_| VoicePortError::Closed)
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

    fn check(&self) -> Result<(), VoicePortError> {
        if self.incoming.is_closed() {
            return Err(VoicePortError::Closed);
        }
        self.shared.check()
    }

    fn receive_drained(&self) -> Result<bool, VoicePortError> {
        let consumer = self.consumer.upgrade().ok_or(VoicePortError::Closed)?;
        // Queue emptiness counts only after any consumer's final checks.
        let Some(_turn) = self.shared.try_receive_turn() else {
            return Ok(false);
        };
        let incoming = match consumer.try_lock() {
            Ok(incoming) => incoming,
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Poisoned(_)) => return Err(VoicePortError::Closed),
        };
        self.check()?;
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
    use crate::voice::{CaptureRevocation, MAX_FRAME_AGE};
    use ts6_audio::FRAME_SAMPLES;

    struct GateOnlyIo<'a>(&'a PairGate);

    impl SpeechIo for GateOnlyIo<'_> {
        fn owns_gate(&self, gate: &PairGate) -> bool {
            std::ptr::eq(self.0, gate)
        }

        fn has_next_frame(&self) -> bool {
            panic!("unexpected frame check");
        }

        fn send_frame(&mut self, _: &PcmFrame) -> Result<Zeroizing<Vec<u8>>, SpeechSessionError> {
            panic!("unexpected send");
        }

        fn try_recv_pcm(&self, _: &mut Receiver) -> Result<Option<VoicePcm>, SpeechSessionError> {
            panic!("unexpected receive");
        }

        fn try_recv_timed_pcm(
            &self,
            _: &mut Receiver,
        ) -> Result<Option<TimedPcm>, SpeechSessionError> {
            panic!("unexpected timed receive");
        }

        fn revocation(&self) -> CaptureRevocation {
            panic!("unexpected endpoint revocation");
        }
    }

    #[test]
    fn mismatched_gate_rejects_readiness_without_revoking_endpoint() {
        let endpoint_gate = PairGate::default();
        let (_port, pump) = voice_port(
            Arc::new(PairGate::default()),
            Instant::now() + Duration::from_secs(60),
        )
        .unwrap();
        let (ready_tx, mut ready) = oneshot::channel();

        assert_eq!(
            pump.announce_ready(&GateOnlyIo(&endpoint_gate), ready_tx),
            Err(VoicePortError::Speech(SpeechSessionError::Scope))
        );
        assert_eq!(ready.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        drop(pump);
        assert!(endpoint_gate.admit());
    }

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
    fn incoming_pcm_is_isolated_by_endpoint() {
        let deadline = Instant::now() + Duration::from_secs(60);
        let (first_port, first_pump) = voice_port(Arc::new(PairGate::default()), deadline).unwrap();
        let (second_port, second_pump) =
            voice_port(Arc::new(PairGate::default()), deadline).unwrap();
        let first = [17; FRAME_SAMPLES];
        let second = [19; FRAME_SAMPLES];

        first_pump
            .incoming
            .try_send((Instant::now(), Zeroizing::new(first)))
            .unwrap();
        assert!(second_port.consume_voice(|_| ()).is_none());
        second_pump
            .incoming
            .try_send((Instant::now(), Zeroizing::new(second)))
            .unwrap();
        assert_eq!(first_port.consume_voice(|pcm| pcm == &first), Some(true));
        assert_eq!(second_port.consume_voice(|pcm| pcm == &second), Some(true));
    }

    async fn assert_pending_begin_interrupted(interrupt: fn(&VoicePort), expected: VoicePortError) {
        let wait = Duration::from_secs(5);
        let gate = Arc::new(PairGate::default());
        let (port, mut pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();
        let port = Arc::new(port);
        let worker_port = port.clone();
        let (finished, mut outcome) = oneshot::channel();
        let worker = std::thread::spawn(move || {
            let result = worker_port.begin_talk();
            let _ = finished.send(result);
        });

        // Keep the real reply sender alive and silent until begin_talk returns.
        let request = tokio::time::timeout(wait, pump.requests.recv())
            .await
            .expect("begin_talk did not reach the staged queue")
            .expect("staged request queue closed");
        assert!(request.pcm.is_none());
        assert!(matches!(
            outcome.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(gate.admit());
        pump.incoming
            .try_send((Instant::now(), Zeroizing::new([19; FRAME_SAMPLES])))
            .unwrap();

        interrupt(&port);
        assert!(!gate.admit());
        assert!(port.consume_voice(|_| ()).is_none());
        let result = tokio::time::timeout(wait, outcome)
            .await
            .expect("begin_talk did not return while its reply was withheld")
            .expect("begin_talk worker dropped its outcome");
        worker.join().unwrap();
        assert_eq!(result, Err(expected));

        assert_eq!(
            request.reply.try_send(Ok(())),
            Err(replies::TrySendError::Disconnected(Ok(())))
        );
        assert!(!gate.admit());
        assert!(port.consume_voice(|_| ()).is_none());
    }

    #[tokio::test]
    async fn end_talk_interrupts_pending_begin() {
        assert_pending_begin_interrupted(VoicePort::end_talk, VoicePortError::IncompleteSend).await;
    }

    #[tokio::test]
    async fn cancel_interrupts_pending_begin() {
        assert_pending_begin_interrupted(VoicePort::cancel, VoicePortError::Stopped).await;
    }

    #[test]
    fn end_talk_revokes_an_unacknowledged_frame_and_closes_its_reply() {
        let gate = Arc::new(PairGate::default());
        let (port, pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();
        port.shared.transition(FRESH, TALKING).unwrap();
        port.shared.transition(TALKING, SENDING).unwrap();
        let (reply, result) = replies::sync_channel(1);
        assert!(
            port.requests
                .try_send(Request {
                    pcm: Some(Zeroizing::new([17; FRAME_SAMPLES])),
                    reply,
                })
                .is_ok()
        );
        pump.incoming
            .try_send((Instant::now(), Zeroizing::new([19; FRAME_SAMPLES])))
            .unwrap();

        port.end_talk();
        port.end_talk();
        assert!(!gate.admit());
        assert_eq!(
            port.shared.transition(SENDING, SENT),
            Err(VoicePortError::IncompleteSend)
        );
        assert!(port.consume_voice(|_| ()).is_none());
        drop(pump);
        assert_eq!(result.try_recv(), Err(replies::TryRecvError::Disconnected));
    }

    #[test]
    fn pump_completes_only_after_a_full_quiet_period_since_late_pcm() {
        let start = Instant::now();
        let gate = Arc::new(PairGate::default());
        let (port, mut pump) = voice_port(gate.clone(), start + Duration::from_secs(60)).unwrap();
        port.shared.transition(FRESH, SENT).unwrap();
        port.end_talk();

        let mut drain_until = None;
        let mut receipt = Some(());
        let mut poll_at = |now, mut incoming: Option<TimedPcm>| {
            pump.poll_receive(
                &mut drain_until,
                &mut receipt,
                |_| Ok(incoming.take()),
                Some,
                || now,
            )
        };

        let late_at = start + DRAIN_QUIET - POLL;
        let extended_due = late_at + DRAIN_QUIET;
        assert_eq!(poll_at(start, None), Ok(None));
        assert_eq!(poll_at(late_at, None), Ok(None));
        let late = [17; FRAME_SAMPLES];
        assert_eq!(
            poll_at(late_at, Some((late_at, Zeroizing::new(late)))),
            Ok(None)
        );
        // Empty the real pump queue without subjecting synthetic time to PCM age checks.
        let (_, delivered) = port.incoming.lock().unwrap().try_recv().unwrap();
        assert_eq!(&*delivered, &late);
        assert_eq!(poll_at(start + DRAIN_QUIET, None), Ok(None));
        assert_eq!(poll_at(extended_due - POLL, None), Ok(None));
        assert_eq!(port.shared.state(), RELEASED);
        assert_eq!(poll_at(extended_due, None), Ok(Some(())));
        assert_eq!(port.shared.state(), FINISHED);
        assert!(gate.admit());
    }

    #[test]
    fn pump_rejects_completion_when_the_gate_denies_admission() {
        for pending_observer in [false, true] {
            let now = Instant::now();
            let gate = Arc::new(PairGate::default());
            let (port, mut pump) = voice_port(gate.clone(), now + Duration::from_secs(60)).unwrap();
            port.shared.transition(FRESH, SENT).unwrap();
            port.end_talk();

            let mut complete = || {
                pump.poll_receive(
                    &mut Some(now),
                    &mut Some(()),
                    |_| Ok(None),
                    |_| {
                        if !pending_observer {
                            gate.revoke();
                        }
                        Some(())
                    },
                    || now,
                )
            };
            if pending_observer {
                gate.record(|| {
                    assert_eq!(port.shared.check(), Ok(()));
                    assert_eq!(complete(), Err(VoicePortError::Stopped));
                    true
                });
                // The state transition passed before final admission rejected the receipt.
                assert_eq!(port.shared.state(), FINISHED);
            } else {
                assert_eq!(complete(), Err(VoicePortError::Stopped));
                assert_eq!(port.shared.state(), RELEASED);
            }
        }
    }

    #[test]
    fn quiet_drain_waits_for_the_consumer_and_honors_stop() {
        let (port, pump) = voice_port(
            Arc::new(PairGate::default()),
            Instant::now() + Duration::from_secs(60),
        )
        .unwrap();
        port.shared.transition(FRESH, SENT).unwrap();
        port.end_talk();
        let late = [17; FRAME_SAMPLES];

        pump.incoming
            .try_send((Instant::now(), Zeroizing::new(late)))
            .unwrap();
        assert_eq!(pump.receive_drained(), Ok(false));
        assert_eq!(port.consume_voice(|pcm| pcm == &late), Some(true));
        assert_eq!(pump.receive_drained(), Ok(true));

        pump.incoming
            .try_send((Instant::now(), Zeroizing::new(late)))
            .unwrap();
        let mut entered = false;
        let result = port.consume_voice(|pcm| {
            entered = true;
            assert_eq!(pump.receive_drained(), Ok(false));
            port.cancel();
            pcm[0]
        });
        assert!(entered);
        assert_eq!(result, None);
        assert_eq!(pump.receive_drained(), Err(VoicePortError::Stopped));
        assert_eq!(
            pump.shared.transition(RELEASED, FINISHED),
            Err(VoicePortError::Stopped)
        );
    }

    #[test]
    fn stale_pcm_revokes_before_quiet_drain_can_finish() {
        let gate = Arc::new(PairGate::default());
        let (port, pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();
        port.shared.transition(FRESH, SENT).unwrap();
        port.end_talk();
        let received_at = Instant::now() - 2 * MAX_FRAME_AGE;
        pump.incoming
            .try_send((received_at, Zeroizing::new([17; FRAME_SAMPLES])))
            .unwrap();

        assert!(port.consume_voice(|_| ()).is_none());
        assert!(!gate.admit());
        assert_eq!(pump.receive_drained(), Err(VoicePortError::Stopped));
        assert_eq!(port.first_pcm_cancel_code(), Some(0x23));

        port.cancel();
        assert_eq!(
            port.check_pcm(Instant::now(), PcmCancelStage::AfterCompute),
            None
        );
        assert_eq!(port.first_pcm_cancel_code(), Some(0x23));
    }

    #[test]
    fn pcm_that_expires_during_consumption_revokes_before_quiet_drain() {
        let gate = Arc::new(PairGate::default());
        let (port, pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();
        port.shared.transition(FRESH, SENT).unwrap();
        port.end_talk();
        pump.incoming
            .try_send((Instant::now(), Zeroizing::new([17; FRAME_SAMPLES])))
            .unwrap();

        let mut entered = false;
        let result = port.consume_voice(|pcm| {
            entered = true;
            std::thread::sleep(MAX_FRAME_AGE + POLL);
            assert!(gate.admit());
            assert_eq!(pump.receive_drained(), Ok(false));
            pcm[0]
        });

        assert!(entered);
        assert_eq!(result, None);
        assert!(!gate.admit());
        assert_eq!(pump.receive_drained(), Err(VoicePortError::Stopped));
        assert_eq!(port.first_pcm_cancel_code(), Some(0x33));
    }

    #[test]
    fn pcm_check_records_deadline_for_recent_pcm() {
        let (mut port, _pump) =
            voice_port(Arc::default(), Instant::now() + Duration::from_secs(60)).unwrap();
        let now = Instant::now();
        // Expire the check deterministically after a successful construction.
        port.shared = Arc::new(Shared::new(Arc::default(), now));

        assert_eq!(port.check_pcm(now, PcmCancelStage::AfterCompute), None);
        assert_eq!(port.first_pcm_cancel_code(), Some(0x34));
        assert!(port.handoff().abort_signal().is_aborted());
    }

    #[test]
    fn permission_withdrawal_during_consumption_rejects_the_result() {
        let gate = Arc::new(PairGate::default());
        let (port, pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();
        pump.incoming
            .try_send((Instant::now(), Zeroizing::new([17; FRAME_SAMPLES])))
            .unwrap();

        let mut entered = false;
        let result = port.consume_voice(|pcm| {
            entered = true;
            gate.permissions_changed();
            pcm[0]
        });

        assert!(entered);
        assert_eq!(result, None);
        assert_eq!(port.first_pcm_cancel_code(), Some(0x31));
    }

    #[test]
    fn owner_receive_reservation_defers_consumer_without_losing_queued_pcm() {
        let gate = Arc::new(PairGate::default());
        let observation = crate::voice::Observation::new((), gate.clone());
        let (port, mut pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();
        let queued = [17; FRAME_SAMPLES];
        pump.incoming
            .try_send((Instant::now(), Zeroizing::new(queued)))
            .unwrap();

        assert_eq!(
            pump.poll_receive(
                &mut None,
                &mut Some(()),
                |_| {
                    observation
                        .poll(|_| {
                            assert!(!gate.admit());
                            assert_eq!(
                                port.consume_voice::<()>(|_| panic!("consumer entered")),
                                None
                            );
                            Ok(None)
                        })
                        .map_err(SpeechSessionError::Receive)
                },
                Some,
                Instant::now,
            ),
            Ok(None)
        );
        assert!(gate.admit(), "the owner's receive poll revoked the gate");
        assert_eq!(port.consume_voice(|pcm| pcm == &queued), Some(true));
        assert_eq!(port.first_pcm_cancel_code(), None);
    }

    #[test]
    fn consumer_defers_owner_receive_at_quiet_completion() {
        let now = Instant::now();
        let gate = Arc::new(PairGate::default());
        let (port, mut pump) = voice_port(gate.clone(), now + Duration::from_secs(60)).unwrap();
        port.shared.transition(FRESH, SENT).unwrap();
        port.end_talk();
        pump.incoming
            .try_send((now, Zeroizing::new([17; FRAME_SAMPLES])))
            .unwrap();
        let mut drain_until = Some(now);
        let mut reference = Some(());

        assert_eq!(
            port.consume_voice(|pcm| {
                assert_eq!(
                    pump.poll_receive(
                        &mut drain_until,
                        &mut reference,
                        |_| panic!("owner receive entered"),
                        Some,
                        || now,
                    ),
                    Ok(None)
                );
                pcm[0]
            }),
            Some(17)
        );
        assert_eq!(port.shared.state(), RELEASED);
        assert_eq!(reference, Some(()));
        assert_eq!(
            pump.poll_receive(
                &mut drain_until,
                &mut reference,
                |_| {
                    gate.record(|| {
                        assert!(!gate.admit());
                        true
                    });
                    Ok(None)
                },
                Some,
                || now,
            ),
            Ok(Some(()))
        );
        assert_eq!(port.shared.state(), FINISHED);
        assert!(gate.admit());
        assert_eq!(port.first_pcm_cancel_code(), None);
        gate.revoke();
        assert_eq!(port.consume_voice(|_| ()), None);
        assert_eq!(port.first_pcm_cancel_code(), None);
    }

    #[test]
    fn consumer_panic_fences_quiet_completion() {
        let gate = Arc::new(PairGate::default());
        let (port, pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();
        port.shared.transition(FRESH, SENT).unwrap();
        port.end_talk();
        pump.incoming
            .try_send((Instant::now(), Zeroizing::new([17; FRAME_SAMPLES])))
            .unwrap();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            port.consume_voice::<()>(|_| panic!("consumer failed"))
        }));

        assert!(result.is_err());
        assert!(gate.revoked_and_idle());
        assert_eq!(pump.receive_drained(), Err(VoicePortError::Stopped));
    }

    #[test]
    fn pending_gate_observer_prevents_consumer_entry() {
        let gate = Arc::new(PairGate::default());
        let (port, pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();
        port.shared.transition(FRESH, SENT).unwrap();
        port.end_talk();
        pump.incoming
            .try_send((Instant::now(), Zeroizing::new([17; FRAME_SAMPLES])))
            .unwrap();

        gate.record(|| {
            assert_eq!(port.shared.check(), Ok(()));
            let result = port.consume_voice::<()>(|_| panic!("consumer entered"));
            assert_eq!(result, None);
            true
        });

        assert_eq!(port.incoming.lock().unwrap().len(), 1);
        assert!(gate.revoked_and_idle());
        assert_eq!(pump.receive_drained(), Err(VoicePortError::Stopped));
        assert_eq!(port.first_pcm_cancel_code(), Some(0x12));
    }

    #[test]
    fn pending_gate_observer_rejects_pcm_at_pre_computation_check() {
        let gate = Arc::new(PairGate::default());
        let (port, _pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();

        gate.record(|| {
            assert_eq!(
                port.check_pcm(Instant::now(), PcmCancelStage::BeforeCompute),
                None
            );
            assert_eq!(port.first_pcm_cancel_code(), Some(0x22));
            true
        });
        assert!(gate.revoked_and_idle());
    }

    #[test]
    fn pending_gate_observer_does_not_cancel_an_empty_queue() {
        let gate = Arc::new(PairGate::default());
        let (port, _pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();

        gate.record(|| {
            assert!(!gate.admit());
            assert_eq!(
                port.consume_voice::<()>(|_| panic!("consumer entered")),
                None
            );
            true
        });

        assert!(gate.admit());
        assert!(!port.handoff().abort_signal().is_aborted());
        assert_eq!(port.first_pcm_cancel_code(), None);
    }

    #[test]
    fn pending_observation_settles_before_dequeue_only_on_success() {
        use crate::voice::{Observation, ObservationError};

        for lost in [false, true] {
            let gate = Arc::new(PairGate::default());
            let observation = Observation::new((), gate.clone());
            let (port, pump) =
                voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();

            let result = std::thread::scope(|scope| {
                let (entered, pending) = replies::channel();
                let (resume, release) = replies::channel();
                let wait = Duration::from_secs(5);
                let observation = &observation;
                let observer = scope.spawn(move || {
                    observation.poll(|_| {
                        entered.send(()).unwrap();
                        release.recv_timeout(wait).unwrap();
                        if lost {
                            assert!(observation.try_observe().is_none());
                        }
                        Ok(())
                    })
                });

                let mut finish_observation = Some(move || {
                    resume.send(()).unwrap();
                    observer.join().unwrap()
                });
                pending.recv_timeout(wait).unwrap();
                pump.incoming
                    .try_send((Instant::now(), Zeroizing::new([17; FRAME_SAMPLES])))
                    .unwrap();

                let result = port.consume_voice_with_settle(
                    |pcm| {
                        assert!(!lost, "consumer entered after a dropped observation");
                        pcm[0]
                    },
                    || {
                        assert_eq!(port.incoming.try_lock().unwrap().len(), 1);
                        assert!(port.shared.try_receive_turn().is_none());
                        let observed = finish_observation.take().unwrap()();
                        let expected = if lost {
                            Err(ObservationError::Dropped)
                        } else {
                            Ok(())
                        };
                        assert_eq!(observed, expected);
                        true
                    },
                );
                assert!(finish_observation.is_none());
                result
            });

            assert_eq!(result, (!lost).then_some(17));
            assert_eq!(port.incoming.lock().unwrap().len(), usize::from(lost));
            assert_eq!(gate.admit(), !lost);
            assert_eq!(port.handoff().abort_signal().is_aborted(), lost);
            assert_eq!(port.first_pcm_cancel_code(), lost.then_some(0x11));
        }
    }

    #[test]
    fn settlement_cap_rejects_late_clearance_at_dequeue_and_publication() {
        for (pending_before_dequeue, clears_at_cap) in [(true, true), (false, true), (true, false)]
        {
            let gate = Arc::new(PairGate::default());
            let started_at = Instant::now();
            let now = std::cell::Cell::new(started_at);
            let (port, pump) =
                voice_port(gate.clone(), started_at + Duration::from_secs(60)).unwrap();

            let result = std::thread::scope(|scope| {
                let (begin, observe) = replies::channel();
                let (entered, pending) = replies::channel();
                let (resume, release) = replies::channel();
                let wait = Duration::from_secs(5);
                let observer_gate = &gate;
                let observer = scope.spawn(move || {
                    observe.recv_timeout(wait).unwrap();
                    observer_gate.record(|| {
                        entered.send(()).unwrap();
                        release.recv_timeout(wait).unwrap();
                        true
                    });
                });
                let mut finish_observation = Some(move || {
                    resume.send(()).unwrap();
                    observer.join().unwrap();
                });
                let start_observation = || {
                    begin.send(()).unwrap();
                    pending.recv_timeout(wait).unwrap();
                };
                if pending_before_dequeue {
                    start_observation();
                }
                pump.incoming
                    .try_send((Instant::now(), Zeroizing::new([17; FRAME_SAMPLES])))
                    .unwrap();

                let result = port.consume_voice_with_budget(
                    |pcm| {
                        if pending_before_dequeue {
                            assert!(!clears_at_cap, "late clearance allowed dequeue");
                            // An uncontended publication may follow a longer computation.
                            now.set(started_at + 2 * PCM_SETTLE_LIMIT);
                        } else {
                            start_observation();
                        }
                        pcm[0]
                    },
                    pcm_settle_budget(
                        || now.get(),
                        || {
                            if clears_at_cap {
                                now.set(started_at + PCM_SETTLE_LIMIT);
                            }
                            finish_observation.take().unwrap()();
                        },
                    ),
                );
                assert!(finish_observation.is_none());
                result
            });

            assert_eq!(result, (!clears_at_cap).then_some(17));
            let queued = usize::from(pending_before_dequeue && clears_at_cap);
            assert_eq!(port.incoming.lock().unwrap().len(), queued);
            assert_eq!(gate.revoked_and_idle(), clears_at_cap);
            assert_eq!(port.handoff().abort_signal().is_aborted(), clears_at_cap);
            let code = if pending_before_dequeue { 0x12 } else { 0x32 };
            assert_eq!(port.first_pcm_cancel_code(), clears_at_cap.then_some(code));
        }
    }

    #[test]
    fn completed_observation_during_consumption_preserves_only_valid_pcm() {
        use crate::voice::{Observation, ObservationError};

        for (lost, expected) in [(false, Some(17)), (true, None)] {
            let gate = Arc::new(PairGate::default());
            let observation = Observation::new((), gate.clone());
            let (port, pump) =
                voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();
            pump.incoming
                .try_send((Instant::now(), Zeroizing::new([17; FRAME_SAMPLES])))
                .unwrap();

            let result = port.consume_voice(|pcm| {
                assert!(port.incoming.try_lock().is_ok());
                let observed = std::thread::scope(|scope| {
                    let observer = scope.spawn(|| {
                        observation.poll(|_| {
                            assert!(!gate.admit());
                            if lost {
                                // A callback misses the observer lock held by this poll.
                                assert!(observation.try_observe().is_none());
                            }
                            Ok(())
                        })
                    });
                    observer.join().unwrap()
                });
                let expected_observation = if lost {
                    Err(ObservationError::Dropped)
                } else {
                    Ok(())
                };
                assert_eq!(observed, expected_observation);
                assert_eq!(gate.is_closed(), lost);
                pcm[0]
            });

            assert_eq!(result, expected);
            assert_eq!(gate.admit(), !lost);
            assert_eq!(port.handoff().abort_signal().is_aborted(), lost);
        }
    }

    #[test]
    fn pending_gate_observer_rejects_computed_pcm_before_quiet_completion() {
        let gate = Arc::new(PairGate::default());
        let (port, pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();
        port.shared.transition(FRESH, SENT).unwrap();
        port.end_talk();

        let wait = Duration::from_secs(5);
        let result = std::thread::scope(|scope| {
            let (begin, observe) = replies::channel();
            let (entered, pending) = replies::channel();
            let (resume, release) = replies::channel();
            let observer_gate = &gate;
            let observer = scope.spawn(move || {
                observe.recv_timeout(wait).unwrap();
                observer_gate.record(|| {
                    entered.send(()).unwrap();
                    release.recv_timeout(wait).unwrap();
                    true
                });
            });

            pump.incoming
                .try_send((Instant::now(), Zeroizing::new([17; FRAME_SAMPLES])))
                .unwrap();
            let result = port.consume_voice(|pcm| {
                begin.send(()).unwrap();
                pending.recv_timeout(wait).unwrap();
                assert_eq!(port.shared.check(), Ok(()));
                pcm[0]
            });
            drop(begin);
            resume.send(()).unwrap();
            observer.join().unwrap();
            result
        });

        assert_eq!(result, None);
        assert!(gate.revoked_and_idle());
        assert_eq!(pump.receive_drained(), Err(VoicePortError::Stopped));
        assert_eq!(port.first_pcm_cancel_code(), Some(0x32));
        assert_eq!(
            pump.shared.transition(RELEASED, FINISHED),
            Err(VoicePortError::Stopped)
        );
    }

    #[test]
    fn stop_and_reply_share_the_final_publication_boundary() {
        let gate = Arc::new(PairGate::default());
        let (port, _pump) = voice_port(gate, Instant::now() + Duration::from_secs(60)).unwrap();
        let (reply, mut receive) = oneshot::channel();
        assert_eq!(port.handoff().send_handoff(reply, ()), Ok(()));
        assert_eq!(receive.try_recv().ok(), Some(()));

        let (reply, mut receive) = oneshot::channel();
        let (prepared, ready) = replies::sync_channel(0);
        let (resume, stopped) = replies::sync_channel(0);

        std::thread::scope(|scope| {
            let port = &port;
            let publisher = scope.spawn(move || {
                // Force Stop between the worker's early check and final commit.
                assert!(!port.handoff().abort_signal().is_aborted());
                prepared.send(()).unwrap();
                stopped.recv().unwrap();
                port.handoff().send_handoff(reply, ())
            });

            ready.recv().unwrap();
            port.cancel();
            resume.send(()).unwrap();
            assert_eq!(publisher.join().unwrap(), Err(SpeechSessionError::Scope));
        });

        assert!(matches!(
            receive.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
    }

    #[test]
    fn stop_during_report_wake_rejects_owner_completion() {
        use std::{
            future::Future,
            pin::Pin,
            task::{Context, Wake, Waker},
        };

        struct StopOnWake(Arc<VoicePort>);

        impl Wake for StopOnWake {
            fn wake(self: Arc<Self>) {
                // Fail instead of blocking if the sender ever wakes under this lock.
                assert!(self.0.shared.publication.try_lock().is_ok());
                self.0.cancel();
            }
        }

        let gate = Arc::new(PairGate::default());
        let (port, pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();
        gate.revoke();
        let port = Arc::new(port);
        let (done, mut report) = oneshot::channel();
        let waker = Waker::from(Arc::new(StopOnWake(port.clone())));
        let mut cx = Context::from_waker(&waker);
        assert!(Pin::new(&mut report).poll(&mut cx).is_pending());

        let result = ReceiverReport {
            expected: 1,
            matched: 1,
        };
        assert_eq!(
            pump.handoff().send_handoff(done, (1, result)),
            Err(SpeechSessionError::Scope)
        );
        assert!(port.handoff().abort_signal().is_aborted());
        assert!(report.try_recv().is_ok());
    }

    #[test]
    fn expired_owner_handoff_closes_the_report_channel_without_sending() {
        let gate = Arc::new(PairGate::default());
        gate.revoke();
        let handoff = Shared::new(gate, Instant::now());
        let (done, mut report) = oneshot::channel();
        let result = ReceiverReport {
            expected: 1,
            matched: 1,
        };

        assert_eq!(
            handoff.send_handoff(done, (1, result)),
            Err(SpeechSessionError::Deadline)
        );
        assert!(handoff.abort_signal().is_aborted());
        assert!(matches!(
            report.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
    }

    #[tokio::test]
    async fn stop_fences_an_already_pending_send() {
        let gate = Arc::new(PairGate::default());
        let (port, pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();
        port.shared.transition(FRESH, SENDING).unwrap();
        let (reply, result) = replies::sync_channel(1);
        let request = Request {
            pcm: Some(Zeroizing::new([17; FRAME_SAMPLES])),
            reply,
        };

        port.cancel();
        assert!(!gate.admit());
        assert_eq!(
            pump.handle(&mut GateOnlyIo(&gate), request),
            Err(VoicePortError::Stopped)
        );
        assert_eq!(result.try_recv(), Ok(Err(VoicePortError::Stopped)));
        tokio::time::timeout(Duration::from_secs(5), pump.shared.stopped.notified())
            .await
            .expect("Stop did not wake the pump");
    }

    #[test]
    fn end_talk_after_final_send_preserves_incoming_pcm() {
        let gate = Arc::new(PairGate::default());
        let (port, pump) =
            voice_port(gate.clone(), Instant::now() + Duration::from_secs(60)).unwrap();
        port.shared.transition(FRESH, SENT).unwrap();
        port.end_talk();
        port.end_talk();
        assert_eq!(port.shared.state(), RELEASED);
        assert!(gate.admit());
        let late = [17; FRAME_SAMPLES];
        pump.incoming
            .try_send((Instant::now(), Zeroizing::new(late)))
            .unwrap();
        assert_eq!(port.consume_voice(|pcm| pcm == &late), Some(true));
        assert_eq!(port.send_voice(&late), Err(VoicePortError::OutOfOrder));
    }
}
