//! One-use worker control for the private paired lab.

use super::{ChatError, ChatPair};
use crate::{
    admitted::{MutedSnapshot, number},
    lab_policy::Placement,
    text::{
        Member, PairSide, Stop,
        pair::{CHALLENGE, REPLY},
    },
};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{future::Future, num::NonZeroU64, pin::pin, sync::Mutex, time::Duration};
use tokio::{
    runtime::Builder,
    sync::oneshot,
    time::{Instant, sleep, sleep_until},
};
use tsclient_rs::{AbortSignal, ClientType};
use zeroize::{Zeroize, Zeroizing};

const VIEW_CHECK: Duration = Duration::from_millis(50);

// The trusted harness relays a digest from the other disposable client over
// a private channel. No raw UID or slot crosses the application boundary.
type Proof = [u8; 32];

struct PrivateChatIdentity {
    uid: Zeroizing<String>,
    slot: i32,
}

impl PrivateChatIdentity {
    fn member(&self) -> Member<'_> {
        Member {
            slot: self.slot,
            uid: &self.uid,
        }
    }
}

impl Member<'_> {
    pub(super) fn proof(&self) -> Proof {
        Sha256::new()
            .chain_update(b"paired-native-chat-v1\0")
            .chain_update(self.slot.to_be_bytes())
            .chain_update(self.uid.as_bytes())
            .finalize()
            .into()
    }

    pub(super) fn valid(&self) -> bool {
        (1..=i32::from(u16::MAX)).contains(&self.slot)
            && !self.uid.is_empty()
            && self.uid.len() <= 128
            && self.uid.bytes().all(|byte| byte.is_ascii_graphic())
    }
}

#[cfg_attr(feature = "paired-ffi", derive(uniffi::Record))]
pub struct ChatReady {
    pub snapshot: MutedSnapshot,
    pub peer: i64,
}

pub struct ChatReception {
    pub peer: i64,
    pub received_text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatControlError {
    Stopped,
    Deadline,
    Closed,
    OutOfOrder,
    InvalidPeer,
    InvalidMessage,
    Scope,
    Pair(ChatError),
}

struct SendRequest {
    expected: &'static str,
    grant: oneshot::Sender<()>,
    deadline: Instant,
}

type ReadyNotice = (ChatReady, SendRequest);
type Outcome = Result<ChatReception, ChatControlError>;

/// Single consumer. Blocking waits are for a thread outside the UI and Tokio.
/// Stop stays available while the consumer waits.
pub struct ChatCaller {
    cancel: AbortSignal,
    // The owner also aborts on normal completion. Only explicit Stop hides success.
    stop_requested: AtomicBool,
    identity: Mutex<Option<oneshot::Receiver<Proof>>>,
    peer: Mutex<Option<oneshot::Sender<Proof>>>,
    ready: Mutex<Option<oneshot::Receiver<ReadyNotice>>>,
    request: Mutex<Option<SendRequest>>,
    outcome: Mutex<Option<oneshot::Receiver<Outcome>>>,
}

pub struct ChatOwner {
    cancel: AbortSignal,
    handshake: Handshake,
    outcome: oneshot::Sender<Outcome>,
}

struct Handshake {
    identity: oneshot::Sender<Proof>,
    peer: oneshot::Receiver<Proof>,
    ready: oneshot::Sender<ReadyNotice>,
}

pub fn chat_control() -> (ChatCaller, ChatOwner) {
    let cancel = AbortSignal::new();
    let (identity, caller_identity) = oneshot::channel();
    let (caller_peer, peer) = oneshot::channel();
    let (ready, caller_ready) = oneshot::channel();
    let (outcome, caller_outcome) = oneshot::channel();
    (
        ChatCaller {
            cancel: cancel.clone(),
            stop_requested: AtomicBool::new(false),
            identity: Mutex::new(Some(caller_identity)),
            peer: Mutex::new(Some(caller_peer)),
            ready: Mutex::new(Some(caller_ready)),
            request: Mutex::new(None),
            outcome: Mutex::new(Some(caller_outcome)),
        },
        ChatOwner {
            cancel,
            handshake: Handshake {
                identity,
                peer,
                ready,
            },
            outcome,
        },
    )
}

impl ChatCaller {
    pub fn await_pair_proof(&self) -> Result<Proof, ChatControlError> {
        self.wait_for_notice(&self.identity)
    }

    pub fn supply_peer(&self, peer: Proof) -> Result<(), ChatControlError> {
        self.check_running()?;
        let sender = take(&self.peer)?;
        sender.send(peer).map_err(|_| ChatControlError::Closed)
    }

    pub fn await_ready(&self) -> Result<ChatReady, ChatControlError> {
        let (ready, request) = self.wait_for_notice(&self.ready)?;
        let mut pending = self.request.lock().map_err(|_| ChatControlError::Closed)?;
        if self.stop_requested.load(Ordering::Acquire) {
            return Err(ChatControlError::Stopped);
        }
        if Instant::now() >= request.deadline {
            // A woken task may check the grant synchronously.
            drop(pending);
            self.cancel.abort();
            return Err(ChatControlError::Deadline);
        }
        self.check_running()?;
        if request.grant.is_closed() {
            return Err(ChatControlError::Closed);
        }
        *pending = Some(request);
        Ok(ready)
    }

    /// Recheck after the peer barrier, before publishing the saved view.
    /// This does not consume the request or authorize a send.
    pub fn grant_is_current(&self) -> bool {
        let Ok(request) = self.request.lock() else {
            return false;
        };
        request.as_ref().is_some_and(|request| {
            Instant::now() < request.deadline
                && !request.grant.is_closed()
                && !self.stop_requested.load(Ordering::Acquire)
                && !self.cancel.is_aborted()
        })
    }

    /// The harness releases this only after both endpoints report readiness.
    pub fn request_send(&self, text: &str) -> Result<(), ChatControlError> {
        self.check_running()?;
        let request = take(&self.request)?;
        running(&self.cancel, request.deadline)?;
        if text != request.expected {
            self.request_stop();
            return Err(ChatControlError::InvalidMessage);
        }
        request.grant.send(()).map_err(|_| ChatControlError::Closed)
    }

    /// Wait for the worker's result, including any native retirement failure.
    /// A caller stop suppresses a queued success.
    pub fn await_outcome(&self) -> Result<ChatReception, ChatControlError> {
        let reception = receive(&self.outcome)??;
        // The worker also aborts the shared signal on normal completion.
        if self.stop_requested.load(Ordering::Acquire) {
            return Err(ChatControlError::Stopped);
        }
        Ok(reception)
    }

    pub fn request_stop(&self) {
        self.stop_requested.store(true, Ordering::Release);
        self.cancel.abort();
    }

    fn wait_for_notice<T>(
        &self,
        slot: &Mutex<Option<oneshot::Receiver<T>>>,
    ) -> Result<T, ChatControlError> {
        self.check_running()?;
        let runtime = Builder::new_current_thread()
            .build()
            .map_err(|_| ChatControlError::Closed)?;
        runtime.block_on(self.receive_notice(slot))
    }

    async fn receive_notice<T>(
        &self,
        slot: &Mutex<Option<oneshot::Receiver<T>>>,
    ) -> Result<T, ChatControlError> {
        let receiver = take(slot)?;
        let notice = tokio::select! {
            biased;
            // Keep a publisher close visible when it also aborts the worker.
            result = receiver => result.map_err(|_| ChatControlError::Closed)?,
            _ = self.cancel.wait_for_abort() => return Err(ChatControlError::Stopped),
        };
        self.check_running()?;
        Ok(notice)
    }

    fn check_running(&self) -> Result<(), ChatControlError> {
        if self.cancel.is_aborted() {
            return Err(ChatControlError::Stopped);
        }
        Ok(())
    }
}

impl Drop for ChatCaller {
    fn drop(&mut self) {
        self.request_stop();
    }
}

fn take<T>(slot: &Mutex<Option<T>>) -> Result<T, ChatControlError> {
    slot.lock()
        .map_err(|_| ChatControlError::Closed)?
        .take()
        .ok_or(ChatControlError::OutOfOrder)
}

fn receive<T>(slot: &Mutex<Option<oneshot::Receiver<T>>>) -> Result<T, ChatControlError> {
    take(slot)?
        .blocking_recv()
        .map_err(|_| ChatControlError::Closed)
}

impl ChatOwner {
    /// Drive on the admitted worker through completion. Stop via the shared
    /// signal and keep polling so `ChatPair` can verify native retirement.
    /// The worker remains responsible for SDK disconnect.
    pub async fn run(
        self,
        placement: &Placement<'_>,
        handle: NonZeroU64,
        side: PairSide,
        deadline: Instant,
    ) -> Result<(), ChatControlError> {
        let result = exchange(
            placement,
            handle,
            side,
            deadline,
            &self.cancel,
            self.handshake,
        )
        .await;
        self.cancel.abort();
        let status = result.as_ref().map(|_| ()).map_err(|&err| err);
        let _ = self.outcome.send(result);
        status
    }
}

pub(crate) struct BoundPair {
    local: PrivateChatIdentity,
    peer: PrivateChatIdentity,
    pub(crate) proof: Proof,
    pub(crate) revision: u64,
}

impl BoundPair {
    pub(crate) fn peer(&self) -> Member<'_> {
        self.peer.member()
    }
}

pub(crate) async fn bind_pair(
    placement: &Placement<'_>,
    deadline: Instant,
    cancel: &AbortSignal,
    identity: oneshot::Sender<Proof>,
    peer: oneshot::Receiver<Proof>,
) -> Result<BoundPair, ChatControlError> {
    running(cancel, deadline)?;
    if !placement.current_muted_loopback() {
        return Err(ChatControlError::Scope);
    }
    let client = placement.client();
    let local = PrivateChatIdentity {
        uid: Zeroizing::new(client.uid()),
        slot: client.client_id(),
    };
    if !local.member().valid() || !placement.current_muted_loopback() {
        return Err(ChatControlError::Scope);
    }
    publish_proof(cancel, deadline, identity, || local.member().proof())?;

    // Check Stop and expiry before classifying a closed proof channel.
    let proof = before_binding(cancel, deadline, async { Ok(peer.await) })
        .await?
        .map_err(|_| ChatControlError::Closed)?;
    if proof == local.member().proof() {
        return Err(ChatControlError::InvalidPeer);
    }
    let (peer, revision) = before_binding(cancel, deadline, async {
        loop {
            if !placement.current_muted_loopback() {
                return Err(ChatControlError::Scope);
            }
            let rows = client.clients_in(client.channel_id());
            if rows.len() > 2 {
                return Err(ChatControlError::Scope);
            }
            if let Some(row) = rows.into_iter().find(|row| row.id != local.slot)
                && let Some(uid) = row.uid
            {
                let peer = PrivateChatIdentity {
                    slot: row.id,
                    uid: Zeroizing::new(uid),
                };
                if !peer.member().valid() || peer.uid == local.uid || peer.member().proof() != proof
                {
                    return Err(ChatControlError::InvalidPeer);
                }
                if let Some(revision) = muted_pair(placement, &local, &peer)? {
                    return Ok((peer, revision));
                }
            }
            sleep(VIEW_CHECK).await;
        }
    })
    .await?;
    running(cancel, deadline)?;
    Ok(BoundPair {
        local,
        peer,
        proof,
        revision,
    })
}

async fn exchange(
    placement: &Placement<'_>,
    handle: NonZeroU64,
    side: PairSide,
    deadline: Instant,
    cancel: &AbortSignal,
    Handshake {
        identity,
        peer,
        ready,
    }: Handshake,
) -> Outcome {
    let bound = bind_pair(placement, deadline, cancel, identity, peer).await?;
    let expected = match side {
        PairSide::Android => CHALLENGE,
        PairSide::Windows => REPLY,
    };
    let (local, peer) = (&bound.local, &bound.peer);
    let pair = ChatPair {
        side,
        peer: bound.peer(),
        deadline,
        cancel: cancel.clone(),
    };
    let mut run = pin!(
        pair.run(placement, handle, async move |snapshot, peer_handle| {
            let check_mute = || match muted_pair(placement, local, peer) {
                Ok(Some(_)) => Ok(()),
                _ => Err(Stop::RoomChanged),
            };
            check_mute()?;
            let (grant, approved) = oneshot::channel();
            ready
                .send((
                    ChatReady {
                        snapshot,
                        peer: peer_handle,
                    },
                    SendRequest {
                        expected,
                        grant,
                        deadline,
                    },
                ))
                .map_err(|_| Stop::Cancelled)?;
            approved.await.map_err(|_| Stop::Cancelled)?;
            check_mute()
        })
    );
    let result = tokio::select! {
        biased;
        _ = sleep_until(deadline) => {
            cancel.abort();
            run.await
        }
        result = &mut run => result,
    };
    // A rejected admission drops the ready sender. Its caller may immediately
    // stop both attempts. Preserve the original worker failure across that race.
    let result = result.map_err(ChatControlError::Pair)?;
    running(cancel, deadline)?;
    Ok(ChatReception {
        peer: number(result.peer.0).map_err(|_| ChatControlError::Scope)?,
        received_text: result.received_text,
    })
}

fn publish_proof(
    cancel: &AbortSignal,
    deadline: Instant,
    identity: oneshot::Sender<Proof>,
    proof: impl FnOnce() -> Proof,
) -> Result<(), ChatControlError> {
    running(cancel, deadline)?;
    identity.send(proof()).or_else(|_| {
        // Stop can release the waiting receiver after the running check.
        running(cancel, deadline)?;
        Err(ChatControlError::Closed)
    })
}

fn running(cancel: &AbortSignal, deadline: Instant) -> Result<(), ChatControlError> {
    if Instant::now() >= deadline {
        cancel.abort();
        return Err(ChatControlError::Deadline);
    }
    if cancel.is_aborted() {
        return Err(ChatControlError::Stopped);
    }
    Ok(())
}

async fn before_binding<T>(
    cancel: &AbortSignal,
    deadline: Instant,
    future: impl Future<Output = Result<T, ChatControlError>>,
) -> Result<T, ChatControlError> {
    running(cancel, deadline)?;
    tokio::select! {
        biased;
        _ = sleep_until(deadline) => {
            cancel.abort();
            Err(ChatControlError::Deadline)
        }
        _ = cancel.wait_for_abort() => Err(ChatControlError::Stopped),
        result = future => {
            // Keep a validation failure completed during this poll.
            let value = result?;
            running(cancel, deadline)?;
            Ok(value)
        }
    }
}

fn muted_pair(
    placement: &Placement<'_>,
    local: &PrivateChatIdentity,
    peer: &PrivateChatIdentity,
) -> Result<Option<u64>, ChatControlError> {
    let client = placement.client();
    let revision = client.view_revision();
    if !placement.current_muted_loopback() {
        return Err(ChatControlError::Scope);
    }
    let room = client.channel_id();
    let mut rows = client.clients_in(room);
    let allowed = rows.len() <= 2
        && rows.iter().all(|row| {
            row.channel_id == room
                && row.r#type == i32::from(ClientType::Voice)
                && [local, peer].into_iter().any(|member| {
                    member.slot == row.id
                        && row
                            .uid
                            .as_deref()
                            .is_none_or(|uid| uid == member.uid.as_str())
                })
        });
    let complete = rows.len() == 2
        && [local, peer].into_iter().all(|member| {
            rows.iter().any(|row| {
                row.id == member.slot
                    && row.uid.as_deref() == Some(member.uid.as_str())
                    && row.input_muted == Some(true)
            })
        });
    for uid in rows.iter_mut().filter_map(|row| row.uid.as_mut()) {
        uid.zeroize();
    }
    if !placement.current_muted_loopback() || !allowed {
        return Err(ChatControlError::Scope);
    }
    Ok((complete && client.view_revision() == revision).then_some(revision))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        future::poll_fn,
        sync::{Arc, mpsc},
        task::{Context, Poll, Wake, Waker},
    };

    #[test]
    fn await_ready_rejects_an_expired_buffered_notice() {
        let (caller, owner) = chat_control();
        let (grant, mut approved) = oneshot::channel();
        let ready = ChatReady {
            snapshot: MutedSnapshot {
                rooms: vec![],
                members: vec![],
                local: 1,
                channel: 1,
                muted: true,
            },
            peer: 2,
        };
        // Buffer the notice and leave the worker timer unpolled.
        let request = SendRequest {
            expected: CHALLENGE,
            grant,
            deadline: Instant::now(),
        };
        assert!(owner.handshake.ready.send((ready, request)).is_ok());
        assert!(!owner.cancel.is_aborted());

        assert!(matches!(
            caller.await_ready(),
            Err(ChatControlError::Deadline)
        ));
        assert!(owner.cancel.is_aborted());
        assert!(caller.request.lock().unwrap().is_none());
        assert!(matches!(
            approved.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
    }

    #[test]
    fn peer_barrier_cannot_revive_a_retired_request() {
        let ready = |deadline| {
            let (caller, owner) = chat_control();
            assert!(!caller.grant_is_current());
            let (grant, pending) = oneshot::channel();
            *caller.request.lock().unwrap() = Some(SendRequest {
                expected: CHALLENGE,
                grant,
                deadline,
            });
            (caller, owner, pending)
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let (caller, _owner, mut pending) = ready(deadline);
        assert!(caller.grant_is_current());
        caller.request_send(CHALLENGE).unwrap();
        assert!(pending.try_recv().is_ok());
        assert!(!caller.grant_is_current());

        let (caller, owner, _pending) = ready(deadline);
        owner.cancel.abort();
        assert!(!caller.grant_is_current());
        let (caller, _owner, pending) = ready(deadline);
        drop(pending);
        assert!(!caller.grant_is_current());
        let (caller, _owner, _pending) = ready(Instant::now());
        assert!(!caller.grant_is_current());
        assert_eq!(
            caller.request_send(CHALLENGE),
            Err(ChatControlError::Deadline)
        );
    }

    #[test]
    fn dropping_the_caller_stops_work_before_binding() {
        let (caller, owner) = chat_control();
        drop(caller);
        let deadline = Instant::now() + Duration::from_secs(1);
        let work = poll_fn(|_| -> Poll<Result<(), ChatControlError>> {
            panic!("polled after caller dropped")
        });
        let mut wait = pin!(before_binding(&owner.cancel, deadline, work));
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(
            wait.as_mut().poll(&mut cx),
            Poll::Ready(Err(ChatControlError::Stopped))
        );
    }

    #[tokio::test]
    async fn stop_in_validation_poll_preserves_failure_and_rejects_success() {
        use ChatControlError::{InvalidPeer, Scope, Stopped};

        for (validation, expected) in [
            (Err(InvalidPeer), Err(InvalidPeer)),
            (Err(Scope), Err(Scope)),
            (Ok(()), Err(Stopped)),
        ] {
            let (caller, owner) = chat_control();
            let deadline = Instant::now() + Duration::from_secs(60);
            let result = before_binding(&owner.cancel, deadline, async {
                caller.request_stop();
                validation
            })
            .await;
            assert_eq!(result, expected);
        }
    }

    #[test]
    fn stop_wakes_pending_proof_and_readiness_with_publishers_held() {
        struct NotifyOnWake(mpsc::Sender<()>);

        impl Wake for NotifyOnWake {
            fn wake(self: Arc<Self>) {
                let _ = self.0.send(());
            }
        }

        fn assert_stop_wakes<T>(
            caller: &ChatCaller,
            wait: impl Future<Output = Result<T, ChatControlError>>,
        ) {
            let (notify, notified) = mpsc::channel();
            let waker = Waker::from(Arc::new(NotifyOnWake(notify)));
            let mut cx = Context::from_waker(&waker);
            let mut wait = pin!(wait);
            assert!(wait.as_mut().poll(&mut cx).is_pending());

            caller.request_stop();
            notified
                .recv_timeout(Duration::from_secs(2))
                .expect("Stop did not wake the notice wait");
            assert!(matches!(
                wait.as_mut().poll(&mut cx),
                Poll::Ready(Err(ChatControlError::Stopped))
            ));
        }

        let (caller, owner) = chat_control();
        assert_stop_wakes(&caller, caller.receive_notice(&caller.identity));
        assert!(owner.handshake.identity.is_closed());

        let (caller, owner) = chat_control();
        assert_stop_wakes(&caller, caller.receive_notice(&caller.ready));
        assert!(owner.handshake.ready.is_closed());
    }

    #[test]
    fn proof_publication_distinguishes_stop_from_unexpected_closure() {
        for (stop, expected) in [
            (true, ChatControlError::Stopped),
            (false, ChatControlError::Closed),
        ] {
            let (caller, owner) = chat_control();
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut cx = Context::from_waker(Waker::noop());
            let result = publish_proof(&owner.cancel, deadline, owner.handshake.identity, || {
                // The publisher has passed its running check. The wait drops
                // the receiver before the publisher resumes the send.
                let mut wait = pin!(caller.receive_notice(&caller.identity));
                assert!(wait.as_mut().poll(&mut cx).is_pending());
                if stop {
                    caller.request_stop();
                    assert_eq!(
                        wait.as_mut().poll(&mut cx),
                        Poll::Ready(Err(ChatControlError::Stopped))
                    );
                }
                [1; 32]
            });
            assert_eq!(result, Err(expected));
        }
    }

    #[test]
    fn queued_success_is_hidden_after_stop_but_worker_failure_survives() {
        let teardown = ChatControlError::Pair(ChatError::Admission(crate::native::Error::Teardown));
        for (worker_result, stop, expected) in [
            (Ok(()), false, Ok((7, "synthetic"))),
            (Ok(()), true, Err(ChatControlError::Stopped)),
            (Err(teardown), true, Err(teardown)),
        ] {
            let (caller, owner) = chat_control();
            owner.cancel.abort();
            let outcome = worker_result.map(|()| ChatReception {
                peer: 7,
                received_text: "synthetic".into(),
            });
            assert!(owner.outcome.send(outcome).is_ok());
            if stop {
                caller.request_stop();
            }
            let result = caller.await_outcome();
            let observed = result
                .as_ref()
                .map(|reception| (reception.peer, reception.received_text.as_str()))
                .map_err(|&error| error);
            assert_eq!(observed, expected);
        }
    }

    #[test]
    fn pair_proof_rejects_new_slot_or_reused_slot_with_another_identity() {
        let mut peer = PrivateChatIdentity {
            uid: Zeroizing::new("synthetic".into()),
            slot: 2,
        };
        let expected = peer.member().proof();
        peer.slot = 3;
        assert_ne!(expected, peer.member().proof());
        peer.slot = 2;
        peer.uid.push('X');
        assert_ne!(expected, peer.member().proof());
    }
}
