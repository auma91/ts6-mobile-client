//! Bounded Rust control for one admitted muted pair.

use super::{ChatReady, install_pair, project_pair, room_consent};
use crate::{
    admitted::{MutedSession, Scope},
    lab_policy::Placement,
    native,
    text::{InteractiveChannel, InteractiveChannelPlan, Member, Outbox, SendError, Stop},
};
use std::{cell::Cell, num::NonZeroU64 as Id, sync::Arc};
use tokio::{
    sync::{mpsc, oneshot},
    time::Instant,
};
use ts6_bindings::{ReceiptId, Subscriber};
use ts6_session::{
    chat::MAX_TEXT_BYTES,
    control::Outcome,
    ports::{AudioSource, Clock, Transport},
};
use tsclient_rs::AbortSignal;
use zeroize::Zeroizing;

pub struct InteractiveChatPlan<'a> {
    pub peer: Member<'a>,
    /// The existing paired-lab proof supplied independently by the parent.
    pub peer_proof: [u8; 32],
    pub revision: u64,
    pub deadline: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractiveChatError {
    Admission(native::Error),
    InvalidPeer,
    Stopped(Stop),
    Send(SendError),
    Busy,
    /// The owner closed its queue before accepting this request.
    QueueClosed,
    Closed,
}

impl From<native::Error> for InteractiveChatError {
    fn from(error: native::Error) -> Self {
        Self::Admission(error)
    }
}

impl From<Stop> for InteractiveChatError {
    fn from(stop: Stop) -> Self {
        Self::Stopped(stop)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractiveSendOutcome {
    Accepted,
    Denied,
    Uncertain,
}

type Reply<T> = oneshot::Sender<Result<T, InteractiveChatError>>;

enum Request {
    Send(Zeroizing<String>, Reply<InteractiveSendOutcome>),
    Take(Reply<Option<Zeroizing<String>>>),
}

/// Available only after verification. Each call submits at most one request.
pub struct InteractiveChatCaller {
    requests: mpsc::Sender<Request>,
    cancel: Arc<AbortSignal>,
    deadline: Instant,
    revision: u64,
}

impl InteractiveChatCaller {
    /// Bind presentation to this exact retained roster. Sends and reads still
    /// revalidate membership and permissions on the SDK owner.
    pub fn admission(&self) -> (u64, Instant) {
        (self.revision, self.deadline)
    }

    pub async fn send(
        &mut self,
        text: &str,
    ) -> Result<InteractiveSendOutcome, InteractiveChatError> {
        if text.is_empty() || text.len() > MAX_TEXT_BYTES {
            return Err(InteractiveChatError::Send(SendError::InvalidPayload));
        }
        let outcome = self
            .call(|reply| Request::Send(Zeroizing::new(text.to_owned()), reply))
            .await?;
        // After enqueue, a lost reply cannot establish whether dispatch occurred.
        Ok(match outcome {
            Some(outcome) if running(&self.cancel, self.deadline).is_ok() => outcome,
            _ => InteractiveSendOutcome::Uncertain,
        })
    }

    pub async fn take(&mut self) -> Result<Option<Zeroizing<String>>, InteractiveChatError> {
        let text = self.call(Request::Take).await?;
        running(&self.cancel, self.deadline)?;
        text.ok_or(InteractiveChatError::Closed)
    }

    pub fn request_stop(&self) {
        self.cancel.abort();
    }

    async fn call<T>(
        &mut self,
        request: impl FnOnce(Reply<T>) -> Request,
    ) -> Result<Option<T>, InteractiveChatError> {
        running(&self.cancel, self.deadline)?;
        let (reply, response) = oneshot::channel();
        self.requests
            .try_send(request(reply))
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => InteractiveChatError::Busy,
                mpsc::error::TrySendError::Closed(_) => {
                    self.cancel.abort();
                    InteractiveChatError::QueueClosed
                }
            })?;
        let cancel = &self.cancel;
        cancel_on_drop(cancel, async {
            tokio::select! {
                biased;
                // Preserve an already buffered predispatch error.
                response = response => response.ok().transpose(),
                _ = cancel.wait_for_abort() => Ok(None),
            }
        })
        .await
    }
}

impl Drop for InteractiveChatCaller {
    fn drop(&mut self) {
        self.request_stop();
    }
}

struct CancelOnDrop<'a>(Option<&'a AbortSignal>);

pub(crate) async fn cancel_on_drop<T>(cancel: &AbortSignal, wait: impl Future<Output = T>) -> T {
    let mut abandoned = CancelOnDrop(Some(cancel));
    let result = wait.await;
    abandoned.0 = None;
    result
}

impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(cancel) = self.0 {
            cancel.abort();
        }
    }
}

/// Drive on the original admitted SDK owner. The parent can abort directly
/// via `cancel`, including during setup or an in-flight call. Keep polling
/// through Session retirement, then disconnect through the existing owner.
pub async fn run_interactive_chat(
    placement: &Placement<'_>,
    handle: Id,
    plan: InteractiveChatPlan<'_>,
    cancel: Arc<AbortSignal>,
    ready: oneshot::Sender<(ChatReady, InteractiveChatCaller)>,
) -> Result<(), InteractiveChatError> {
    run_interactive_chat_with_setup(placement, handle, plan, cancel, ready, || {}).await
}

pub(crate) async fn run_interactive_chat_with_setup(
    placement: &Placement<'_>,
    handle: Id,
    plan: InteractiveChatPlan<'_>,
    cancel: Arc<AbortSignal>,
    ready: oneshot::Sender<(ChatReady, InteractiveChatCaller)>,
    finish_setup: impl FnOnce(),
) -> Result<(), InteractiveChatError> {
    running(&cancel, plan.deadline)?;
    if ready.is_closed() {
        return Err(InteractiveChatError::Closed);
    }
    if !matches_proof(plan.peer, plan.peer_proof) {
        return Err(InteractiveChatError::InvalidPeer);
    }
    if !placement.current_muted_loopback() {
        return Err(native::Error::Scope.into());
    }
    let (mut view, peer) = project_pair(placement, handle, plan.peer)?;
    let active = &view.active;
    if active.revision != plan.revision || active.own == plan.peer.slot {
        return Err(Stop::RoomChanged.into());
    }
    let names = std::mem::take(&mut view.names);
    let scope = Scope { active, placement };
    let uid = Zeroizing::new(active.client.uid());
    let outbox = Outbox::default();
    let quit = Cell::new(false);
    let session = scope.open(&quit, Some(&outbox))?;
    let mut finish_setup = Some(finish_setup);
    let result = async {
        let (context, snapshot) = install_pair(&session, &outbox, &view, names, peer)?;
        let mut channel = InteractiveChannel::open(
            placement,
            active,
            &session,
            &outbox,
            InteractiveChannelPlan {
                consent: room_consent(&view, context, &uid, plan.peer),
                roster_sequence: Id::MIN,
                first_chat_sequence: Id::MIN,
                deadline: plan.deadline,
            },
            Arc::clone(&cancel),
        )
        .await?;
        let (requests, pending) = mpsc::channel(1);
        let caller = InteractiveChatCaller {
            requests,
            cancel: Arc::clone(&cancel),
            deadline: plan.deadline,
            revision: plan.revision,
        };
        running(&cancel, plan.deadline)?;
        ready
            .send((ChatReady { snapshot, peer }, caller))
            .map_err(|_| InteractiveChatError::Closed)?;
        if let Some(finish_setup) = finish_setup.take() {
            finish_setup();
        }
        drive(&session, &mut channel, pending, &cancel, plan.deadline).await
    }
    .await;
    // A setup error can precede an asynchronous session retirement.
    if let Some(finish_setup) = finish_setup {
        finish_setup();
    }
    native::retire(session, || quit.get()).await?;
    result
}

async fn drive(
    session: &MutedSession<'_>,
    channel: &mut InteractiveChannel<'_, impl Transport, impl AudioSource, impl Clock>,
    mut pending: mpsc::Receiver<Request>,
    cancel: &AbortSignal,
    deadline: Instant,
) -> Result<(), InteractiveChatError> {
    let mut receipts = session.subscribe().map_err(|_| Stop::Projection)?;
    let context = session.snapshot().context;
    // The first ack follows tree installation at Control sequence 1.
    let mut request = Id::MIN;
    loop {
        let next = tokio::select! {
            biased;
            stop = channel.wait_for_stop() => return Err(stop.into()),
            next = pending.recv() => next.ok_or(InteractiveChatError::Closed)?,
        };
        running(cancel, deadline)?;
        match next {
            Request::Take(reply) => {
                let result = channel.take().and_then(|text| {
                    running(cancel, deadline)?;
                    Ok(text)
                });
                let status = result.as_ref().map(|_| ()).map_err(|&stop| stop);
                reply
                    .send(result.map_err(Into::into))
                    .map_err(|_| InteractiveChatError::Closed)?;
                status?;
            }
            Request::Send(text, reply) => {
                let ack = request
                    .get()
                    .checked_add(1)
                    .and_then(Id::new)
                    .ok_or(Stop::Projection)?;
                let sent = channel
                    .send(request, ack, text.as_str(), || {
                        !reply.is_closed() && running(cancel, deadline).is_ok()
                    })
                    .await;
                finish_send(&mut receipts, ReceiptId { context, request }, reply, sent)?;
                request = ack;
            }
        }
    }
}

fn finish_send(
    receipts: &mut Subscriber<'_, impl Transport, impl AudioSource, impl Clock>,
    expected: ReceiptId,
    reply: Reply<InteractiveSendOutcome>,
    sent: Result<(ReceiptId, Outcome), SendError>,
) -> Result<(), InteractiveChatError> {
    let error = match sent {
        Ok((receipt, outcome @ (Outcome::Accepted | Outcome::Denied))) if receipt == expected => {
            let outcome = if outcome == Outcome::Accepted {
                InteractiveSendOutcome::Accepted
            } else {
                InteractiveSendOutcome::Denied
            };
            let delivered = reply.send(Ok(outcome));
            receipts
                .acknowledge_receipt(receipt)
                .map_err(|_| Stop::Projection)?;
            return delivered.map_err(|_| InteractiveChatError::Closed);
        }
        Err(SendError::Unconfirmed) => InteractiveChatError::Send(SendError::Unconfirmed),
        Err(error) => {
            let error = InteractiveChatError::Send(error);
            let _ = reply.send(Err(error));
            return Err(error);
        }
        Ok(_) => Stop::Projection.into(),
    };
    let _ = reply.send(Ok(InteractiveSendOutcome::Uncertain));
    Err(error)
}

fn running(cancel: &AbortSignal, deadline: Instant) -> Result<(), Stop> {
    if Instant::now() >= deadline {
        return Err(Stop::Deadline);
    }
    if cancel.is_aborted() {
        return Err(Stop::Cancelled);
    }
    Ok(())
}

fn matches_proof(peer: Member<'_>, expected: [u8; 32]) -> bool {
    peer.valid() && peer.proof() == expected
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::{
        future::Future,
        sync::atomic::{AtomicBool, Ordering},
        task::{Context as TaskContext, Poll, Wake, Waker},
        time::Duration,
    };
    use ts6_bindings::Session;
    use ts6_session::{
        control::{Command, Context, Control, Intent, SCHEMA, Target, Update},
        ports::mock::{FakeClock, MockAudio, MockKey, MockTransport},
    };

    #[test]
    fn approved_proof_pins_both_slot_and_identity() {
        let proof = Sha256::digest(b"paired-native-chat-v1\0\0\0\0\x02fixture").into();
        let peer = Member {
            slot: 2,
            uid: "fixture",
        };
        assert!(matches_proof(peer, proof));
        assert!(!matches_proof(Member { slot: 3, ..peer }, proof));
        assert!(!matches_proof(
            Member {
                uid: "other",
                ..peer
            },
            proof
        ));
    }

    fn caller_with_pending() -> (InteractiveChatCaller, mpsc::Receiver<Request>) {
        let (requests, pending) = mpsc::channel(1);
        let caller = InteractiveChatCaller {
            requests,
            cancel: Arc::new(AbortSignal::new()),
            revision: 1,
            deadline: Instant::now() + Duration::from_secs(5),
        };
        (caller, pending)
    }

    #[derive(Default)]
    struct CallWake(AtomicBool);

    impl Wake for CallWake {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    #[tokio::test]
    async fn closed_queue_is_distinct_from_lost_reply_after_enqueue() {
        let (mut caller, pending) = caller_with_pending();
        drop(pending);
        assert_eq!(
            caller.send("before").await,
            Err(InteractiveChatError::QueueClosed)
        );
        assert!(caller.cancel.is_aborted());

        let (mut caller, mut pending) = caller_with_pending();
        let mut sent = Box::pin(caller.send("after"));
        let mut cx = TaskContext::from_waker(Waker::noop());
        assert!(sent.as_mut().poll(&mut cx).is_pending());
        let Request::Send(_, reply) = pending.try_recv().unwrap() else {
            panic!("expected the queued send");
        };
        drop(reply);
        assert_eq!(
            sent.as_mut().poll(&mut cx),
            Poll::Ready(Ok(InteractiveSendOutcome::Uncertain))
        );
    }

    #[test]
    fn abandoning_a_queued_call_revokes_it_without_owner_polling() {
        let (mut caller, mut pending) = caller_with_pending();
        let cancel = Arc::clone(&caller.cancel);
        let mut call = Box::pin(caller.send("synthetic"));
        let mut cx = TaskContext::from_waker(Waker::noop());
        assert_eq!(call.as_mut().poll(&mut cx), Poll::Pending);
        drop(call);

        assert!(cancel.is_aborted());
        let Request::Send(_, reply) = pending.try_recv().unwrap() else {
            panic!("expected one queued send");
        };
        assert!(reply.is_closed());
        assert!(pending.try_recv().is_err());
        let mut take = Box::pin(caller.take());
        assert!(matches!(
            take.as_mut().poll(&mut cx),
            Poll::Ready(Err(InteractiveChatError::Stopped(Stop::Cancelled)))
        ));
    }

    #[test]
    fn revoked_send_wakes_and_closes_retained_reply() {
        let (mut caller, mut pending) = caller_with_pending();
        let cancel = Arc::clone(&caller.cancel);
        let wake = Arc::new(CallWake::default());
        let waker = Waker::from(Arc::clone(&wake));
        let mut cx = TaskContext::from_waker(&waker);

        let mut call = Box::pin(caller.send("synthetic"));
        assert_eq!(call.as_mut().poll(&mut cx), Poll::Pending);
        let Request::Send(_, reply) = pending.try_recv().unwrap() else {
            panic!("expected one queued send");
        };
        assert!(!reply.is_closed());
        assert!(!wake.0.load(Ordering::Relaxed));

        cancel.abort();

        assert!(wake.0.load(Ordering::Relaxed));
        assert_eq!(
            call.as_mut().poll(&mut cx),
            Poll::Ready(Ok(InteractiveSendOutcome::Uncertain))
        );
        assert!(reply.is_closed());
        drop(call);

        let mut retry = Box::pin(caller.send("synthetic"));
        assert_eq!(
            retry.as_mut().poll(&mut cx),
            Poll::Ready(Err(InteractiveChatError::Stopped(Stop::Cancelled)))
        );
        assert!(pending.try_recv().is_err());
    }

    #[test]
    fn revoked_take_wakes_and_closes_retained_reply() {
        let (mut caller, mut pending) = caller_with_pending();
        let cancel = Arc::clone(&caller.cancel);
        let wake = Arc::new(CallWake::default());
        let waker = Waker::from(Arc::clone(&wake));
        let mut cx = TaskContext::from_waker(&waker);

        let mut call = Box::pin(caller.take());
        assert!(matches!(call.as_mut().poll(&mut cx), Poll::Pending));
        let Request::Take(reply) = pending.try_recv().unwrap() else {
            panic!("expected one queued take");
        };
        assert!(!reply.is_closed());
        assert!(!wake.0.load(Ordering::Relaxed));

        cancel.abort();

        assert!(wake.0.load(Ordering::Relaxed));
        assert!(matches!(
            call.as_mut().poll(&mut cx),
            Poll::Ready(Err(InteractiveChatError::Stopped(Stop::Cancelled)))
        ));
        assert!(reply.is_closed());
        assert!(pending.try_recv().is_err());
    }

    #[test]
    fn cancelled_send_suppresses_queued_outcomes_and_preserves_predispatch_failure() {
        use InteractiveSendOutcome::{Accepted, Denied, Uncertain};

        let predispatch = Err(InteractiveChatError::Send(SendError::Stopped(
            Stop::Permission,
        )));
        for (response, expected) in [
            (Some(Ok(Accepted)), Ok(Uncertain)),
            (Some(Ok(Denied)), Ok(Uncertain)),
            (None, Ok(Uncertain)),
            (Some(predispatch), predispatch),
        ] {
            let (mut caller, mut pending) = caller_with_pending();
            let cancel = Arc::clone(&caller.cancel);
            let mut call = Box::pin(caller.send("synthetic"));
            let mut cx = TaskContext::from_waker(Waker::noop());
            assert_eq!(call.as_mut().poll(&mut cx), Poll::Pending);
            let Request::Send(_, reply) = pending.try_recv().unwrap() else {
                panic!("expected one queued send");
            };
            match response {
                Some(response) => reply.send(response).unwrap(),
                None => drop(reply),
            }
            cancel.abort();

            assert_eq!(call.as_mut().poll(&mut cx), Poll::Ready(expected));
            assert!(pending.try_recv().is_err());
        }
    }

    #[test]
    fn handled_receipts_are_released_by_exact_identity() {
        let keys = MockKey {
            server: Id::MIN,
            identity: Id::MIN,
            locked: false,
        };
        let control = Control::ready(
            Context::new(keys.server, keys.identity, Id::MIN),
            Id::MIN,
            &keys,
            MockTransport::default(),
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap();
        let session = Session::open(control);
        let context = session.snapshot().context;
        let mut receipts = session.subscribe().unwrap();
        for (request, accepted, expected) in [
            (Id::MIN, true, InteractiveSendOutcome::Accepted),
            (
                Id::MIN.saturating_add(1),
                false,
                InteractiveSendOutcome::Denied,
            ),
        ] {
            session
                .submit(Command {
                    schema: SCHEMA,
                    context,
                    id: request,
                    intent: Intent::Send {
                        target: Target::Server,
                        draft: Id::MIN,
                    },
                })
                .unwrap();
            session
                .update(context, request.get(), Update::Ack(request, accepted))
                .unwrap();
            let receipt = session.recover().terminal_receipts[0];
            let identity = ReceiptId { context, request };
            let (reply, mut result) = oneshot::channel();
            finish_send(
                &mut receipts,
                identity,
                reply,
                Ok((receipt.identity(), receipt.outcome)),
            )
            .unwrap();
            assert_eq!(result.try_recv().unwrap(), Ok(expected));
            assert!(session.recover().terminal_receipts.is_empty());
        }
        let (reply, mut result) = oneshot::channel();
        let identity = ReceiptId {
            context,
            request: Id::MIN.saturating_add(2),
        };
        assert_eq!(
            finish_send(&mut receipts, identity, reply, Err(SendError::Unconfirmed)),
            Err(InteractiveChatError::Send(SendError::Unconfirmed))
        );
        assert_eq!(
            result.try_recv().unwrap(),
            Ok(InteractiveSendOutcome::Uncertain)
        );
    }
}
