//! Exercise the public owner up to the bind boundary without opening sockets.
use super::*;
use crate::flow::{Cause, Config, Flow, FlowError, Stage};
use std::time::Duration;
use ts6_session::transport::init1::ClientBuild;

const FIRST: Attempt = Attempt {
    server: NonZeroU64::MIN,
    epoch: NonZeroU64::MIN,
};

fn endpoint() -> SocketAddr {
    ([127, 0, 0, 1], 57001).into()
}

fn sample(attempt: Attempt, endpoint: SocketAddr) -> ActiveSetup {
    ActiveSetup {
        attempt,
        endpoint,
        unix_seconds: NOW,
    }
}

fn config<'a>(
    build: &'a ClientBuild<'a>,
    active: &'a dyn Fn() -> Option<ActiveSetup>,
    approve: &'a dyn Fn(Attempt, SocketAddr) -> Option<[u8; 4]>,
) -> Config<'a> {
    Config {
        endpoint: endpoint(),
        build,
        inputs: Inputs {
            first_id: FIRST_ID,
            placeholder_key: KEY,
            placeholder_nonce: NONCE,
            pin: &[1],
            authorized_root: &[2; 32],
        },
        acks: AckConfig {
            first_ack_id: u16::MAX,
            client_id: 0x231,
        },
        active,
        approve,
    }
}

#[test]
fn expiry_during_the_final_activation_sample_cannot_publish_a_stage() {
    let ms = Cell::new(0);
    let samples = Cell::new(0);
    let build = build();
    let active = || {
        samples.set(samples.get() + 1);
        if samples.get() == 2 {
            ms.set(10);
        }
        Some(sample(FIRST, endpoint()))
    };
    let mut flow = Flow::new(config(&build, &active, &|_, _| None), FIRST, Time(&ms), 10);
    assert_eq!(
        flow.poll(),
        Poll::Ready(Err(FlowError {
            stage: Stage::Resolve,
            cause: Cause::Transport(ts6_session::transport::Failure::Timeout),
        }))
    );
}

#[test]
fn withdrawal_during_resolver_timeout_prevents_retry() {
    #[derive(Clone)]
    struct Withdraw<'a>(&'a Cell<usize>);
    impl ts6_session::ports::Clock for Withdraw<'_> {
        fn now_ms(&self) -> u64 {
            self.0.set(self.0.get() + 1);
            if self.0.get() < 3 {
                0
            } else {
                10
            }
        }
    }
    let reads = Cell::new(0);
    let build = build();
    let active = || (reads.get() < 3).then(|| sample(FIRST, endpoint()));
    let mut flow = Flow::new(
        config(&build, &active, &|_, _| None),
        FIRST,
        Withdraw(&reads),
        10,
    );
    assert_eq!(
        flow.poll(),
        Poll::Ready(Err(FlowError {
            stage: Stage::Resolve,
            cause: Cause::Cancelled,
        }))
    );
    assert!(flow.retry(DEADLINE).is_none());
}

#[test]
fn preview_is_exact_and_approval_is_required_before_bind() {
    let build = build();
    let ms = Cell::new(0);
    let calls = Cell::new(0);
    let approve = |id, addr| {
        assert_eq!((id, addr), (FIRST, endpoint()));
        calls.set(calls.get() + 1);
        None
    };
    let cfg = config(&build, &|| Some(sample(FIRST, endpoint())), &approve);
    let mut flow = Flow::new(cfg, FIRST, Time(&ms), DEADLINE);
    assert!(flow.poll().is_pending());
    assert_eq!(flow.stage(), Stage::Approve);
    assert_eq!(calls.get(), 0);
    assert_eq!(
        flow.poll(),
        Poll::Ready(Err(FlowError {
            stage: Stage::Approve,
            cause: Cause::ApprovalDenied
        }))
    );
    assert!(flow.retry(DEADLINE).is_none());
    assert!(matches!(
        flow.poll(),
        Poll::Ready(Err(FlowError {
            cause: Cause::Transport(Failure::InvalidState),
            ..
        }))
    ));
    assert_eq!(calls.get(), 1);
}

#[test]
fn rejects_other_routes_and_empty_pin_before_approval() {
    let build = build();
    let ms = Cell::new(0);
    let deny = |_, _| panic!("unexpected approval");
    for addr in [
        ([192, 0, 2, 1], 57001).into(),
        ([127, 0, 0, 1], 0).into(),
        ([127, 0, 0, 2], 57001).into(),
        (std::net::Ipv6Addr::LOCALHOST, 57001).into(),
    ] {
        let active = || Some(sample(FIRST, addr));
        let mut cfg = config(&build, &active, &deny);
        cfg.endpoint = addr;
        let mut flow = Flow::new(cfg, FIRST, Time(&ms), DEADLINE);
        assert_eq!(
            flow.poll(),
            Poll::Ready(Err(FlowError {
                stage: Stage::Resolve,
                cause: Cause::Transport(Failure::Endpoint)
            }))
        );
        assert!(flow.retry(DEADLINE).is_none());
    }
    let mut cfg = config(&build, &|| Some(sample(FIRST, endpoint())), &deny);
    cfg.inputs.pin = &[];
    let mut flow = Flow::new(cfg, FIRST, Time(&ms), DEADLINE);
    assert_eq!(
        flow.poll(),
        Poll::Ready(Err(FlowError {
            stage: Stage::Resolve,
            cause: Cause::Proof(Error::MissingPin)
        }))
    );
}

#[test]
fn deadline_spans_approval_retry_repeats_preview_and_cancel_is_final() {
    let build = build();
    let ms = Cell::new(500);
    let current = Cell::new(FIRST);
    let calls = Cell::new(0);
    let active = || Some(sample(current.get(), endpoint()));
    let approve = |id, addr| {
        assert_eq!((id, addr), (current.get(), endpoint()));
        calls.set(calls.get() + 1);
        ms.set(510);
        Some([calls.get(); 4])
    };
    let mut flow = Flow::new(config(&build, &active, &approve), FIRST, Time(&ms), 10);
    assert!(flow.retry(DEADLINE).is_none());
    assert_eq!(flow.poll_after(), Duration::from_millis(2));
    assert!(flow.poll().is_pending());
    ms.set(509);
    assert_eq!(flow.poll_after(), Duration::from_millis(1));
    assert_eq!(
        flow.poll(),
        Poll::Ready(Err(FlowError {
            stage: Stage::Approve,
            cause: Cause::Transport(Failure::Timeout)
        }))
    );
    assert_eq!(flow.poll_after(), Duration::ZERO);
    let next = flow.retry(10).expect("explicit retry");
    assert_eq!(next.server, FIRST.server);
    assert_eq!(next.epoch.get(), 2);
    current.set(next);
    assert_eq!(flow.stage(), Stage::Resolve);
    assert!(flow.poll().is_pending());
    assert_eq!(flow.stage(), Stage::Approve);
    assert!(flow.poll().is_pending());
    assert_eq!(calls.get(), 2);
    assert_eq!(flow.stage(), Stage::Bind);
    flow.cancel();
    flow.cancel();
    assert_eq!(
        flow.poll(),
        Poll::Ready(Err(FlowError {
            stage: Stage::Bind,
            cause: Cause::Cancelled
        }))
    );
    assert!(flow.retry(DEADLINE).is_none());
}

#[test]
fn retry_rejects_stale_owner_and_never_wraps() {
    let build = build();
    let ms = Cell::new(0);
    for epoch in [NonZeroU64::MIN, NonZeroU64::MAX] {
        let id = Attempt { epoch, ..FIRST };
        let active = || Some(sample(id, endpoint()));
        let mut flow = Flow::new(config(&build, &active, &|_, _| None), id, Time(&ms), 0);
        assert_eq!(
            flow.poll(),
            Poll::Ready(Err(FlowError {
                stage: Stage::Resolve,
                cause: Cause::Transport(Failure::Timeout)
            }))
        );
        if epoch == NonZeroU64::MIN {
            assert!(flow.retry(10).is_some());
            assert_eq!(
                flow.poll(),
                Poll::Ready(Err(FlowError {
                    stage: Stage::Resolve,
                    cause: Cause::Transport(Failure::Stale)
                }))
            );
        }
        assert!(flow.retry(10).is_none());
    }
}

#[test]
fn withdrawal_during_approval_cannot_reach_bind() {
    let build = build();
    let ms = Cell::new(0);
    let live = Cell::new(true);
    let active = || live.get().then(|| sample(FIRST, endpoint()));
    let approve = |_, _| {
        live.set(false);
        Some(RANDOM)
    };
    let mut flow = Flow::new(
        config(&build, &active, &approve),
        FIRST,
        Time(&ms),
        DEADLINE,
    );
    assert!(flow.poll().is_pending());
    assert_eq!(
        flow.poll(),
        Poll::Ready(Err(FlowError {
            stage: Stage::Approve,
            cause: Cause::Cancelled
        }))
    );
    assert!(flow.retry(DEADLINE).is_none());
}

#[test]
fn only_socket_loss_and_timeout_are_recoverable() {
    let error = |cause| FlowError {
        stage: Stage::Agreement,
        cause,
    };
    for cause in [
        Cause::Proof(Error::PinMismatch),
        Cause::Proof(Error::InvalidSignature),
        Cause::Proof(Error::SetupExpiredOrChanged),
        Cause::Transport(Failure::Protocol),
        Cause::Transport(Failure::TrustChanged),
        Cause::Transport(Failure::Stale),
        Cause::Cancelled,
        Cause::ApprovalDenied,
    ] {
        assert!(!error(cause).recoverable());
    }
    for cause in [Failure::Lost, Failure::Timeout] {
        assert!(error(Error::Init1(cause).into()).recoverable());
    }
}
