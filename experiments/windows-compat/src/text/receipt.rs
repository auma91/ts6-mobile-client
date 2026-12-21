//! Server acceptance for channel text on a dedicated tsclient-rs 0.4.0 client.

use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ts6_session::chat::MAX_TEXT_BYTES;
use tsclient_rs::{Client, ClientStatus, CommandMiddleware, Error, ErrorCode, flood_wait_ms};
use zeroize::{Zeroize, Zeroizing};

const PREFIX: &str = "sendtextmessage targetmode=2 msg=";
const SDK_TIMEOUT_MS: u64 = 10_000;
const MAX_UNSETTLED: usize = 8;
const BLOCKED: &str = "channel text submission blocked";
const RETRY_BLOCKED: &str = "channel text flood retry blocked";

// The SDK exposes the trait but does not re-export its handler type alias.
type CommandFuture = Pin<Box<dyn Future<Output = Result<(), Error>> + Send>>;
type Handler = Arc<dyn Fn(String) -> CommandFuture + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Receipt {
    /// The SDK resolved the admitted command with a correlated success.
    Accepted,
    Refused {
        code: Option<u32>,
    },
    Unknown,
}

pub(crate) struct ReceiptTransport<'a> {
    client: &'a Client,
    gate: Gate,
    owner: PhantomData<Rc<()>>,
}

impl<'a> ReceiptTransport<'a> {
    /// Install once per private client, before its first text send. Keep the
    /// SDK's no-op logger and use this as the sole text send path on the client.
    pub(crate) fn install(client: &'a Client) -> Self {
        let gate = Gate::default();
        client.use_command_middleware(vec![Box::new(gate.clone())]);
        Self {
            client,
            gate,
            owner: PhantomData,
        }
    }

    /// Pass the existing escaped channel command from `text_command`. Poll
    /// inside the owner's permission and deadline checks and drop on stop.
    /// Acceptance concerns the server command. Peer delivery is a separate event.
    /// Use a fresh client if consecutive unsettled submissions exhaust the limit.
    pub(crate) async fn send(&self, command: Zeroizing<String>) -> Receipt {
        if self.client.status() != ClientStatus::Connected {
            return Receipt::Unknown;
        }
        let command = Arc::new(command);
        self.gate
            .execute(
                Arc::clone(&command),
                self.client.exec_command(command.as_str(), SDK_TIMEOUT_MS),
            )
            .await
    }
}

#[derive(Clone, Default)]
struct Gate {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    generation: u64,
    last_code: i32,
    unsettled: usize,
    pending: Option<Pending>,
    pause_until: Option<Instant>,
}

struct Pending {
    command: Arc<Zeroizing<String>>,
    phase: Phase,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Armed,
    Passed,
    BlockedRetry,
    Invalid,
}

impl Gate {
    async fn execute(
        &self,
        command: Arc<Zeroizing<String>>,
        sdk: impl Future<Output = Result<(), Error>>,
    ) -> Receipt {
        let Some(message) = command.strip_prefix(PREFIX) else {
            return Receipt::Unknown;
        };
        if message.is_empty()
            || message.len() > 2 * MAX_TEXT_BYTES
            || message
                .chars()
                .any(|ch| ch == ' ' || ch == '|' || ch.is_control())
        {
            return Receipt::Unknown;
        }
        {
            let mut state = self.state.lock().unwrap();
            if state.pending.is_some()
                || state.pause_until.is_some_and(|end| end > Instant::now())
                || state.unsettled >= MAX_UNSETTLED
            {
                return Receipt::Unknown;
            }
            let Some(generation) = state.generation.checked_add(1) else {
                return Receipt::Unknown;
            };
            state.generation = generation;
            state.pending = Some(Pending {
                command,
                phase: Phase::Armed,
            });
        }

        let _scope = Scope(self);
        let mut result = sdk.await;
        let mut state = self.state.lock().unwrap();
        // A hint can outlast the SDK deadline, in which case the SDK returns
        // it directly without arming its retry hold. Keep that pause for text.
        if let Some(delay) = result.as_ref().err().and_then(flood_wait_ms) {
            state.pause_until = Some(Instant::now() + Duration::from_millis(delay));
        }
        let phase = state.pending.as_ref().map(|pending| pending.phase);
        let receipt = match (phase, &result) {
            (Some(Phase::Passed), Ok(())) => Receipt::Accepted,
            (Some(Phase::Passed), Err(error @ Error::ServerError { .. })) => Receipt::Refused {
                code: error.server_error_code(),
            },
            (Some(Phase::BlockedRetry), Err(Error::Teamspeak(reason)))
                if reason == RETRY_BLOCKED =>
            {
                // In 0.4.0 this exec can enter its handler a second time with a
                // fresh code only after a correlated flood refusal and SDK hold.
                Receipt::Refused {
                    code: Some(ErrorCode::ClientIsFlooding.code()),
                }
            }
            _ => Receipt::Unknown,
        };
        if receipt != Receipt::Unknown {
            // The SDK retires earlier abandoned slots on a newer correlated reply.
            state.unsettled = 0;
        }
        if let Err(Error::ServerError {
            id,
            server_message,
            extra_message,
        }) = &mut result
        {
            id.zeroize();
            server_message.zeroize();
            extra_message.zeroize();
        }
        receipt
    }

    fn admit(&self, generation: u64, line: &str) -> Result<(), Error> {
        let mut state = self.state.lock().unwrap();
        if generation != state.generation {
            return Err(Error::Teamspeak(BLOCKED.into()));
        }
        let State {
            pending,
            last_code,
            unsettled,
            ..
        } = &mut *state;
        let Some(pending) = pending else {
            return Err(Error::Teamspeak(BLOCKED.into()));
        };
        let code = line
            .strip_prefix(pending.command.as_str())
            .and_then(|suffix| suffix.strip_prefix(" return_code="))
            .filter(|code| !code.starts_with('0') && code.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|code| code.parse::<i32>().ok())
            .filter(|&code| code > *last_code);
        match (pending.phase, code) {
            (Phase::Armed, Some(code)) => {
                *last_code = code;
                // The SDK can retain a tracker slot after cancellation or
                // timeout. Bound how many text sends can leave one behind.
                *unsettled += 1;
                pending.phase = Phase::Passed;
                Ok(())
            }
            (Phase::Passed, Some(code)) => {
                *last_code = code;
                pending.phase = Phase::BlockedRetry;
                Err(Error::Teamspeak(RETRY_BLOCKED.into()))
            }
            _ => {
                pending.phase = Phase::Invalid;
                Err(Error::Teamspeak(BLOCKED.into()))
            }
        }
    }
}

struct Scope<'a>(&'a Gate);

impl Drop for Scope<'_> {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().pending = None;
    }
}

impl CommandMiddleware for Gate {
    fn wrap(&self, next: Handler) -> Handler {
        let gate = self.clone();
        Arc::new(move |line| {
            if line.split_ascii_whitespace().next() != Some("sendtextmessage") {
                return next(line);
            }
            let mut line = Zeroizing::new(line);
            let generation = gate.state.lock().unwrap().generation;
            let gate = gate.clone();
            let next = Arc::clone(&next);
            Box::pin(async move {
                gate.admit(generation, line.as_str())?;
                next(std::mem::take(&mut *line)).await
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::{pending, ready};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll, Waker};

    const LINE: &str = r"sendtextmessage targetmode=2 msg=synthetic\sreturn_code=99";

    fn command() -> Arc<Zeroizing<String>> {
        Arc::new(Zeroizing::new(LINE.to_owned()))
    }

    fn frame(code: i32) -> String {
        format!("{LINE} return_code={code}")
    }

    fn fixture() -> (Gate, Handler, Arc<AtomicUsize>) {
        let gate = Gate::default();
        let submissions = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&submissions);
        let handler = gate.wrap(Arc::new(move |_| {
            seen.fetch_add(1, Ordering::Relaxed);
            Box::pin(ready(Ok(())))
        }));
        (gate, handler, submissions)
    }

    #[tokio::test]
    async fn consecutive_identical_text_commands_have_distinct_correlations() {
        let (gate, handler, submissions) = fixture();
        assert!(handler("clientinit".into()).await.is_ok());
        assert!(handler(frame(1)).await.is_err());
        for code in [1, 2] {
            let result = gate
                .execute(command(), async { handler(frame(code)).await })
                .await;
            assert_eq!(result, Receipt::Accepted);
            assert!(gate.state.lock().unwrap().pending.is_none());
        }
        assert_eq!(submissions.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn replay_or_missing_correlation_cannot_produce_acceptance() {
        let (gate, handler, submissions) = fixture();
        let result = gate
            .execute(command(), async {
                handler(frame(3)).await?;
                assert!(handler(frame(3)).await.is_err());
                Ok(())
            })
            .await;
        assert_eq!(result, Receipt::Unknown);

        for invalid in [
            LINE,
            "sendtextmessage targetmode=2 msg=wrong return_code=4",
            "sendtextmessage targetmode=1 msg=wrong return_code=4",
            &format!("{LINE} return_code=4 return_code=5"),
        ] {
            let result = gate
                .execute(command(), async {
                    assert!(handler(invalid.into()).await.is_err());
                    Ok(())
                })
                .await;
            assert_eq!(result, Receipt::Unknown);
        }
        assert_eq!(
            gate.execute(command(), ready(Ok(()))).await,
            Receipt::Unknown
        );
        assert_eq!(submissions.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn sdk_flood_retry_cannot_reach_the_next_handler() {
        let (gate, handler, submissions) = fixture();
        let result = gate
            .execute(command(), async {
                handler(frame(4)).await?;
                // Model the second exec handler call after the SDK's flood hold.
                handler(frame(5)).await
            })
            .await;
        assert_eq!(result, Receipt::Refused { code: Some(524) });
        let result = gate
            .execute(command(), async {
                handler(frame(6)).await?;
                assert!(handler(frame(7)).await.is_err());
                Ok(())
            })
            .await;
        assert_eq!(result, Receipt::Unknown);
        assert_eq!(submissions.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn returned_flood_refusal_keeps_a_pause_for_later_text() {
        let (gate, handler, submissions) = fixture();
        let result = gate
            .execute(command(), async {
                handler(frame(1)).await?;
                Err(Error::ServerError {
                    id: "524".into(),
                    server_message: "refused".into(),
                    extra_message: Some("please wait 60 seconds".into()),
                })
            })
            .await;
        assert_eq!(result, Receipt::Refused { code: Some(524) });
        assert_eq!(
            gate.execute(command(), async { handler(frame(2)).await })
                .await,
            Receipt::Unknown,
        );
        assert!(handler("clientupdate".into()).await.is_ok());
        assert_eq!(submissions.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn cancellation_clears_text_and_retires_the_old_authorization() {
        let (gate, handler, submissions) = fixture();
        let text = command();
        let mut late = None;
        let mut first = Box::pin(gate.execute(Arc::clone(&text), async {
            handler(frame(1)).await?;
            late = Some(handler(frame(2)));
            pending::<Result<(), Error>>().await
        }));
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(first.as_mut().poll(&mut cx), Poll::Pending);
        drop(first);
        assert!(gate.state.lock().unwrap().pending.is_none());
        assert_eq!(Arc::strong_count(&text), 1);
        assert!(handler(frame(1)).await.is_err());

        let result = gate
            .execute(text, async {
                assert!(late.take().unwrap().await.is_err());
                handler(frame(3)).await
            })
            .await;
        assert_eq!(result, Receipt::Accepted);
        assert_eq!(submissions.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn consecutive_unsettled_submissions_are_bounded() {
        let (gate, handler, submissions) = fixture();
        for code in 1..=MAX_UNSETTLED as i32 + 1 {
            let result = gate
                .execute(command(), async {
                    handler(frame(code)).await?;
                    Err(Error::NotConnected)
                })
                .await;
            assert_eq!(result, Receipt::Unknown);
        }
        assert_eq!(submissions.load(Ordering::Relaxed), MAX_UNSETTLED);
    }
}
