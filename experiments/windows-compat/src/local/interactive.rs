//! Private paired chat and retained roster on the same SDK owner.

use super::{End, muted_end};
use crate::{
    admitted::{
        chat::{
            ChatControlError, ChatReady, InteractiveChatCaller, InteractiveChatError,
            InteractiveChatPlan, bind_pair, cancel_on_drop, run_interactive_chat,
        },
        updates,
    },
    lab_policy::Placement,
    native,
};
use std::{future::Future, num::NonZeroU64 as Id, sync::Arc};
use tokio::{sync::oneshot, time::Instant};
use tsclient_rs::AbortSignal;

type Proof = [u8; 32];
type Ready = (ChatReady, InteractiveChatCaller);

#[derive(PartialEq, Eq)]
enum ProofStage {
    AwaitingLocal,
    AwaitingPeer,
    Complete,
}

/// One private proof exchange. The parent relays proofs independently of the
/// roster, then uses the returned caller for explicit sends and takes.
pub struct RetainedChat {
    cancel: Arc<AbortSignal>,
    identity: Option<oneshot::Receiver<Proof>>,
    peer: Option<oneshot::Sender<Proof>>,
    proof_stage: ProofStage,
    ready: Option<oneshot::Receiver<Ready>>,
    transferred: bool,
}

impl RetainedChat {
    pub async fn await_pair_proof(&mut self) -> Result<Proof, ChatControlError> {
        let identity = self.identity.take();
        let proof = cancel_on_drop(&self.cancel, self.receive(identity)).await?;
        self.proof_stage = ProofStage::AwaitingPeer;
        Ok(proof)
    }

    /// Supply the peer proof after successfully reading the local proof.
    pub fn supply_peer(&mut self, proof: Proof) -> Result<(), ChatControlError> {
        self.check()?;
        if self.proof_stage != ProofStage::AwaitingPeer {
            return Err(ChatControlError::OutOfOrder);
        }
        self.peer
            .take()
            .ok_or(ChatControlError::OutOfOrder)?
            .send(proof)
            .map_err(|_| ChatControlError::Closed)?;
        self.proof_stage = ProofStage::Complete;
        Ok(())
    }

    /// Wait after both proof steps succeed. Calling early retires chat.
    ///
    /// The retained roster supplies display data. Chat's own member handles
    /// stay inside its Session.
    pub async fn await_ready(mut self) -> Result<InteractiveChatCaller, ChatControlError> {
        self.check()?;
        if self.proof_stage != ProofStage::Complete {
            return Err(ChatControlError::OutOfOrder);
        }
        let ready = self.ready.take();
        let (_, caller) = self.receive(ready).await?;
        self.transferred = true;
        Ok(caller)
    }

    /// Revoke chat only. The retained attempt owns roster Stop and teardown.
    pub fn request_stop(&self) {
        self.cancel.abort();
    }

    /// Clone before waiting to keep chat-only Stop available independently.
    pub fn stop_signal(&self) -> Arc<AbortSignal> {
        Arc::clone(&self.cancel)
    }

    fn check(&self) -> Result<(), ChatControlError> {
        if self.cancel.is_aborted() {
            return Err(ChatControlError::Stopped);
        }
        Ok(())
    }

    async fn receive<T>(&self, reply: Option<oneshot::Receiver<T>>) -> Result<T, ChatControlError> {
        self.check()?;
        let reply = reply.ok_or(ChatControlError::OutOfOrder)?;
        tokio::select! {
            biased;
            _ = self.cancel.wait_for_abort() => Err(ChatControlError::Stopped),
            value = reply => {
                self.check()?;
                value.map_err(|_| ChatControlError::Closed)
            }
        }
    }
}

impl Drop for RetainedChat {
    fn drop(&mut self) {
        if !self.transferred {
            self.request_stop();
        }
    }
}

pub(super) struct Owner {
    roster: updates::Owner,
    feed_stop: updates::Stop,
    chat: Setup,
}

struct Setup {
    cancel: Arc<AbortSignal>,
    identity: oneshot::Sender<Proof>,
    peer: oneshot::Receiver<Proof>,
    ready: oneshot::Sender<Ready>,
}

pub(super) fn channel(roster: updates::Owner, feed_stop: updates::Stop) -> (RetainedChat, Owner) {
    let cancel = Arc::new(AbortSignal::new());
    let (identity, proof) = oneshot::channel();
    let (approve, peer) = oneshot::channel();
    let (ready, caller) = oneshot::channel();
    let chat = RetainedChat {
        cancel: Arc::clone(&cancel),
        identity: Some(proof),
        peer: Some(approve),
        proof_stage: ProofStage::AwaitingLocal,
        ready: Some(caller),
        transferred: false,
    };
    let owner = Owner {
        roster,
        feed_stop,
        chat: Setup {
            cancel,
            identity,
            peer,
            ready,
        },
    };
    (chat, owner)
}

impl Owner {
    pub(super) async fn run(
        self,
        placement: &Placement<'_>,
        handle: Id,
        admission_revision: u64,
        deadline: Instant,
        mut stop: oneshot::Receiver<()>,
    ) -> End {
        let Self {
            roster,
            feed_stop,
            chat,
        } = self;
        let cancel = Arc::clone(&chat.cancel);
        let verified = roster.observe();
        let roster = async move {
            let feed = roster.run(placement, handle, admission_revision, deadline);
            tokio::pin!(feed);
            let result = tokio::select! {
                biased;
                _ = &mut stop => {
                    feed_stop.request();
                    feed.await
                }
                result = &mut feed => result,
            };
            muted_end(result)
        };
        drive_both(
            roster,
            chat.run(placement, handle, deadline, verified),
            &cancel,
        )
        .await
    }
}

impl Setup {
    async fn run(
        self,
        placement: &Placement<'_>,
        handle: Id,
        deadline: Instant,
        mut verified: updates::Observer,
    ) -> Result<(), InteractiveChatError> {
        let Self {
            cancel,
            identity,
            peer,
            ready,
        } = self;
        let Ok(pair) = bind_pair(placement, deadline, &cancel, identity, peer).await else {
            return Ok(());
        };
        let revision = pair.revision;
        // The handshake may see the peer before the feed projects that SDK
        // revision. Never open on a revision the feed skipped or rejected.
        let exact = tokio::select! {
            biased;
            _ = cancel.wait_for_abort() => false,
            result = verified.wait_for_revision(revision, deadline) => result.is_ok(),
        };
        if !exact || placement.client().view_revision() != revision {
            return Ok(());
        }
        let run = run_interactive_chat(
            placement,
            handle,
            InteractiveChatPlan {
                peer: pair.peer(),
                peer_proof: pair.proof,
                revision,
                deadline,
            },
            Arc::clone(&cancel),
            ready,
        );
        tokio::pin!(run);
        tokio::select! {
            biased;
            () = verified.wait_for_loss(revision, deadline) => {
                cancel.abort();
                run.await
            }
            result = &mut run => result,
        }
    }
}

async fn drive_both(
    roster: impl Future<Output = End>,
    chat: impl Future<Output = Result<(), InteractiveChatError>>,
    cancel: &AbortSignal,
) -> End {
    let (end, result) = tokio::join!(
        biased;
        async {
            let end = roster.await;
            cancel.abort();
            end
        },
        async {
            let result = chat.await;
            cancel.abort();
            result
        },
    );
    match result {
        Err(InteractiveChatError::Admission(native::Error::Teardown)) => End::UnverifiedRelease,
        _ => end,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Stop;
    use std::{
        future::ready,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    #[tokio::test]
    async fn roster_end_cancels_chat_and_waits_for_its_retirement() {
        let cancel = AbortSignal::new();
        let (release, retired) = oneshot::channel();
        let chat = async {
            cancel.wait_for_abort().await;
            retired.await.unwrap();
            Err(InteractiveChatError::Admission(native::Error::Teardown))
        };
        let mut run = pin!(drive_both(ready(End::Stopped), chat, &cancel));
        tokio::select! {
            biased;
            _ = &mut run => panic!("finished before chat retirement"),
            () = ready(()) => {}
        }
        assert!(cancel.is_aborted());
        release.send(()).unwrap();
        assert_eq!(run.await, End::UnverifiedRelease);
    }

    #[tokio::test]
    async fn chat_scope_loss_leaves_the_roster_running_until_stop() {
        let cancel = AbortSignal::new();
        let (stop, stopped) = oneshot::channel();
        let roster = async {
            stopped.await.unwrap();
            End::Stopped
        };
        let chat = ready(Err(InteractiveChatError::Stopped(Stop::RoomChanged)));
        let mut run = pin!(drive_both(roster, chat, &cancel));
        tokio::select! {
            biased;
            _ = &mut run => panic!("chat retired the roster"),
            () = ready(()) => {}
        }
        assert!(cancel.is_aborted());
        stop.send(()).unwrap();
        assert_eq!(run.await, End::Stopped);
    }

    #[tokio::test]
    async fn abandoning_the_proof_caller_revokes_chat_without_roster_stop() {
        let (mut reader, roster) = updates::channel();
        let (chat, _owner) = channel(roster, reader.stop_handle());
        let cancel = chat.stop_signal();
        drop(chat);
        assert!(cancel.is_aborted());
        tokio::select! {
            biased;
            _ = reader.next() => panic!("chat retired the roster"),
            () = ready(()) => {}
        }
    }

    #[tokio::test]
    async fn readiness_rejects_an_incomplete_proof_exchange_immediately() {
        let mut cx = Context::from_waker(Waker::noop());
        for abandon_read in [false, true] {
            let (mut reader, roster) = updates::channel();
            let (mut chat, owner) = channel(roster, reader.stop_handle());
            let cancel = chat.stop_signal();
            if abandon_read {
                {
                    let mut proof = pin!(chat.await_pair_proof());
                    assert!(proof.as_mut().poll(&mut cx).is_pending());
                    owner.chat.identity.send([1; 32]).unwrap();
                }
                assert!(cancel.is_aborted());
                assert!(pin!(reader.next()).as_mut().poll(&mut cx).is_pending());
                continue;
            }
            owner.chat.identity.send([1; 32]).unwrap();
            assert_eq!(chat.await_pair_proof().await, Ok([1; 32]));

            let mut wait = pin!(chat.await_ready());
            assert!(matches!(
                wait.as_mut().poll(&mut cx),
                Poll::Ready(Err(ChatControlError::OutOfOrder))
            ));
            assert!(cancel.is_aborted());
            assert!(owner.chat.ready.is_closed());
            assert!(pin!(reader.next()).as_mut().poll(&mut cx).is_pending());
        }
    }

    #[tokio::test]
    async fn proof_is_read_and_supplied_only_once() {
        let (reader, roster) = updates::channel();
        let (mut chat, owner) = channel(roster, reader.stop_handle());
        let Setup {
            identity, mut peer, ..
        } = owner.chat;
        assert_eq!(chat.supply_peer([2; 32]), Err(ChatControlError::OutOfOrder));
        identity.send([1; 32]).unwrap();
        assert_eq!(chat.await_pair_proof().await, Ok([1; 32]));
        assert_eq!(
            chat.await_pair_proof().await,
            Err(ChatControlError::OutOfOrder)
        );
        assert_eq!(chat.supply_peer([2; 32]), Ok(()));
        assert_eq!(chat.supply_peer([3; 32]), Err(ChatControlError::OutOfOrder));
        assert_eq!(peer.try_recv().unwrap(), [2; 32]);
    }
}
