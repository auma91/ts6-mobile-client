//! Windows loopback peer for explicitly coordinated Android channel checks.
//! The host must use private pipes, drain each reply, bound the child lifetime
//! and release both participants only after checking both readiness markers.
#[cfg(windows)]
use std::{
    convert::identity,
    fmt,
    future::Future,
    io::{self, Read, Write},
    time::Duration,
};
#[cfg(windows)]
use tokio::{
    runtime::{Builder, Runtime},
    time::{Instant, sleep, timeout_at},
};
#[cfg(windows)]
use windows_compat::{
    admitted::{
        MutedSnapshot,
        chat::{
            ChatCaller, ChatControlError, InteractiveChatCaller, InteractiveChatError,
            InteractiveSendOutcome,
        },
    },
    local::{Attempt, End, LocalProfile, RetainedAttempt, RetainedChat},
    text::{PairSide, SendError},
};
#[cfg(windows)]
use zeroize::Zeroizing;

#[cfg(windows)]
fn read<const N: usize>() -> Result<[u8; N], ChatControlError> {
    let mut data = [0; N];
    io::stdin()
        .read_exact(&mut data)
        .map_err(|_| ChatControlError::Closed)?;
    Ok(data)
}

#[cfg(windows)]
fn reply(data: &[u8]) -> Result<(), ChatControlError> {
    let mut out = io::stdout().lock();
    out.write_all(data)
        .and_then(|()| out.flush())
        .map_err(|_| ChatControlError::Closed)
}

#[cfg(windows)]
fn exchange(chat: &ChatCaller) -> Result<(), ChatControlError> {
    let proof = Zeroizing::new(chat.await_pair_proof()?);
    reply(&proof[..])?;
    chat.supply_peer(read::<32>()?)?;
    let ready = chat.await_ready()?;
    let view = ready.snapshot;
    if !view.muted
        || view.local == ready.peer
        || view.members.len() != 2
        || ![view.local, ready.peer].into_iter().all(|id| {
            view.members
                .iter()
                .any(|m| m.id == id && m.channel == view.channel && !m.name.is_empty())
        })
    {
        return Err(ChatControlError::Scope);
    }
    reply(b"R")?;
    if read::<1>()? != *b"G" {
        return Err(ChatControlError::Stopped);
    }
    chat.request_send("TS6 native Windows reply")?;
    let event = chat.await_outcome()?;
    if event.peer != ready.peer || event.received_text != "TS6 native Android check" {
        return Err(ChatControlError::InvalidMessage);
    }
    reply(b"V")?;
    if read::<1>()? != *b"F" {
        return Err(ChatControlError::Stopped);
    }
    Ok(())
}

#[cfg(windows)]
fn read_profile() -> Result<Zeroizing<Vec<u8>>, ChatControlError> {
    let size = usize::from(u16::from_le_bytes(read()?));
    if !(1..=1280).contains(&size) {
        return Err(ChatControlError::Scope);
    }
    let mut profile = Zeroizing::new(vec![0; size]);
    io::stdin()
        .read_exact(&mut profile)
        .map_err(|_| ChatControlError::Closed)?;
    Ok(profile)
}

#[cfg(windows)]
fn run_paired(profile: Zeroizing<Vec<u8>>) -> Result<(), ChatControlError> {
    let owner = Attempt::open_paired(&profile, PairSide::Windows).ok_or(ChatControlError::Scope)?;
    drop(profile);
    let result = owner
        .chat_caller()
        .ok_or(ChatControlError::Closed)
        .and_then(exchange);
    owner.request_stop();
    if owner.await_end() != End::Stopped {
        return Err(ChatControlError::Closed);
    }
    result
}

#[cfg(windows)]
type StagedError = (&'static str, ChatControlError);

#[cfg(windows)]
#[derive(PartialEq, Eq)]
enum PeerError {
    Control(ChatControlError),
    Retained {
        first: Option<StagedError>,
        end: Option<End>,
    },
}

#[cfg(windows)]
impl From<ChatControlError> for PeerError {
    fn from(error: ChatControlError) -> Self {
        Self::Control(error)
    }
}

#[cfg(windows)]
impl fmt::Debug for PeerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Only static stages and control error codes reach the exit diagnostic.
        let code = |error| match error {
            ChatControlError::Stopped => "Stopped",
            ChatControlError::Deadline => "Deadline",
            ChatControlError::Closed => "Closed",
            ChatControlError::OutOfOrder => "OutOfOrder",
            ChatControlError::InvalidPeer => "InvalidPeer",
            ChatControlError::InvalidMessage => "InvalidMessage",
            ChatControlError::Scope => "Scope",
            ChatControlError::Pair(_) => "Pair",
        };
        match self {
            Self::Control(error) => f.write_str(code(*error)),
            Self::Retained { first, end } => f
                .debug_struct("RetainedFailure")
                .field("first", &first.map(|(stage, error)| (stage, code(error))))
                .field("end", end)
                .finish(),
        }
    }
}

#[cfg(windows)]
fn retained_result(result: Result<(), StagedError>, end: End) -> Result<(), PeerError> {
    if result.is_ok() && end == End::Stopped {
        Ok(())
    } else {
        Err(PeerError::Retained {
            first: result.err(),
            end: Some(end),
        })
    }
}

#[cfg(windows)]
fn run_retained(frame: Zeroizing<Vec<u8>>) -> Result<(), PeerError> {
    let before_open = |stage, error| PeerError::Retained {
        first: Some((stage, error)),
        end: None,
    };
    let profile = frame
        .strip_prefix(b"isolated-two-party-text-only-v1\n")
        .and_then(LocalProfile::parse)
        .ok_or(before_open("profile", ChatControlError::Scope))?;
    drop(frame);
    let runtime = Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|_| before_open("runtime", ChatControlError::Closed))?;
    let (owner, chat) = RetainedAttempt::open_interactive(profile)
        .ok_or(before_open("open", ChatControlError::Scope))?;
    let result = exchange_retained(&runtime, &owner, chat);
    owner.request_stop();
    retained_result(result, owner.await_end())
}

#[cfg(windows)]
fn exchange_retained(
    runtime: &Runtime,
    owner: &RetainedAttempt,
    mut setup: RetainedChat,
) -> Result<(), StagedError> {
    let at = |stage: &'static str| move |error| (stage, error);
    let proof = Zeroizing::new(
        runtime
            .block_on(setup.await_pair_proof())
            .map_err(at("await-proof"))?,
    );
    reply(&proof[..]).map_err(at("write-proof"))?;
    drop(proof);
    // The parent bounds the blocking pipe reads and the child lifetime.
    let peer = Zeroizing::new(read::<32>().map_err(at("read-peer"))?);
    setup.supply_peer(*peer).map_err(at("supply-peer"))?;
    drop(peer);
    let cancel = setup.stop_signal();
    let mut chat = runtime
        .block_on(setup.await_ready())
        .map_err(at("await-ready"))?;
    let (revision, deadline) = chat.admission();
    let view = before_deadline(runtime, deadline, owner.next_snapshot())
        .map_err(at("await-snapshot"))?
        .ok_or(("await-snapshot", ChatControlError::Closed))?;
    if view.revision() != revision || !muted_pair(view.view()) {
        return Err(("verify-muted-pair", ChatControlError::Scope));
    }
    drop(view);
    let check_live = || {
        if Instant::now() >= deadline {
            return Err(ChatControlError::Deadline);
        }
        if cancel.is_aborted() {
            return Err(ChatControlError::Stopped);
        }
        Ok(())
    };
    check_live().map_err(at("before-ready"))?;
    reply(b"R").map_err(at("write-ready"))?;
    if read::<1>().map_err(at("read-go"))? != *b"G" {
        return Err(("read-go", ChatControlError::Stopped));
    }
    check_live().map_err(at("after-go"))?;
    retained_rounds(runtime, deadline, &mut chat)?;
    check_live().map_err(at("before-verified"))?;
    reply(b"V").map_err(at("write-verified"))?;
    if read::<1>().map_err(at("read-finish"))? != *b"F" {
        return Err(("read-finish", ChatControlError::Stopped));
    }
    check_live().map_err(at("after-finish"))?;
    // Take revalidates the pinned SDK view after the blocking finish read.
    before_deadline(runtime, deadline, verify_idle(&mut chat))
        .and_then(identity)
        .map_err(at("verify-idle"))?;
    check_live().map_err(at("after-idle"))
}

#[cfg(windows)]
fn muted_pair(view: &MutedSnapshot) -> bool {
    let [first, second] = view.members.as_slice() else {
        return false;
    };
    view.muted
        && first.id != second.id
        && (first.id == view.local || second.id == view.local)
        && [first, second]
            .into_iter()
            .all(|member| member.channel == view.channel && !member.name.is_empty())
}

#[cfg(windows)]
fn before_deadline<T>(
    runtime: &Runtime,
    deadline: Instant,
    operation: impl Future<Output = T>,
) -> Result<T, ChatControlError> {
    let result = runtime.block_on(async { timeout_at(deadline, operation).await });
    if Instant::now() >= deadline {
        return Err(ChatControlError::Deadline);
    }
    result.map_err(|_| ChatControlError::Deadline)
}

#[cfg(windows)]
fn retained_rounds(
    runtime: &Runtime,
    deadline: Instant,
    chat: &mut InteractiveChatCaller,
) -> Result<(), StagedError> {
    let at_rounds = |error| ("chat-rounds", error);
    for (expected, response) in [
        ("TS6 Android one", "TS6 Windows one"),
        ("TS6 Android two", "TS6 Windows two"),
    ] {
        before_deadline(runtime, deadline, async {
            loop {
                match chat.take().await.map_err(|_| ChatControlError::Closed)? {
                    Some(text) if text.as_str() == expected => return Ok(()),
                    Some(_) => return Err(ChatControlError::InvalidMessage),
                    None => sleep(Duration::from_millis(25)).await,
                }
            }
        })
        .and_then(identity)
        .map_err(at_rounds)?;
        retained_send_before_deadline(runtime, deadline, chat.send(response))?;
    }
    before_deadline(runtime, deadline, verify_idle(chat))
        .and_then(identity)
        .map_err(at_rounds)
}

#[cfg(windows)]
fn retained_send_before_deadline(
    runtime: &Runtime,
    deadline: Instant,
    send: impl Future<Output = Result<InteractiveSendOutcome, InteractiveChatError>>,
) -> Result<(), StagedError> {
    let uncertain_deadline = ("send-uncertain", ChatControlError::Deadline);
    let outcome = runtime
        .block_on(async { timeout_at(deadline, send).await })
        .map_err(|_| uncertain_deadline)?;
    let expired = Instant::now() >= deadline;
    let stage = match outcome {
        // A returned pre-dispatch rejection still determines whether the send ran.
        Err(
            InteractiveChatError::Busy
            | InteractiveChatError::QueueClosed
            | InteractiveChatError::Stopped(_),
        ) => "send-not-queued",
        // The owner can reject an already queued request before dispatch.
        Err(InteractiveChatError::Send(
            SendError::InvalidPayload | SendError::SendUsed | SendError::Stopped(_),
        )) => "send-unavailable",
        Ok(InteractiveSendOutcome::Denied) => "send-denied",
        _ if expired => return Err(uncertain_deadline),
        Ok(InteractiveSendOutcome::Accepted) => return Ok(()),
        _ => "send-uncertain",
    };
    Err((stage, ChatControlError::Closed))
}

#[cfg(windows)]
async fn verify_idle(chat: &mut InteractiveChatCaller) -> Result<(), ChatControlError> {
    match chat.take().await {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err(ChatControlError::InvalidMessage),
        Err(_) => Err(ChatControlError::Closed),
    }
}

#[cfg(windows)]
fn main() -> Result<(), PeerError> {
    // The parent is responsible for the privacy of both pipes.
    if !winapi_util::file::typ(io::stdin()).is_ok_and(|kind| kind.is_pipe())
        || !winapi_util::file::typ(io::stdout()).is_ok_and(|kind| kind.is_pipe())
    {
        return Err(ChatControlError::Scope.into());
    }
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let [mode] = args.as_slice() else {
        return Err(ChatControlError::Scope.into());
    };
    match mode.to_str() {
        Some("--isolated-android-chat") => run_paired(read_profile()?)?,
        Some("--isolated-retained-chat") => run_retained(read_profile()?)?,
        _ => return Err(ChatControlError::Scope.into()),
    }
    reply(b"X").map_err(PeerError::from)
}

#[cfg(not(windows))]
fn main() {
    std::process::exit(1);
}

#[cfg(all(windows, test))]
#[test]
fn retained_send_results_survive_cleanup() {
    use std::future::ready;

    use InteractiveChatError::{Busy, Closed, QueueClosed, Send, Stopped};
    use InteractiveSendOutcome::{Accepted, Denied, Uncertain};
    use windows_compat::text::Stop;

    let runtime = Builder::new_current_thread().enable_time().build().unwrap();
    let deadline = || Instant::now() + Duration::from_secs(5);
    assert_eq!(
        retained_send_before_deadline(&runtime, deadline(), ready(Ok(Accepted))),
        Ok(())
    );
    for (outcome, stage) in [
        (Ok(Denied), "send-denied"),
        (Ok(Uncertain), "send-uncertain"),
        (Err(Closed), "send-uncertain"),
        (Err(Send(SendError::Unconfirmed)), "send-uncertain"),
        (Err(QueueClosed), "send-not-queued"),
        (Err(Busy), "send-not-queued"),
        (Err(Stopped(Stop::Cancelled)), "send-not-queued"),
        (
            Err(Send(SendError::Stopped(Stop::Permission))),
            "send-unavailable",
        ),
    ] {
        let first = (stage, ChatControlError::Closed);
        let result = retained_send_before_deadline(&runtime, deadline(), ready(outcome));
        assert_eq!(result, Err(first));
        assert_eq!(
            retained_result(result, End::UnverifiedRelease),
            Err(PeerError::Retained {
                first: Some(first),
                end: Some(End::UnverifiedRelease),
            })
        );
    }
}

#[cfg(all(windows, test))]
#[test]
fn retained_send_distinguishes_rejection_from_deadline() {
    let runtime = Builder::new_current_thread().enable_time().build().unwrap();
    let uncertain_deadline = ("send-uncertain", ChatControlError::Deadline);
    for (outcome, expected) in [
        (
            Err(InteractiveChatError::QueueClosed),
            ("send-not-queued", ChatControlError::Closed),
        ),
        (
            Err(InteractiveChatError::Send(SendError::InvalidPayload)),
            ("send-unavailable", ChatControlError::Closed),
        ),
        (
            Ok(InteractiveSendOutcome::Denied),
            ("send-denied", ChatControlError::Closed),
        ),
        (Ok(InteractiveSendOutcome::Accepted), uncertain_deadline),
    ] {
        let deadline = Instant::now() + Duration::from_millis(1);
        let send = async {
            // Complete within one poll after the deadline becomes due.
            while Instant::now() < deadline {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
            }
            outcome
        };
        assert_eq!(
            retained_send_before_deadline(&runtime, deadline, send),
            Err(expected)
        );
    }
    let deadline = Instant::now() + Duration::from_millis(1);
    assert_eq!(
        retained_send_before_deadline(&runtime, deadline, std::future::pending()),
        Err(uncertain_deadline)
    );
}

#[cfg(all(windows, test))]
#[test]
fn retained_result_preserves_first_failure_and_requires_verified_release() {
    let first = ("await-ready", ChatControlError::Deadline);
    for end in [End::Stopped, End::Failed, End::UnverifiedRelease] {
        let completed = retained_result(Ok(()), end);
        if end == End::Stopped {
            assert_eq!(completed, Ok(()));
        } else {
            assert_eq!(
                completed,
                Err(PeerError::Retained {
                    first: None,
                    end: Some(end)
                })
            );
        }
        let failed = retained_result(Err(first), end).unwrap_err();
        assert_eq!(
            failed,
            PeerError::Retained {
                first: Some(first),
                end: Some(end)
            }
        );
        let diagnostic = format!("{failed:?}");
        assert!(diagnostic.contains("await-ready") && diagnostic.contains("Deadline"));
        assert!(diagnostic.contains(&format!("{end:?}")));
    }
}
