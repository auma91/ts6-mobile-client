//! One local participant in a two-process synthetic speech check.
use super::{
    PairGate, SpeechSessionError as Error, VoicePort, VoicePortError, VoicePump, VoiceSignals,
    port::Shared, prepare::Pair, voice_port,
};
use crate::{
    admitted::chat::{ChatControlError, bind_pair},
    connection::Mute,
    lab_policy::Placement,
    text::PairSide,
};
use std::{
    num::{NonZeroU16, NonZeroU64},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::{
    runtime::Builder,
    sync::oneshot,
    time::{sleep, sleep_until},
};
use ts6_codec_probe::track::{Receiver, ReceiverReport, Track};

type Proof = [u8; 32];

struct Pending<T, U> {
    notice: oneshot::Receiver<T>,
    reply: oneshot::Sender<U>,
}

/// One single-use private pipe in each direction. Only wait off the UI thread.
struct Link<T, U> {
    pending: Mutex<Option<Pending<T, U>>>,
    reply: Mutex<Option<oneshot::Sender<U>>>,
}

struct Ends<T, U> {
    send: oneshot::Sender<T>,
    receive: oneshot::Receiver<U>,
}

fn link<T, U>() -> (Link<T, U>, Ends<T, U>) {
    let (send, rx) = oneshot::channel();
    let (tx, receive) = oneshot::channel();
    (
        Link {
            pending: Mutex::new(Some(Pending {
                notice: rx,
                reply: tx,
            })),
            reply: Mutex::new(None),
        },
        Ends { send, receive },
    )
}

pub struct VoiceCaller {
    port: VoicePort,
    identity: Link<Proof, Proof>,
    policy: Link<Proof, Proof>,
    start: Link<(), ()>,
    release: Link<(), ()>,
    done: Mutex<Option<oneshot::Receiver<(usize, ReceiverReport)>>>,
    pump_failure: Arc<OnceLock<VoicePortError>>,
    deadline: Instant,
}

pub struct VoiceOwner {
    gate: Arc<PairGate>,
    identity: Ends<Proof, Proof>,
    policy: Ends<Proof, Proof>,
    release: Ends<(), ()>,
    signals: VoiceSignals,
    pump: VoicePump,
    outgoing: Track,
    reference: Receiver,
    done: oneshot::Sender<(usize, ReceiverReport)>,
    pump_failure: Arc<OnceLock<VoicePortError>>,
    deadline: Instant,
}

#[derive(Debug)]
pub(crate) enum VoiceOwnerError {
    Binding(ChatControlError),
    Speech(Error),
}

impl From<Error> for VoiceOwnerError {
    fn from(error: Error) -> Self {
        Self::Speech(error)
    }
}

/// Sanitized pump classification shared with the standalone Windows lab example.
#[doc(hidden)]
#[cfg(any(
    windows,
    test,
    all(
        feature = "paired-ffi",
        target_os = "android",
        target_arch = "x86_64",
        debug_assertions
    )
))]
pub fn pump_code(error: VoicePortError) -> &'static str {
    use super::{ObservationError, SpeechSendError};

    match error {
        VoicePortError::Closed => "closed",
        VoicePortError::Stopped => "stopped",
        VoicePortError::Deadline | VoicePortError::Speech(Error::Deadline) => "deadline",
        VoicePortError::OutOfOrder => "out_of_order",
        VoicePortError::InvalidFrame => "invalid_frame",
        VoicePortError::IncompleteSend => "send_incomplete",
        VoicePortError::IncompleteReceive => "receive_incomplete",
        VoicePortError::IncomingFull => "incoming_full",
        VoicePortError::Speech(Error::Send(error)) => match error {
            SpeechSendError::Scope => "send_scope",
            SpeechSendError::Capture => "capture",
            SpeechSendError::Encode => "encode",
            SpeechSendError::Enqueue => "enqueue",
        },
        VoicePortError::Speech(Error::Receive(error)) => match error {
            ObservationError::Invalidated => "receive_invalidated",
            ObservationError::Contended => "receive_contended",
            ObservationError::Dropped => "receive_dropped",
        },
        VoicePortError::Speech(Error::Scope) => "scope",
        VoicePortError::Speech(_) => "speech",
    }
}

pub(crate) struct VoiceHold {
    deadline: Instant,
    handoff: Arc<Shared>,
}

impl VoiceHold {
    pub(crate) async fn wait(self) {
        self.wait_until(sleep_until).await;
    }

    async fn wait_until<F: Future<Output = ()>>(
        self,
        timer: impl FnOnce(tokio::time::Instant) -> F,
    ) {
        tokio::select! {
            _ = self.handoff.abort_signal().wait_for_abort() => {},
            () = timer(self.deadline.into()) => {},
        }
    }
}

pub fn duplex(side: PairSide, staged: &[u8]) -> Option<(VoiceCaller, VoiceOwner)> {
    let [first, second] = Track::pair_from_bytes(staged)?;
    let (outgoing, incoming) = match side {
        PairSide::Android => (first, second),
        PairSide::Windows => (second, first),
    };
    let reference = incoming.into_receiver()?;
    let deadline = Instant::now() + Duration::from_secs(90);
    let gate = Arc::new(PairGate::default());
    let (port, pump) = voice_port(gate.clone(), deadline).ok()?;
    let (identity, ids) = link();
    let (policy, policies) = link();
    let (start, launch) = link();
    let (release, released) = link();
    let (done, report) = oneshot::channel();
    let pump_failure = Arc::new(OnceLock::new());
    Some((
        VoiceCaller {
            port,
            identity,
            policy,
            start,
            release,
            done: Mutex::new(Some(report)),
            pump_failure: pump_failure.clone(),
            deadline,
        },
        VoiceOwner {
            gate,
            identity: ids,
            policy: policies,
            release: released,
            pump,
            signals: VoiceSignals {
                ready: launch.send,
                authorize: launch.receive,
            },
            outgoing,
            reference,
            done,
            pump_failure,
            deadline,
        },
    ))
}

impl VoiceCaller {
    pub fn cancel(&self) {
        self.port.cancel();
    }

    pub fn proof(&self) -> Option<Proof> {
        self.observe(&self.identity)
    }
    pub fn bind(&self, proof: Proof) -> bool {
        self.send(&self.identity, proof)
    }
    pub fn policy(&self) -> Option<Proof> {
        self.observe(&self.policy)
    }
    pub fn agree(&self, proof: Proof) -> bool {
        self.send(&self.policy, proof)
    }
    pub fn ready(&self) -> bool {
        self.observe(&self.start).is_some()
    }
    pub fn authorize(&self) -> bool {
        self.send(&self.start, ())
    }
    pub fn port(&self) -> &VoicePort {
        &self.port
    }
    /// The first error returned by the worker's pump, including after retirement.
    pub fn pump_failure(&self) -> Option<VoicePortError> {
        self.pump_failure.get().copied()
    }
    pub fn released(&self) -> bool {
        self.observe(&self.release).is_some()
    }
    pub fn restore_mute(&self) -> bool {
        self.send(&self.release, ())
    }
    pub fn report(&self) -> Option<(usize, ReceiverReport)> {
        if self.port.handoff().abort_signal().is_aborted() {
            return None;
        }
        let report = self.done.lock().ok()?.take()?;
        self.wait_for_owner(report)
    }

    fn observe<T, U>(&self, link: &Link<T, U>) -> Option<T> {
        if self.port.handoff().abort_signal().is_aborted() {
            return None;
        }
        let Pending { notice, reply } = link.pending.lock().ok()?.take()?;
        let value = self.wait_for_owner(notice)?;
        // Only this observer owns the pending reply. Move any previous sender
        // out of the slot before dropping it.
        let previous = link.reply.try_lock().ok()?.replace(reply);
        drop(previous);
        Some(value)
    }

    fn wait_for_owner<T>(&self, rx: oneshot::Receiver<T>) -> Option<T> {
        let value = {
            let runtime = Builder::new_current_thread().enable_time().build().ok()?;
            runtime.block_on(self.owner_value(rx))
        };
        self.port.handoff().commit_handoff().ok()?;
        value
    }

    async fn owner_value<T>(&self, rx: oneshot::Receiver<T>) -> Option<T> {
        tokio::select! {
            biased;
            _ = self.port.handoff().abort_signal().wait_for_abort() => None,
            () = sleep_until(self.deadline.into()) => None,
            value = rx => value.ok(),
        }
    }

    fn send<T, U>(&self, link: &Link<T, U>, value: U) -> bool {
        let handoff = self.port.handoff();
        if handoff.commit_handoff().is_err() {
            return false;
        }
        let Some(reply) = link.reply.try_lock().ok().and_then(|mut slot| slot.take()) else {
            return false;
        };
        handoff.send_handoff(reply, value).is_ok()
    }
}

impl Drop for VoiceCaller {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl VoiceOwner {
    /// The worker's bound must cover the duplex deadline fixed at construction.
    pub async fn run(
        self,
        placement: &Placement<'_>,
        handle: NonZeroU64,
        mute: &Mute,
        bound: tokio::time::Instant,
    ) -> Result<(), Error> {
        match self.run_for_hold(placement, handle, mute, bound).await {
            Ok(_) => Ok(()),
            Err(VoiceOwnerError::Binding(_)) => Err(Error::Scope),
            Err(VoiceOwnerError::Speech(error)) => Err(error),
        }
    }

    pub(crate) async fn run_for_hold(
        self,
        placement: &Placement<'_>,
        handle: NonZeroU64,
        mute: &Mute,
        bound: tokio::time::Instant,
    ) -> Result<VoiceHold, VoiceOwnerError> {
        let deadline = owner_deadline(self.deadline, bound)?;
        let handoff = self.pump.handoff();
        let binding = bind_pair(
            placement,
            deadline.into(),
            handoff.abort_signal(),
            self.identity.send,
            self.identity.receive,
        )
        .await
        .map_err(VoiceOwnerError::Binding)?;
        handoff.commit_handoff()?;
        if placement.client().view_revision() != binding.revision {
            return Err(Error::Scope.into());
        }
        let peer = binding.peer();
        let slot = u16::try_from(peer.slot)
            .ok()
            .and_then(NonZeroU16::new)
            .ok_or(Error::Scope)?;
        let pair = Pair {
            placement,
            peer: (slot, peer.uid),
            gate: self.gate.clone(),
            deadline,
        };
        let prepared = pair.prepare().await?;
        let fingerprint = prepared.fingerprint();
        let policy = rendezvous(self.policy, fingerprint, &handoff);
        let released = rendezvous(self.release, (), &handoff);
        let (report, sent) = prepared
            .run(
                policy,
                handle,
                mute,
                self.outgoing,
                async move |io| {
                    self.pump
                        .run(io, self.reference, self.signals)
                        .await
                        .map_err(|error| record_pump_failure(&self.pump_failure, error))
                },
                released,
            )
            .await?;
        sleep(Duration::from_millis(350)).await;
        if !self.gate.revoked_and_idle() || !placement.current_muted_loopback() {
            return Err(Error::Scope.into());
        }
        handoff.send_handoff(self.done, (sent, report))?;
        Ok(VoiceHold { deadline, handoff })
    }
}

fn record_pump_failure(slot: &OnceLock<VoicePortError>, error: VoicePortError) -> Error {
    let _ = slot.set(error);
    Error::Pump
}

fn owner_deadline(deadline: Instant, bound: tokio::time::Instant) -> Result<Instant, Error> {
    // The caller and PCM port already use this absolute deadline.
    (deadline <= bound.into_std())
        .then_some(deadline)
        .ok_or(Error::Deadline)
}

async fn rendezvous<T>(ends: Ends<T, T>, value: T, handoff: &Shared) -> Result<T, Error> {
    handoff.send_handoff(ends.send, value)?;
    let reply = tokio::select! {
        biased;
        _ = handoff.abort_signal().wait_for_abort() => Err(Error::Scope),
        reply = ends.receive => reply.map_err(|_| Error::Scope),
    }?;
    handoff.commit_handoff()?;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        future::poll_fn,
        task::{Context, Poll, Waker},
    };

    #[test]
    fn first_pump_failure_survives_a_later_stop() {
        let slot = OnceLock::new();
        let first = VoicePortError::Speech(Error::Send(crate::voice::SpeechSendError::Capture));

        assert_eq!(slot.get(), None);
        assert_eq!(record_pump_failure(&slot, first), Error::Pump);
        assert_eq!(
            record_pump_failure(&slot, VoicePortError::Stopped),
            Error::Pump
        );
        assert_eq!(slot.get(), Some(&first));
    }

    #[tokio::test]
    async fn muted_hold_expires_at_the_duplex_deadline_after_clean_retirement() {
        let gate = Arc::new(PairGate::default());
        let deadline = Instant::now() + Duration::from_secs(90);
        let worker_bound = deadline + Duration::from_secs(20);
        let (_port, pump) = voice_port(gate.clone(), deadline).unwrap();
        let hold = VoiceHold {
            deadline: owner_deadline(deadline, worker_bound.into()).unwrap(),
            handoff: pump.handoff(),
        };
        gate.revoke();
        assert!(gate.revoked_and_idle());

        let boundary = tokio::time::Instant::from_std(deadline);
        let now = Cell::new(boundary - Duration::from_nanos(1));
        let mut wait = std::pin::pin!(hold.wait_until(|expiry| {
            assert_eq!(expiry, boundary);
            let now = &now;
            poll_fn(move |_| {
                if now.get() >= expiry {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
        }));
        let cx = &mut Context::from_waker(Waker::noop());
        assert_eq!(wait.as_mut().poll(cx), Poll::Pending);
        now.set(boundary);
        assert_eq!(wait.as_mut().poll(cx), Poll::Ready(()));
    }

    #[tokio::test]
    async fn direct_voice_cancellation_ends_the_muted_hold() {
        let gate = Arc::new(PairGate::default());
        let deadline = Instant::now() + Duration::from_secs(90);
        let (port, pump) = voice_port(gate.clone(), deadline).unwrap();
        let hold = VoiceHold {
            deadline,
            handoff: pump.handoff(),
        };
        gate.revoke();
        let mut wait = std::pin::pin!(hold.wait());
        let cx = &mut Context::from_waker(Waker::noop());
        assert_eq!(wait.as_mut().poll(cx), Poll::Pending);
        port.cancel();
        assert_eq!(wait.as_mut().poll(cx), Poll::Ready(()));
    }
}

#[cfg(test)]
pub(crate) use caller_tests::test_voice_caller;

#[cfg(test)]
mod caller_tests {
    use super::*;
    use std::{fmt::Debug, sync::mpsc as thread_channel, thread};
    use tokio::sync::oneshot::error::TryRecvError;

    struct Peer {
        identity: Ends<Proof, Proof>,
        policy: Ends<Proof, Proof>,
        start: Ends<(), ()>,
        release: Ends<(), ()>,
        done: oneshot::Sender<(usize, ReceiverReport)>,
        gate: Arc<PairGate>,
        _pump: VoicePump,
    }

    fn pair() -> (VoiceCaller, Peer) {
        pair_with_deadline(Instant::now() + Duration::from_secs(90))
    }

    pub(crate) fn test_voice_caller() -> VoiceCaller {
        pair().0
    }

    fn pair_with_deadline(deadline: Instant) -> (VoiceCaller, Peer) {
        let gate = Arc::new(PairGate::default());
        let (port, pump) = voice_port(gate.clone(), deadline).unwrap();
        let (identity, peer_identity) = link();
        let (policy, peer_policy) = link();
        let (start, peer_start) = link();
        let (release, peer_release) = link();
        let (done, report) = oneshot::channel();
        (
            VoiceCaller {
                port,
                identity,
                policy,
                start,
                release,
                done: Mutex::new(Some(report)),
                pump_failure: Arc::new(OnceLock::new()),
                deadline,
            },
            Peer {
                identity: peer_identity,
                policy: peer_policy,
                start: peer_start,
                release: peer_release,
                done,
                gate,
                _pump: pump,
            },
        )
    }

    fn assert_reply_order<T: Copy + Debug + PartialEq>(
        ends: Ends<T, T>,
        notice: T,
        reply: T,
        observe: impl Fn() -> Option<T>,
        respond: impl Fn(T) -> bool,
    ) {
        let Ends { send, mut receive } = ends;
        assert!(!respond(reply));
        send.send(notice).unwrap();
        assert!(!respond(reply));
        assert!(matches!(receive.try_recv(), Err(TryRecvError::Empty)));

        assert_eq!(observe(), Some(notice));
        assert!(respond(reply));
        assert!(!respond(reply));
        assert_eq!(receive.try_recv().ok(), Some(reply));
        assert_eq!(observe(), None);
        assert!(!respond(reply));
    }

    #[test]
    fn each_reply_requires_its_own_notice_and_can_only_be_sent_once() {
        let (caller, peer) = pair();
        assert_reply_order(
            peer.identity,
            [1; 32],
            [2; 32],
            || caller.proof(),
            |proof| caller.bind(proof),
        );
        assert_reply_order(
            peer.policy,
            [3; 32],
            [4; 32],
            || caller.policy(),
            |proof| caller.agree(proof),
        );
        assert_reply_order(
            peer.start,
            (),
            (),
            || caller.ready().then_some(()),
            |()| caller.authorize(),
        );
        assert_reply_order(
            peer.release,
            (),
            (),
            || caller.released().then_some(()),
            |()| caller.restore_mute(),
        );
    }

    #[test]
    fn closed_notice_or_reply_channel_rejects_replies() {
        let (caller, peer) = pair();
        let Ends { send, mut receive } = peer.start;
        drop(send);

        assert!(!caller.ready());
        assert!(!caller.authorize());
        assert!(matches!(receive.try_recv(), Err(TryRecvError::Closed)));

        drop(peer.release.receive);
        peer.release.send.send(()).unwrap();
        assert!(caller.released());
        assert!(!caller.restore_mute());
        assert!(!caller.restore_mute());
    }

    #[test]
    fn authorize_waker_can_stop_the_caller_synchronously() {
        use std::{
            future::Future,
            pin::Pin,
            task::{Context, Wake, Waker},
        };

        struct StopOnWake(Arc<VoiceCaller>);

        impl Wake for StopOnWake {
            fn wake(self: Arc<Self>) {
                self.0.cancel();
            }
        }

        // Keep all port owners on the worker. Even dropping the pump can
        // acquire the publication lock if Stop deadlocks during a wake.
        let (finished, outcome) = thread_channel::channel();
        let worker = thread::spawn(move || {
            let (caller, peer) = pair();
            let caller = Arc::new(caller);
            let Ends { send, mut receive } = peer.start;
            send.send(()).unwrap();
            assert!(caller.ready());

            let waker = Waker::from(Arc::new(StopOnWake(caller.clone())));
            let mut cx = Context::from_waker(&waker);
            assert!(Pin::new(&mut receive).poll(&mut cx).is_pending());

            assert!(!caller.authorize());
            assert!(caller.port().handoff().abort_signal().is_aborted());
            drop((receive, waker, caller, peer._pump));
            let _ = finished.send(());
        });
        outcome
            .recv_timeout(Duration::from_secs(5))
            .expect("reentrant Stop or its cleanup blocked");
        worker.join().unwrap();
    }

    #[test]
    fn owner_bound_cannot_shorten_or_extend_the_duplex_deadline() {
        let deadline = Instant::now() + Duration::from_secs(90);
        let offset = Duration::from_nanos(1);
        assert_eq!(
            owner_deadline(deadline, (deadline - offset).into()),
            Err(Error::Deadline)
        );
        for bound in [deadline, deadline + offset] {
            assert_eq!(owner_deadline(deadline, bound.into()), Ok(deadline));
        }
    }

    #[tokio::test]
    async fn port_cancel_aborts_pending_waits_after_normal_gate_revocation() {
        use std::{
            future::Future,
            pin::pin,
            task::{Context, Poll, Waker},
        };

        let (caller, peer) = pair();
        peer.gate.revoke();
        let Pending { notice, .. } = caller.identity.pending.lock().unwrap().take().unwrap();
        let report = caller.done.lock().unwrap().take().unwrap();
        let mut notice = pin!(caller.owner_value(notice));
        let mut report = pin!(caller.owner_value(report));
        let mut cx = Context::from_waker(Waker::noop());

        // Keep both publishers open so neither wait can finish through channel closure.
        assert!(notice.as_mut().poll(&mut cx).is_pending());
        assert!(report.as_mut().poll(&mut cx).is_pending());
        caller.port().cancel();
        assert_eq!(notice.as_mut().poll(&mut cx), Poll::Ready(None));
        assert_eq!(report.as_mut().poll(&mut cx), Poll::Ready(None));
    }

    #[test]
    fn either_stop_entry_rejects_an_observed_reply_and_a_buffered_notice() {
        let stop_actions: [fn(&VoiceCaller); 2] =
            [VoiceCaller::cancel, |caller| caller.port().cancel()];
        for stop in stop_actions {
            let (caller, mut peer) = pair();
            peer.identity.send.send([1; 32]).unwrap();
            assert_eq!(caller.proof(), Some([1; 32]));
            peer.policy.send.send([2; 32]).unwrap();

            stop(&caller);

            assert!(!caller.bind([3; 32]));
            assert!(peer.identity.receive.try_recv().is_err());
            assert_eq!(caller.policy(), None);
            assert!(!caller.agree([4; 32]));
            assert!(peer.policy.receive.try_recv().is_err());
        }
    }

    #[test]
    fn port_cancel_rejects_a_buffered_report_after_normal_gate_revocation() {
        for stopped in [false, true] {
            let (caller, peer) = pair();
            peer.gate.revoke();
            let report = ReceiverReport {
                expected: 1,
                matched: 1,
            };
            peer.done.send((1, report)).unwrap();
            if stopped {
                caller.port().cancel();
            }
            assert_eq!(caller.report().is_some(), !stopped);
        }
    }

    #[test]
    fn deadline_releases_waiters_and_refuses_observed_authorization() {
        let deadline = Instant::now() + Duration::from_secs(1);
        let (proof_caller, proof_peer) = pair_with_deadline(deadline);
        let (report_caller, report_peer) = pair_with_deadline(deadline);
        thread::scope(|scope| {
            // Hold the publishers until the waiters return. Drop them before joining on panic.
            let proof = proof_peer.identity.send;
            let late_report = proof_peer.done;
            let done = report_peer.done;
            let late_proof = report_peer.identity.send;
            proof_peer.start.send.send(()).unwrap();
            assert!(proof_caller.ready());

            let (proof_finished, proof_result) = thread_channel::channel();
            let (report_finished, report_result) = thread_channel::channel();
            let proof_caller = &proof_caller;
            let report_caller = &report_caller;
            // Each caller expires on its first wait. Its second wait sees
            // cancellation before taking the receiver.
            scope.spawn(move || {
                let no_proof = proof_caller.proof().is_none();
                let finished_at = Instant::now();
                let no_late_report = proof_caller.report().is_none();
                let _ = proof_finished.send((no_proof, finished_at, no_late_report));
            });
            scope.spawn(move || {
                let no_report = report_caller.report().is_none();
                let finished_at = Instant::now();
                let no_late_proof = report_caller.proof().is_none();
                let _ = report_finished.send((no_report, finished_at, no_late_proof));
            });

            let timeout = Duration::from_secs(5);
            let (no_proof, proof_finished_at, no_late_report) = proof_result
                .recv_timeout(timeout)
                .expect("proof or late report was blocked");
            let (no_report, report_finished_at, no_late_proof) = report_result
                .recv_timeout(timeout)
                .expect("report or late proof was blocked");
            assert!(no_proof && proof_finished_at >= deadline);
            assert!(no_report && report_finished_at >= deadline);
            assert!(proof.is_closed());
            assert!(done.is_closed());
            assert!(no_late_report && !late_report.is_closed());
            assert!(no_late_proof && !late_proof.is_closed());
            assert!(!proof_caller.authorize());
            assert!(!proof_peer.gate.admit());
        });
    }

    #[test]
    fn stop_releases_ready_and_report_while_owner_holds_senders() {
        let (caller, peer) = pair();
        thread::scope(|scope| {
            // Keep the senders in this scope body so a timeout drops them before joining.
            let Ends {
                send: ready,
                receive: mut authorize,
            } = peer.start;
            let done = peer.done;
            let (ready_finished, ready_result) = thread_channel::channel();
            let (report_finished, report_result) = thread_channel::channel();
            let caller = &caller;
            scope.spawn(move || {
                let _ = ready_finished.send(caller.ready());
            });
            scope.spawn(move || {
                let _ = report_finished.send(caller.report().is_none());
            });
            let timeout = Duration::from_secs(5);
            let deadline = Instant::now() + timeout;
            // Wait until both callers have taken their receivers.
            while !caller
                .start
                .pending
                .try_lock()
                .is_ok_and(|slot| slot.is_none())
                || !caller.done.try_lock().is_ok_and(|slot| slot.is_none())
            {
                assert!(Instant::now() < deadline, "callers did not start waiting");
                thread::sleep(Duration::from_millis(1));
            }
            assert!(matches!(
                ready_result.try_recv(),
                Err(thread_channel::TryRecvError::Empty)
            ));
            assert!(matches!(
                report_result.try_recv(),
                Err(thread_channel::TryRecvError::Empty)
            ));

            let (finished, result) = thread_channel::channel();
            scope.spawn(move || {
                let early_reply = caller.authorize();
                caller.cancel();
                let _ = finished.send(early_reply);
            });
            assert!(!result.recv_timeout(timeout).expect("Stop was blocked"));
            assert!(!peer.gate.admit());

            assert!(
                !ready_result
                    .recv_timeout(timeout)
                    .expect("ready was blocked")
            );
            assert!(
                report_result
                    .recv_timeout(timeout)
                    .expect("report was blocked")
            );
            drop((ready, done));
            assert!(!caller.authorize());
            assert!(matches!(authorize.try_recv(), Err(TryRecvError::Closed)));
        });
    }

    #[test]
    fn cancel_rejects_queued_notices_and_an_observed_ready() {
        let (caller, mut peer) = pair();
        peer.start.send.send(()).unwrap();
        assert!(caller.ready());
        peer.identity.send.send([1; 32]).unwrap();
        peer.release.send.send(()).unwrap();

        caller.cancel();

        assert!(!caller.authorize());
        assert!(caller.proof().is_none());
        assert!(!caller.bind([2; 32]));
        assert!(!caller.released());
        assert!(!caller.restore_mute());
        assert!(matches!(
            peer.start.receive.try_recv(),
            Err(TryRecvError::Empty)
        ));
        assert!(matches!(
            peer.release.receive.try_recv(),
            Err(TryRecvError::Empty)
        ));
        assert!(!peer.gate.admit());
    }
}
