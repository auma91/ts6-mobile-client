//! One local participant in a two-process synthetic speech check.
use super::{
    PairGate, SpeechSessionError as Error, VoicePort, VoicePump, VoiceSignals, prepare::Pair,
    voice_port,
};
use crate::{admitted::chat::bind_pair, connection::Mute, lab_policy::Placement, text::PairSide};
use std::{
    num::{NonZeroU16, NonZeroU64},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    runtime::Builder,
    sync::oneshot,
    time::{sleep, sleep_until},
};
use ts6_codec_probe::track::{Receiver, ReceiverReport, Track};
use tsclient_rs::AbortSignal;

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
    deadline: Instant,
}

pub struct VoiceOwner {
    cancel: AbortSignal,
    gate: Arc<PairGate>,
    identity: Ends<Proof, Proof>,
    policy: Ends<Proof, Proof>,
    release: Ends<(), ()>,
    signals: VoiceSignals,
    pump: VoicePump,
    outgoing: Track,
    reference: Receiver,
    done: oneshot::Sender<(usize, ReceiverReport)>,
    deadline: Instant,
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
    let cancel = port.abort_signal().clone();
    Some((
        VoiceCaller {
            port,
            identity,
            policy,
            start,
            release,
            done: Mutex::new(Some(report)),
            deadline,
        },
        VoiceOwner {
            cancel,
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
            deadline,
        },
    ))
}

impl VoiceCaller {
    pub fn cancel(&self) {
        self.port.cancel();
    }

    // Check at the point where a notice, reply, or report takes effect.
    fn is_current(&self) -> bool {
        if Instant::now() < self.deadline {
            return !self.port.abort_signal().is_aborted();
        }
        self.cancel();
        false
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
    pub fn released(&self) -> bool {
        self.observe(&self.release).is_some()
    }
    pub fn restore_mute(&self) -> bool {
        self.send(&self.release, ())
    }
    pub fn report(&self) -> Option<(usize, ReceiverReport)> {
        if self.port.abort_signal().is_aborted() {
            return None;
        }
        let report = self.done.lock().ok()?.take()?;
        let value = self.wait_for_owner(report);
        if !self.is_current() {
            return None;
        }
        value
    }

    fn observe<T, U>(&self, link: &Link<T, U>) -> Option<T> {
        if self.port.abort_signal().is_aborted() {
            return None;
        }
        let Pending { notice, reply } = link.pending.lock().ok()?.take()?;
        let value = self.wait_for_owner(notice);

        let mut slot = link.reply.lock().ok()?;
        if !self.is_current() {
            return None;
        }
        let value = value?;
        *slot = Some(reply);
        Some(value)
    }

    fn wait_for_owner<T>(&self, rx: oneshot::Receiver<T>) -> Option<T> {
        let runtime = Builder::new_current_thread().enable_time().build().ok()?;
        runtime.block_on(self.owner_value(rx))
    }

    async fn owner_value<T>(&self, rx: oneshot::Receiver<T>) -> Option<T> {
        tokio::select! {
            biased;
            _ = self.port.abort_signal().wait_for_abort() => None,
            () = sleep_until(self.deadline.into()) => None,
            value = rx => value.ok(),
        }
    }

    fn send<T, U>(&self, link: &Link<T, U>, value: U) -> bool {
        let Ok(mut slot) = link.reply.lock() else {
            return false;
        };
        self.is_current() && slot.take().is_some_and(|tx| tx.send(value).is_ok())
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
        let deadline = owner_deadline(self.deadline, bound)?;
        let binding = bind_pair(
            placement,
            deadline.into(),
            &self.cancel,
            self.identity.send,
            self.identity.receive,
        )
        .await
        .map_err(|_| Error::Scope)?;
        if placement.client().view_revision() != binding.revision {
            return Err(Error::Scope);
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
        let policy = rendezvous(self.policy, fingerprint, &self.cancel);
        let released = rendezvous(self.release, (), &self.cancel);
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
                        .map_err(|_| Error::Pump)
                },
                released,
            )
            .await?;
        sleep(Duration::from_millis(350)).await;
        if !self.gate.revoked_and_idle()
            || self.cancel.is_aborted()
            || !placement.current_muted_loopback()
        {
            return Err(Error::Scope);
        }
        if Instant::now() >= deadline {
            return Err(Error::Deadline);
        }
        self.done.send((sent, report)).map_err(|_| Error::Scope)
    }
}

fn owner_deadline(deadline: Instant, bound: tokio::time::Instant) -> Result<Instant, Error> {
    // The caller and PCM port already use this absolute deadline.
    (deadline <= bound.into_std())
        .then_some(deadline)
        .ok_or(Error::Deadline)
}

async fn rendezvous<T>(ends: Ends<T, T>, value: T, cancel: &AbortSignal) -> Result<T, Error> {
    if cancel.is_aborted() {
        return Err(Error::Scope);
    }
    ends.send.send(value).map_err(|_| Error::Scope)?;
    tokio::select! {
        biased;
        _ = cancel.wait_for_abort() => Err(Error::Scope),
        reply = ends.receive => reply.map_err(|_| Error::Scope),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Debug;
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
}
