//! Paired lab entry points and the post-exchange SDK lifetime.

#[cfg(any(windows, all(feature = "local-ffi", target_os = "android"), test))]
use super::LocalRoute;
use super::{Attempt, End};
use crate::{
    admitted::{
        ChatError,
        chat::{ChatCaller, ChatControlError, ChatOwner},
    },
    lab_policy::Placement,
    native,
    text::{PairError, PairSide, SendError, Stop},
};
use std::{num::NonZeroU64, time::Duration};
use tokio::{
    sync::oneshot,
    time::{Instant, interval, sleep_until},
};

#[cfg(any(windows, all(feature = "local-ffi", target_os = "android"), test))]
const FRAME: &str = "paired-native-chat-v1\n";

impl Attempt {
    /// Private Windows harness entry. Wipe the caller's record after use.
    #[cfg(windows)]
    pub fn open_paired(input: &[u8], side: PairSide) -> Option<Self> {
        let route = LocalRoute::Loopback;
        let profile = super::LocalProfile::parse_framed(route, FRAME, input)?;
        Self::spawn(route, profile, Some(side))
    }

    /// Private Rust control. Keep identity and peer transfer off the UI path.
    pub fn chat_caller(&self) -> Option<&ChatCaller> {
        self.chat.as_ref()
    }
}

#[cfg(all(feature = "local-ffi", target_os = "android"))]
use super::LocalInput;

#[cfg(all(feature = "local-ffi", target_os = "android"))]
impl LocalInput {
    /// Consume a paired record once for the downstream Android wrapper.
    pub fn open_paired(&self, side: PairSide) -> Option<std::sync::Arc<Attempt>> {
        let input = self.bytes.lock().ok()?.take()?;
        if input.len() != self.length {
            return None;
        }
        let route = LocalRoute::FFI;
        let profile = super::LocalProfile::parse_framed(route, FRAME, &input)?;
        drop(input);
        Attempt::spawn(route, profile, Some(side)).map(std::sync::Arc::new)
    }
}

// Only the isolated Android debug harness exposes the paired lab methods.
#[cfg(all(
    feature = "paired-ffi",
    target_os = "android",
    target_arch = "x86_64",
    debug_assertions
))]
#[uniffi::export]
impl LocalInput {
    pub fn open_paired_chat(&self) -> Option<std::sync::Arc<Attempt>> {
        self.open_paired(PairSide::Android)
    }
}

#[cfg(all(
    feature = "paired-ffi",
    target_os = "android",
    target_arch = "x86_64",
    debug_assertions
))]
#[uniffi::export]
impl Attempt {
    pub fn await_pair_proof(&self) -> Option<Vec<u8>> {
        Some(self.chat_caller()?.await_pair_proof().ok()?.to_vec())
    }

    pub fn bind_pair_proof(&self, proof: Vec<u8>) -> bool {
        let Some(chat) = self.chat_caller() else {
            return false;
        };
        let Ok(digest) = proof.try_into() else {
            self.request_stop();
            return false;
        };
        chat.supply_peer(digest).is_ok()
    }

    pub fn await_chat_ready(&self) -> Option<crate::admitted::chat::ChatReady> {
        self.chat_caller()?.await_ready().ok()
    }

    pub fn chat_grant_is_current(&self) -> bool {
        !self.retired.load(std::sync::atomic::Ordering::Acquire)
            && self.chat_caller().is_some_and(ChatCaller::grant_is_current)
    }

    pub fn request_chat(&self, text: String) -> bool {
        self.chat_caller()
            .is_some_and(|chat| chat.request_send(&text).is_ok())
    }

    pub fn await_verified_chat(&self) -> Option<String> {
        let received = self.chat_caller()?.await_outcome().ok()?;
        (!self.retired.load(std::sync::atomic::Ordering::Acquire)).then_some(received.received_text)
    }
}

pub(super) async fn run(
    placement: &Placement<'_>,
    handle: NonZeroU64,
    deadline: Instant,
    owner: ChatOwner,
    side: PairSide,
    mut stop: oneshot::Receiver<()>,
    stopping: &std::sync::atomic::AtomicBool,
) -> End {
    // Attempt::request_stop revokes the caller signal directly. Always await
    // the owner here so native retirement completes before SDK disconnect.
    if let Err(error) = owner.run(placement, handle, side, deadline).await {
        return chat_end(error, stopping.load(std::sync::atomic::Ordering::Acquire));
    }

    // The caller has its verified outcome. The peer can still be receiving.
    let mut checks = interval(Duration::from_millis(50));
    let expires = sleep_until(deadline);
    tokio::pin!(expires);
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => return End::Stopped,
            _ = &mut expires => return End::Stopped,
            _ = checks.tick() => {
                if !placement.current_muted_loopback() {
                    return End::Failed;
                }
            }
        }
    }
}

fn chat_end(error: ChatControlError, stopping: bool) -> End {
    use PairError::{Barrier, Enqueue, Grant, Receiver, Send, Sender, Stopped};
    match error {
        ChatControlError::Pair(ChatError::Admission(native::Error::Teardown)) => {
            End::UnverifiedRelease
        }
        ChatControlError::Stopped | ChatControlError::Deadline => End::Stopped,
        // Only explicit Stop can make an interrupted operation a normal
        // shutdown. Permission withdrawal has a distinct cause.
        ChatControlError::Pair(ChatError::Exchange(
            Barrier(Stop::Cancelled)
            | Stopped(Stop::Cancelled)
            | Receiver(Stop::Cancelled)
            | Grant(Stop::Cancelled)
            | Sender(Stop::Cancelled)
            | Enqueue(Stop::Cancelled)
            | Send(SendError::Stopped(Stop::Cancelled)),
        )) if stopping => End::Stopped,
        _ => End::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::{LocalProfile, chat_control};
    use std::sync::{Arc, Mutex, atomic::AtomicBool};

    #[test]
    fn explicit_stop_at_send_barrier_preserves_teardown_and_permission_errors() {
        let cancelled =
            ChatControlError::Pair(ChatError::Exchange(PairError::Barrier(Stop::Cancelled)));
        let revoked =
            ChatControlError::Pair(ChatError::Exchange(PairError::Barrier(Stop::Permission)));
        let teardown = ChatControlError::Pair(ChatError::Admission(native::Error::Teardown));
        assert_eq!(chat_end(cancelled, true), End::Stopped);
        assert_eq!(chat_end(cancelled, false), End::Failed);
        assert_eq!(chat_end(revoked, true), End::Failed);
        assert_eq!(chat_end(revoked, false), End::Failed);
        assert_eq!(chat_end(teardown, true), End::UnverifiedRelease);
    }

    #[test]
    fn attempt_stop_revokes_paired_control_before_worker_polls() {
        let (caller, _owner) = chat_control();
        let (stop, mut cancelled) = oneshot::channel();
        let attempt = Attempt {
            stop: Mutex::new(Some(stop)),
            ready: Mutex::new(None),
            ready_stopped: Default::default(),
            chat: Some(caller),
            worker: Mutex::new(None),
            retired: Arc::new(AtomicBool::new(false)),
        };
        let caller = attempt.chat_caller().unwrap();
        assert_eq!(
            caller.request_send("unused"),
            Err(ChatControlError::OutOfOrder)
        );
        attempt.request_stop();
        assert_eq!(
            caller.request_send("unused"),
            Err(ChatControlError::Stopped)
        );
        assert!(cancelled.try_recv().is_ok());
    }

    #[test]
    fn paired_frame_does_not_fall_back_to_the_muted_profile() {
        let route = LocalRoute::Loopback;
        let fields = "synthetic\n1\n9987\nfixture";
        let paired = format!("{}{FRAME}{fields}", route.header());
        let muted = format!("{}muted-native-owner-v1\n{fields}", route.header());
        assert!(LocalProfile::parse(paired.as_bytes()).is_none());
        assert!(LocalProfile::parse_framed(route, FRAME, muted.as_bytes()).is_none());
        assert!(LocalProfile::parse_framed(route, FRAME, paired.as_bytes()).is_some());
        assert!(
            LocalProfile::parse_framed(LocalRoute::EmulatorHost, FRAME, paired.as_bytes())
                .is_none()
        );
    }
}
