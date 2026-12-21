//! One local participant in a two-process synthetic speech check.
use super::{
    PairGate, SpeechSessionError as Error, VoicePort, VoicePump, VoiceSignals, prepare::Pair,
    voice_port,
};
use crate::{admitted::chat::bind_pair, connection::Mute, lab_policy::Placement, text::PairSide};
use std::{
    num::{NonZeroU16, NonZeroU64},
    sync::{Arc, Mutex, PoisonError},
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

impl<T, U> Link<T, U> {
    fn send(&self, value: U) -> bool {
        self.reply
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            .is_some_and(|tx| tx.send(value).is_ok())
    }
}

pub struct VoiceCaller {
    cancel: AbortSignal,
    port: VoicePort,
    identity: Link<Proof, Proof>,
    policy: Link<Proof, Proof>,
    start: Link<(), ()>,
    release: Link<(), ()>,
    done: Mutex<Option<oneshot::Receiver<(usize, ReceiverReport)>>>,
    control: Mutex<()>,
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
    let cancel = AbortSignal::new();
    Some((
        VoiceCaller {
            cancel: cancel.clone(),
            port,
            identity,
            policy,
            start,
            release,
            done: Mutex::new(Some(report)),
            control: Mutex::new(()),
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
        let _control = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        self.revoke();
    }

    fn revoke(&self) {
        self.port.cancel();
        self.cancel.abort();
    }

    // Check under control at the point where a notice, reply, or report takes effect.
    fn is_current(&self) -> bool {
        if Instant::now() < self.deadline {
            return !self.cancel.is_aborted();
        }
        self.revoke();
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
        if self.cancel.is_aborted() {
            return None;
        }
        let report = self.done.lock().ok()?.take()?;
        let value = self.wait_for_owner(report);
        let _control = self.control.lock().ok()?;
        if !self.is_current() {
            return None;
        }
        value
    }

    fn observe<T, U>(&self, link: &Link<T, U>) -> Option<T> {
        if self.cancel.is_aborted() {
            return None;
        }
        let Pending { notice, reply } = link.pending.lock().ok()?.take()?;
        let value = self.wait_for_owner(notice);

        // Publish the reply sender only after receiving the notice and while Stop is excluded.
        let _control = self.control.lock().ok()?;
        if !self.is_current() {
            return None;
        }
        let value = value?;
        *link.reply.lock().ok()? = Some(reply);
        Some(value)
    }

    fn wait_for_owner<T>(&self, rx: oneshot::Receiver<T>) -> Option<T> {
        let runtime = Builder::new_current_thread().enable_time().build().ok()?;
        runtime.block_on(async {
            tokio::select! {
                biased;
                _ = self.cancel.wait_for_abort() => None,
                () = sleep_until(self.deadline.into()) => None,
                value = rx => value.ok(),
            }
        })
    }

    fn send<T, U>(&self, link: &Link<T, U>, value: U) -> bool {
        // Serialize replies with cancellation. Owner waits never hold this lock.
        let Ok(_control) = self.control.lock() else {
            return false;
        };
        self.is_current() && link.send(value)
    }
}

impl Drop for VoiceCaller {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl VoiceOwner {
    pub async fn run(
        self,
        placement: &Placement<'_>,
        handle: NonZeroU64,
        mute: &Mute,
        deadline: tokio::time::Instant,
    ) -> Result<(), Error> {
        let deadline = self.deadline.min(deadline.into_std());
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
                cancel: AbortSignal::new(),
                port,
                identity,
                policy,
                start,
                release,
                done: Mutex::new(Some(report)),
                control: Mutex::new(()),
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
    fn deadline_releases_waiters_and_refuses_observed_authorization() {
        let deadline = Instant::now() + Duration::from_secs(1);
        let (caller, peer) = pair_with_deadline(deadline);
        thread::scope(|scope| {
            // Hold both publishers until the waiters return, and drop them before joining on panic.
            let proof = peer.identity.send;
            let done = peer.done;
            peer.start.send.send(()).unwrap();
            assert!(caller.ready());

            let (proof_finished, proof_result) = thread_channel::channel();
            let (report_finished, report_result) = thread_channel::channel();
            let caller = &caller;
            scope.spawn(move || {
                let _ = proof_finished.send((caller.proof().is_none(), Instant::now()));
            });
            scope.spawn(move || {
                let _ = report_finished.send((caller.report().is_none(), Instant::now()));
            });

            let timeout = Duration::from_secs(5);
            let (no_proof, proof_finished_at) = proof_result
                .recv_timeout(timeout)
                .expect("proof was blocked");
            let (no_report, report_finished_at) = report_result
                .recv_timeout(timeout)
                .expect("report was blocked");
            assert!(no_proof && proof_finished_at >= deadline);
            assert!(no_report && report_finished_at >= deadline);
            assert!(proof.is_closed());
            assert!(done.is_closed());
            assert!(!caller.authorize());
            assert!(!peer.gate.admit());
        });
    }
}
