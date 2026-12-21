//! Private Android binding for the retained interactive lab owner.

#[cfg(target_os = "android")]
use super::{AdmissionStage, RetainedAttempt, interactive::SetupRetirement};
use super::{LocalInput, LocalProfile, LocalRoute, RetainedChat};
use crate::{
    admitted::chat::{
        ChatControlError, InteractiveChatCaller, InteractiveChatError, InteractiveSendOutcome,
    },
    text::SendError,
};
use std::{
    future::Future,
    mem,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicU8, Ordering},
    },
};
use tokio::{
    runtime::{Builder, Handle, Runtime},
    time::{Instant, sleep_until},
};
use tsclient_rs::AbortSignal;
use zeroize::Zeroizing;

const FRAME: &str = "retained-native-chat-v1\n";

impl LocalInput {
    fn consume_interactive_profile(&self) -> Option<LocalProfile> {
        let input = self.bytes.lock().ok()?.take()?;
        if input.len() != self.length {
            return None;
        }
        LocalProfile::parse_framed(LocalRoute::FFI, FRAME, &input)
    }
}

#[cfg(target_os = "android")]
#[uniffi::export]
impl LocalInput {
    /// Consumes the private record even on rejection.
    pub fn open_retained_interactive(&self) -> Option<Arc<RetainedInteractiveAttempt>> {
        let profile = self.consume_interactive_profile()?;
        let admission_stage = AdmissionStage::default();
        let setup_retirement = SetupRetirement::default();
        let (retained, chat) = RetainedAttempt::open_interactive_on(
            LocalRoute::FFI,
            profile,
            Some(admission_stage.clone()),
            Some(setup_retirement.clone()),
        )?;
        Some(Arc::new(RetainedInteractiveAttempt {
            retained: Arc::new(retained),
            chat: ChatCalls::new(chat),
            admission_stage,
            setup_retirement,
        }))
    }
}

/// Only Empty permits another poll. Unavailable must retire this chat.
#[cfg_attr(target_os = "android", derive(uniffi::Enum))]
#[derive(PartialEq, Eq)]
pub enum ChannelReadOutcome {
    Message { text: String },
    Empty,
    Unavailable,
}

#[cfg_attr(target_os = "android", derive(uniffi::Enum))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelSendOutcome {
    /// Correlated server acceptance.
    Accepted,
    /// Correlated server refusal.
    Denied,
    /// Dispatch may have occurred. Retire the caller.
    Uncertain,
    /// The call ended before SDK dispatch.
    Unavailable,
}

#[cfg(target_os = "android")]
#[derive(uniffi::Object)]
pub struct RetainedInteractiveAttempt {
    retained: Arc<RetainedAttempt>,
    chat: ChatCalls,
    admission_stage: AdmissionStage,
    setup_retirement: SetupRetirement,
}

#[cfg(target_os = "android")]
#[uniffi::export]
impl RetainedInteractiveAttempt {
    pub fn retained_attempt(&self) -> Arc<RetainedAttempt> {
        Arc::clone(&self.retained)
    }

    /// Read the last admission milestone for this debug attempt. Diagnostic only.
    /// Codes are 0 created, 1 connecting, 2 login, 3 welcome view, 4 placement
    /// verified including the local slot, 5 mute update, and 6 mute observed.
    pub fn admission_stage(&self) -> u8 {
        self.admission_stage.0.load(Ordering::Relaxed)
    }

    /// Blocking foreign worker only. Relay the proof through the private parent.
    pub fn await_pair_proof(&self) -> Option<Vec<u8>> {
        self.chat.await_pair_proof()
    }

    pub fn bind_pair_proof(&self, proof: Vec<u8>) -> bool {
        self.chat.bind_pair_proof(proof)
    }

    /// Debug only. Low byte is the first bind rejection: 1 malformed proof,
    /// 2 FFI state, 3 cancelled before supply, 4 receiver closed, 5 cancelled
    /// after supply, 6 other supply rejection. High byte is the first observed
    /// setup end: 1 roster scope or projection, 2 other roster retirement,
    /// 3 worker bind failed, 4 worker rejected peer, 5 roster revision unavailable.
    /// Zero in either byte means no such observation has been recorded yet.
    pub fn pair_bind_diagnostic(&self) -> u16 {
        let bind = u16::from(self.chat.bind_failure.load(Ordering::Relaxed));
        let setup = self.setup_retirement.get().map_or(0, |&end| end as u16);
        bind | (setup << 8)
    }

    /// Blocking foreign worker only. Read display data through the retained roster.
    pub fn await_chat_ready(&self) -> bool {
        self.chat.await_chat_ready()
    }

    /// Display only for this attempt and matching retained roster revision.
    pub fn current_chat_revision(&self) -> Option<u64> {
        self.chat.current_chat_revision()
    }

    /// Submit once on a foreign worker. Await the correlated server outcome.
    pub fn send_channel(&self, text: String) -> ChannelSendOutcome {
        self.chat.send_channel(text)
    }

    /// Poll once on a foreign worker for one verified peer message.
    pub fn take_channel(&self) -> ChannelReadOutcome {
        self.chat.take_channel()
    }

    pub fn revoke_chat(&self) {
        self.chat.revoke_chat();
    }
}

enum SetupStage {
    ReadProof,
    BindPeer,
    WaitReady,
}

enum State {
    Setup(RetainedChat, SetupStage),
    Live(InteractiveChatCaller),
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum BindFailure {
    MalformedProof = 1,
    StateRejected = 2,
    CancelledBeforeSupply = 3,
    ReceiverClosed = 4,
    CancelledAfterSupply = 5,
    SupplyRejected = 6,
}

impl BindFailure {
    fn after_supply(result: Result<(), ChatControlError>, cancel: &AbortSignal) -> Option<Self> {
        match result {
            Ok(()) if cancel.is_aborted() => Some(Self::CancelledAfterSupply),
            Ok(()) => None,
            Err(ChatControlError::Stopped) => Some(Self::CancelledBeforeSupply),
            Err(ChatControlError::Closed) => Some(Self::ReceiverClosed),
            Err(ChatControlError::OutOfOrder) => Some(Self::StateRejected),
            Err(_) => Some(Self::SupplyRejected),
        }
    }
}

struct ChatCalls {
    state: Mutex<State>,
    admission: OnceLock<(u64, Instant)>,
    cancel: Arc<AbortSignal>,
    bind_failure: AtomicU8,
    #[cfg(test)]
    proof_waiting: Option<std::sync::mpsc::SyncSender<()>>,
}

impl ChatCalls {
    fn new(chat: RetainedChat) -> Self {
        Self {
            admission: OnceLock::new(),
            cancel: chat.stop_signal(),
            bind_failure: AtomicU8::new(0),
            state: Mutex::new(State::Setup(chat, SetupStage::ReadProof)),
            #[cfg(test)]
            proof_waiting: None,
        }
    }

    fn active_state(&self) -> Option<MutexGuard<'_, State>> {
        // Only chat operations take this lock. Stop and revoke use the shared
        // signal directly, and overlapping chat calls never wait for the lock.
        let state = self.state.try_lock().ok()?;
        (!self.cancel.is_aborted()).then_some(state)
    }

    fn await_pair_proof(&self) -> Option<Vec<u8>> {
        let runtime = caller_runtime()?;
        let mut state = self.active_state()?;
        let State::Setup(chat, stage @ SetupStage::ReadProof) = &mut *state else {
            return None;
        };
        let proof = chat.await_pair_proof();
        #[cfg(test)]
        let proof = async {
            tokio::pin!(proof);
            if let Some(waiting) = &self.proof_waiting {
                tokio::select! {
                    biased;
                    result = &mut proof => return result,
                    () = std::future::ready(()) => waiting.try_send(()).unwrap(),
                }
            }
            proof.await
        };
        let proof = runtime.block_on(proof);
        match proof {
            Ok(proof) if !self.cancel.is_aborted() => {
                *stage = SetupStage::BindPeer;
                Some(proof.to_vec())
            }
            _ => {
                *state = State::Closed;
                None
            }
        }
    }

    fn bind_pair_proof(&self, proof: Vec<u8>) -> bool {
        let proof = Zeroizing::new(proof);
        let Ok(digest) = proof.as_slice().try_into() else {
            // Revocation can wake an overlapping bind to publish its rejection.
            self.reject_bind(BindFailure::MalformedProof);
            self.revoke_chat();
            return false;
        };
        let Ok(mut state) = self.state.try_lock() else {
            return self.reject_bind(BindFailure::StateRejected);
        };
        if self.cancel.is_aborted() {
            return self.reject_bind(BindFailure::CancelledBeforeSupply);
        }
        let State::Setup(chat, stage @ SetupStage::BindPeer) = &mut *state else {
            return self.reject_bind(BindFailure::StateRejected);
        };
        if let Some(failure) = BindFailure::after_supply(chat.supply_peer(digest), &self.cancel) {
            // Dropping the retained chat can synchronously wake another bind.
            self.reject_bind(failure);
            *state = State::Closed;
            return false;
        }
        *stage = SetupStage::WaitReady;
        true
    }

    fn reject_bind(&self, failure: BindFailure) -> bool {
        let _ = self.bind_failure.compare_exchange(
            0,
            failure as u8,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        false
    }

    fn await_chat_ready(&self) -> bool {
        let Some(runtime) = caller_runtime() else {
            return false;
        };
        let Some(mut state) = self.active_state() else {
            return false;
        };
        if !matches!(*state, State::Setup(_, SetupStage::WaitReady)) {
            return false;
        }
        let State::Setup(chat, _) = mem::replace(&mut *state, State::Closed) else {
            unreachable!("checked setup stage");
        };
        match runtime.block_on(chat.await_ready()) {
            Ok(caller) if !self.cancel.is_aborted() => {
                if self.admission.set(caller.admission()).is_err() {
                    return false;
                }
                *state = State::Live(caller);
                self.current_chat_revision().is_some()
            }
            _ => false,
        }
    }

    fn current_chat_revision(&self) -> Option<u64> {
        let &(revision, deadline) = self.admission.get()?;
        (Instant::now() < deadline && !self.cancel.is_aborted()).then_some(revision)
    }

    fn send_channel(&self, text: String) -> ChannelSendOutcome {
        let text = Zeroizing::new(text);
        let Some(runtime) = chat_caller_runtime() else {
            return ChannelSendOutcome::Unavailable;
        };
        let Some(mut state) = self.active_state() else {
            return ChannelSendOutcome::Unavailable;
        };
        let State::Live(caller) = &mut *state else {
            return ChannelSendOutcome::Unavailable;
        };
        let (_, deadline) = caller.admission();
        let result = wait_for_chat_call(&runtime, deadline, caller.send(text.as_str()));
        let active = self.current_chat_revision().is_some();
        let outcome = result.map_or(ChannelSendOutcome::Uncertain, |result| {
            send_outcome(result, active)
        });
        if !active || outcome == ChannelSendOutcome::Uncertain {
            self.cancel.abort();
            *state = State::Closed;
        }
        outcome
    }

    fn take_channel(&self) -> ChannelReadOutcome {
        let Some(runtime) = chat_caller_runtime() else {
            return ChannelReadOutcome::Unavailable;
        };
        let Some(mut state) = self.active_state() else {
            return ChannelReadOutcome::Unavailable;
        };
        let State::Live(caller) = &mut *state else {
            return ChannelReadOutcome::Unavailable;
        };
        let (_, deadline) = caller.admission();
        let result = wait_for_chat_call(&runtime, deadline, caller.take());
        let outcome = result.map_or(ChannelReadOutcome::Unavailable, |result| {
            read_outcome(result, self.current_chat_revision().is_some())
        });
        if outcome == ChannelReadOutcome::Unavailable {
            self.cancel.abort();
            *state = State::Closed;
        }
        outcome
    }

    fn revoke_chat(&self) {
        self.cancel.abort();
        if let Ok(mut state) = self.state.try_lock() {
            *state = State::Closed;
        }
    }
}

impl Drop for ChatCalls {
    fn drop(&mut self) {
        self.cancel.abort();
    }
}

fn caller_runtime() -> Option<Runtime> {
    caller_runtime_builder()?.build().ok()
}

fn chat_caller_runtime() -> Option<Runtime> {
    caller_runtime_builder()?.enable_time().build().ok()
}

fn caller_runtime_builder() -> Option<Builder> {
    if Handle::try_current().is_ok() {
        return None;
    }
    // Poll the Rust caller on this foreign thread. The SDK runs on its owner.
    Some(Builder::new_current_thread())
}

fn wait_for_chat_call<T>(
    runtime: &Runtime,
    deadline: Instant,
    call: impl Future<Output = T>,
) -> Option<T> {
    runtime.block_on(async {
        tokio::select! {
            biased;
            // Preserve a definitive pre-dispatch error if it is already available.
            result = call => Some(result),
            // Dropping an enqueued call closes its reply and revokes chat.
            () = sleep_until(deadline) => None,
        }
    })
}

fn read_outcome(
    result: Result<Option<Zeroizing<String>>, InteractiveChatError>,
    active: bool,
) -> ChannelReadOutcome {
    match result {
        Ok(Some(mut text)) if active => ChannelReadOutcome::Message {
            text: mem::take(&mut *text),
        },
        Ok(None) if active => ChannelReadOutcome::Empty,
        _ => ChannelReadOutcome::Unavailable,
    }
}

fn send_outcome(
    result: Result<InteractiveSendOutcome, InteractiveChatError>,
    active: bool,
) -> ChannelSendOutcome {
    match result {
        Ok(InteractiveSendOutcome::Accepted) if active => ChannelSendOutcome::Accepted,
        Ok(InteractiveSendOutcome::Denied) if active => ChannelSendOutcome::Denied,
        Err(
            InteractiveChatError::Send(
                SendError::InvalidPayload | SendError::SendUsed | SendError::Stopped(_),
            )
            | InteractiveChatError::Busy
            | InteractiveChatError::QueueClosed
            | InteractiveChatError::Stopped(_),
        ) => ChannelSendOutcome::Unavailable,
        _ => ChannelSendOutcome::Uncertain,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        admitted::{chat::cancel_on_drop, updates},
        local::{interactive, new_local_input},
    };
    use std::{
        pin::pin,
        sync::mpsc,
        task::{Context, Wake, Waker},
        thread,
        time::Duration,
    };

    fn record(route: LocalRoute, frame: &str) -> Arc<LocalInput> {
        let bytes = format!("{}{frame}synthetic\n1\n9987\nfixture", route.header());
        let input = new_local_input(bytes.len() as i32).unwrap();
        for (index, byte) in bytes.bytes().enumerate() {
            assert!(input.append_byte(index as i32, byte as i8));
        }
        input
    }

    #[test]
    fn only_the_interactive_frame_is_accepted_and_all_inputs_are_consumed_once() {
        let input = record(LocalRoute::FFI, FRAME);
        let profile = input.consume_interactive_profile().unwrap();
        assert_eq!(profile.room.get(), 1);
        assert_eq!(profile.port.get(), 9987);
        assert!(input.consume_interactive_profile().is_none());

        for frame in ["muted-native-owner-v1\n", "paired-native-chat-v1\n"] {
            let input = record(LocalRoute::FFI, frame);
            assert!(input.consume_interactive_profile().is_none());
            assert!(input.consume_profile().is_none());
        }
        let route = if LocalRoute::FFI == LocalRoute::Loopback {
            LocalRoute::EmulatorHost
        } else {
            LocalRoute::Loopback
        };
        let input = record(route, FRAME);
        assert!(input.consume_interactive_profile().is_none());
        assert!(input.bytes.lock().unwrap().is_none());

        let partial = new_local_input(2).unwrap();
        assert!(partial.append_byte(0, b'l' as i8));
        assert!(partial.consume_interactive_profile().is_none());
        assert!(!partial.append_byte(1, b'o' as i8));
    }

    #[test]
    fn rejects_out_of_order_calls_and_revokes_on_malformed_proof() {
        let (reader, roster) = updates::channel();
        let (chat, _owner) = interactive::channel(roster, reader.stop_handle());
        let calls = ChatCalls::new(chat);
        assert!(!calls.await_chat_ready());
        assert!(!calls.bind_pair_proof(vec![1; 32]));
        assert_eq!(
            calls.send_channel("synthetic".into()),
            ChannelSendOutcome::Unavailable
        );
        assert!(calls.take_channel() == ChannelReadOutcome::Unavailable);
        assert!(!calls.cancel.is_aborted());
        assert!(!calls.bind_pair_proof(vec![1]));
        assert!(calls.cancel.is_aborted());
        assert!(calls.await_pair_proof().is_none());
    }

    #[test]
    fn bind_rejection_is_recorded_before_cancellation_wakes_another_bind() {
        struct BindOnAbort(Arc<ChatCalls>, mpsc::Sender<()>);

        impl Wake for BindOnAbort {
            fn wake(self: Arc<Self>) {
                assert!(!self.0.bind_pair_proof(vec![3; 32]));
                let _ = self.1.send(());
            }
        }

        let assert_rejection = |calls: ChatCalls, proof, expected: BindFailure| {
            let calls = Arc::new(calls);
            let (notify, notified) = mpsc::channel();
            let waker = Waker::from(Arc::new(BindOnAbort(Arc::clone(&calls), notify)));
            let mut cx = Context::from_waker(&waker);
            let mut abort = pin!(calls.cancel.wait_for_abort());
            assert!(abort.as_mut().poll(&mut cx).is_pending());

            assert!(!calls.bind_pair_proof(proof));
            notified
                .try_recv()
                .expect("cancellation did not wake the waiter");
            assert_eq!(calls.bind_failure.load(Ordering::Relaxed), expected as u8);
        };

        let (reader, roster) = updates::channel();
        let (chat, _owner) = interactive::channel(roster, reader.stop_handle());
        assert_rejection(ChatCalls::new(chat), vec![1], BindFailure::MalformedProof);

        #[cfg(windows)]
        {
            let (reader, roster) = updates::channel();
            let (chat, owner) = interactive::channel(roster, reader.stop_handle());
            let peer = owner.publish_test_proof();
            let calls = ChatCalls::new(chat);
            assert!(calls.await_pair_proof().is_some());
            drop(peer);
            assert_rejection(calls, vec![2; 32], BindFailure::ReceiverClosed);
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn pair_supply_distinguishes_closure_from_cancellation() {
        for expected in [
            BindFailure::ReceiverClosed,
            BindFailure::CancelledBeforeSupply,
            BindFailure::CancelledAfterSupply,
        ] {
            let (reader, roster) = updates::channel();
            let (mut chat, owner) = interactive::channel(roster, reader.stop_handle());
            let peer = owner.publish_test_proof();
            let cancel = chat.stop_signal();
            chat.await_pair_proof().await.unwrap();
            if expected == BindFailure::ReceiverClosed {
                drop(peer);
            }
            if expected == BindFailure::CancelledBeforeSupply {
                cancel.abort();
            }
            let result = chat.supply_peer([2; 32]);
            cancel.abort();
            assert_eq!(BindFailure::after_supply(result, &cancel), Some(expected));
        }
    }

    #[test]
    fn display_revision_retires_even_while_a_call_holds_the_worker_lock() {
        for expired in [false, true] {
            let (reader, roster) = updates::channel();
            let (chat, _owner) = interactive::channel(roster, reader.stop_handle());
            let calls = ChatCalls::new(chat);
            assert_eq!(calls.current_chat_revision(), None);
            let deadline = tokio::time::Instant::now()
                + if expired {
                    Duration::ZERO
                } else {
                    Duration::from_secs(30)
                };
            calls.admission.set((17, deadline)).unwrap();
            let _blocked = calls.state.lock().unwrap();
            assert_eq!(calls.current_chat_revision(), (!expired).then_some(17));
            calls.revoke_chat();
            assert_eq!(calls.current_chat_revision(), None);
        }
    }

    #[test]
    fn revoke_wakes_a_proof_wait_without_taking_its_lock() {
        let (reader, roster) = updates::channel();
        let (chat, _owner) = interactive::channel(roster, reader.stop_handle());
        // Observing the lock with try_lock can itself reject a nonblocking call.
        let (started, waiting) = mpsc::sync_channel(1);
        let mut calls = ChatCalls::new(chat);
        calls.proof_waiting = Some(started);
        let calls = Arc::new(calls);
        let (send, result) = mpsc::channel();
        let waiter = thread::spawn({
            let calls = Arc::clone(&calls);
            move || send.send(calls.await_pair_proof()).unwrap()
        });

        let limit = Duration::from_secs(2);
        waiting
            .recv_timeout(limit)
            .expect("proof wait did not start");
        calls.revoke_chat();
        assert!(result.recv_timeout(limit).unwrap().is_none());
        waiter.join().unwrap();
        assert!(matches!(*calls.state.lock().unwrap(), State::Closed));
    }

    #[test]
    fn chat_wait_expires_and_revokes_with_a_held_publisher() {
        let (publisher, response) = tokio::sync::oneshot::channel::<()>();
        let (send, finished) = mpsc::channel();
        let waiter = thread::spawn(move || {
            let runtime = chat_caller_runtime().unwrap();
            let cancel = AbortSignal::new();
            let deadline = Instant::now() + Duration::from_millis(25);
            let call = cancel_on_drop(&cancel, response);

            assert!(wait_for_chat_call(&runtime, deadline, call).is_none());
            assert!(Instant::now() >= deadline);
            assert!(cancel.is_aborted());
            send.send(()).unwrap();
        });

        finished
            .recv_timeout(Duration::from_secs(2))
            .expect("chat wait did not finish while its publisher was held");
        assert!(publisher.is_closed());
        waiter.join().unwrap();
    }

    #[test]
    fn an_empty_inbox_is_distinct_from_lost_read_authority() {
        use ChannelReadOutcome::{Empty, Message, Unavailable};
        let received = || Ok(Some(Zeroizing::new(String::from("synthetic"))));
        assert!(
            read_outcome(received(), true)
                == Message {
                    text: "synthetic".into()
                }
        );
        assert!(read_outcome(Ok(None), true) == Empty);
        assert!(read_outcome(Ok(None), false) == Unavailable);
        assert!(read_outcome(received(), false) == Unavailable);
        assert!(read_outcome(Err(InteractiveChatError::Closed), true) == Unavailable);
    }

    #[test]
    fn uncertain_or_stale_outcomes_do_not_become_denials() {
        for (receipt, outcome) in [
            (
                InteractiveSendOutcome::Accepted,
                ChannelSendOutcome::Accepted,
            ),
            (InteractiveSendOutcome::Denied, ChannelSendOutcome::Denied),
            (
                InteractiveSendOutcome::Uncertain,
                ChannelSendOutcome::Uncertain,
            ),
        ] {
            assert_eq!(send_outcome(Ok(receipt), true), outcome);
            assert_eq!(
                send_outcome(Ok(receipt), false),
                ChannelSendOutcome::Uncertain
            );
        }
        for active in [false, true] {
            assert_eq!(
                send_outcome(Err(InteractiveChatError::QueueClosed), active),
                ChannelSendOutcome::Unavailable
            );
        }
        assert_eq!(
            send_outcome(Err(InteractiveChatError::Closed), false),
            ChannelSendOutcome::Uncertain
        );
    }
}
