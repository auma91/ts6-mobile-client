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
