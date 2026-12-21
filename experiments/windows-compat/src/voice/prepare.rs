//! Local lab only. Each participant checks its own effective permission before
//! the harness compares both policies and releases the synthetic sources.
use super::{
    PairGate, SpeechIo, SpeechSessionError, SpeechSessionGrant,
    session::{SpeechReservation, run_reserved},
};
use crate::{
    connection::Mute,
    lab_policy::{Placement, SpeechPolicy},
    projection::project,
};
use std::{
    future::poll_fn,
    num::{NonZeroU16, NonZeroU64},
    sync::{Arc, Weak},
    task::Poll,
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout, timeout_at};
use ts6_codec_probe::track::Track;
use tsclient_rs::{ClientInfo, ClientUpdateProperties};
use zeroize::Zeroizing;

const TALK: &str = "i_client_talk_power";
const CHECK_INTERVAL: Duration = Duration::from_millis(20);

pub struct Pair<'a> {
    pub placement: &'a Placement<'a>,
    pub peer: (NonZeroU16, &'a str),
    pub gate: Arc<PairGate>,
    pub deadline: Instant,
}

pub struct Prepared<'a> {
    reservation: Option<SpeechReservation>,
    pair: Pair<'a>,
    local: (NonZeroU16, Zeroizing<String>),
    room: NonZeroU64,
    talk: i32,
    policy: SpeechPolicy,
    revision: u64,
}

type Result<T> = std::result::Result<T, SpeechSessionError>;
use SpeechSessionError::{Deadline, Scope};

impl<'a> Pair<'a> {
    /// Call only after independent peer proof, while both inputs are muted.
    pub async fn prepare(self) -> Result<Prepared<'a>> {
        if !self.placement.owns_speech_dispatch() {
            return Err(Scope);
        }
        let reservation = SpeechReservation::claim(&self.gate)?;
        let client = self.placement.client();
        let slot = self.placement.current_local_slot().ok_or(Scope)?;
        let room = NonZeroU64::new(client.channel_id()).ok_or(Scope)?;
        let local = (
            u16::try_from(slot)
                .ok()
                .and_then(NonZeroU16::new)
                .ok_or(Scope)?,
            Zeroizing::new(client.uid()),
        );
        let revision = client.view_revision();
        if !self.placement.current_muted_loopback()
            || !self.gate.admit()
            || Instant::now() >= self.deadline
        {
            return Err(Scope);
        }
        let gate = Arc::downgrade(&self.gate);
        client.on_own_permissions_changed(Arc::new(move |_| latch_scope_loss(&gate)));
        // The peer's expected input change advances the SDK revision. Latch
        // membership and channel changes separately from normal retirement.
        let gate = Arc::downgrade(&self.gate);
        let scope_lost = Arc::new(move |_| latch_scope_loss(&gate));
        client.on_client_enter(scope_lost.clone());
        client.on_client_leave(scope_lost.clone());
        client.on_client_moved(scope_lost.clone());
        client.on_channel_edited(scope_lost.clone());
        client.on_channel_deleted(scope_lost.clone());
        // Invalidate on every delivered server snapshot, including refreshes.
        client.on_server_info_updated(scope_lost);
        let permission = timeout_at(self.deadline.into(), client.get_own_permission(TALK))
            .await
            .map_err(|_| Deadline)?
            .map_err(|_| Scope)?;
        let (policy, rows) = self
            .placement
            .speech_policy_view(
                room,
                [(local.0, local.1.as_str()), self.peer],
                (permission.name.as_str(), permission.value),
            )
            .map_err(|_| Scope)?;
        if revision != client.view_revision()
            || !self.gate.admit()
            || !rows.iter().all(|row| row.input_muted == Some(true))
            || !outputs_unmuted(&rows)
        {
            return Err(Scope);
        }
        Ok(Prepared {
            reservation: Some(reservation),
            pair: self,
            local,
            room,
            talk: permission.value,
            policy,
            revision,
        })
    }
}

impl Prepared<'_> {
    pub fn fingerprint(&self) -> [u8; 32] {
        self.policy.fingerprint()
    }

    fn current(&self) -> Result<Vec<ClientInfo>> {
        if Instant::now() >= self.pair.deadline {
            return Err(Deadline);
        }
        let rows = self.policy_rows()?;
        self.pair.gate.admit().then_some(rows).ok_or(Scope)
    }

    fn policy_rows(&self) -> Result<Vec<ClientInfo>> {
        if !self.pair.placement.owns_speech_dispatch() {
            return Err(Scope);
        }
        let (policy, rows) = self
            .pair
            .placement
            .speech_policy_view(
                self.room,
                [(self.local.0, self.local.1.as_str()), self.pair.peer],
                (TALK, self.talk),
            )
            .map_err(|_| Scope)?;
        (self.policy == policy).then_some(rows).ok_or(Scope)
    }

    /// Publish this endpoint's fingerprint only on first poll of the barrier.
    /// The peer fingerprint comes from the other process via the private
    /// harness. Keep polling through mute restoration, even on cancellation.
    pub async fn run<R>(
        mut self,
        peer_policy: impl Future<Output = Result<[u8; 32]>>,
        handle: NonZeroU64,
        mute: &Mute,
        track: Track,
        pump: impl AsyncFnOnce(&mut dyn SpeechIo) -> Result<R>,
        both_released: impl Future<Output = Result<()>>,
    ) -> Result<(R, usize)> {
        let reservation = self.reservation.take().ok_or(Scope)?;
        let pair = &self.pair;
        let client = pair.placement.client();
        if !pair.placement.owns_speech_dispatch()
            || !pair.placement.current_muted_loopback()
            || client.view_revision() != self.revision
            || !pair.gate.admit()
            || Instant::now() >= pair.deadline
        {
            pair.gate.revoke();
            return Err(Scope);
        }
        let admitted = || self.policy_rows().is_ok() && pair.gate.admit();
        let released = || self.policy_rows().is_ok() && pair.gate.revoked_and_idle();
        let run = async {
            if while_current(pair.deadline, admitted, peer_policy).await? != self.fingerprint() {
                return Err(Scope);
            }
            // Only memory-backed generated input and output are attached.
            while_current(pair.deadline, admitted, async {
                let update = unmute_properties(&self.current()?)?;
                client.update_client(&update).await.map_err(|_| Scope)
            })
            .await?;
            loop {
                let rows = self.current()?;
                if rows.iter().all(super::session::speech_online) {
                    break;
                }
                sleep(CHECK_INTERVAL).await;
            }
            let projection = project(client, handle).map_err(|_| Scope)?;
            let grant = SpeechSessionGrant {
                peer_slot: pair.peer.0,
                peer_uid: pair.peer.1,
                agreed_policy: self.policy,
                effective_talk: (TALK, self.talk),
                gate: pair.gate.clone(),
                deadline: pair.deadline,
            };
            let done =
                run_reserved(&projection, pair.placement, grant, track, pump, reservation).await?;
            // run_reserved retires with the gate revoked. Wait for the peer
            // while the agreed policy and that clean retirement still hold.
            while_current(pair.deadline, released, both_released).await?;
            Ok(done)
        };
        restore_after(&pair.gate, released, run, async {
            if !pair.placement.owns_speech_dispatch() {
                return Err(Scope);
            }
            let restored = timeout(
                Duration::from_secs(4),
                mute.observe(client, self.local.0.get().into(), self.room, |_| {}),
            )
            .await;
            if !matches!(restored, Ok(Ok(()))) || !pair.placement.current_muted_loopback() {
                return Err(SpeechSessionError::Retire(crate::native::Error::Teardown));
            }
            Ok(())
        })
        .await
    }
}

fn latch_scope_loss(gate: &Weak<PairGate>) {
    if let Some(gate) = gate.upgrade() {
        gate.permissions_changed();
    }
}

fn outputs_unmuted(rows: &[ClientInfo]) -> bool {
    rows.iter().all(|row| row.output_muted == Some(false))
}

fn unmute_properties(rows: &[ClientInfo]) -> Result<ClientUpdateProperties> {
    outputs_unmuted(rows)
        .then(|| ClientUpdateProperties {
            input_muted: Some(false),
            input_hardware: Some(true),
            output_hardware: Some(true),
            ..Default::default()
        })
        .ok_or(Scope)
}

async fn while_current<T>(
    deadline: Instant,
    current: impl Fn() -> bool,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    let mut work = std::pin::pin!(work);
    let checked = poll_fn(|cx| {
        if !current() {
            return Poll::Ready(Err(Scope));
        }
        let result = work.as_mut().poll(cx);
        if !current() {
            return Poll::Ready(Err(Scope));
        }
        result
    });
    tokio::select! {
        biased;
        // A pending operation may not wake when the policy or gate changes.
        () = async {
            while current() {
                sleep(CHECK_INTERVAL).await;
            }
        } => Err(Scope),
        result = timeout_at(deadline.into(), checked) => result.map_err(|_| Deadline)?,
    }
}

async fn restore_after<T>(
    gate: &PairGate,
    released: impl FnOnce() -> bool,
    run: impl Future<Output = Result<T>>,
    restore: impl Future<Output = Result<()>>,
) -> Result<T> {
    let result = run.await;
    gate.revoke();
    restore.await?;
    let done = result?;
    released().then_some(done).ok_or(Scope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, future::pending};
    use tsclient_rs::{Client, generate_identity};

    #[tokio::test]
    async fn normal_client_cannot_reserve_speech_preparation() {
        let client = Client::new(
            generate_identity(8),
            String::from("127.0.0.1:9987"),
            String::from("synthetic"),
            Default::default(),
        );
        let placement = Placement::direct(&client, "synthetic", NonZeroU64::MIN);
        let gate = Arc::new(PairGate::default());
        let pair = Pair {
            placement: &placement,
            peer: (NonZeroU16::MIN, "peer"),
            gate: gate.clone(),
            deadline: Instant::now() + Duration::from_secs(1),
        };
        assert!(matches!(pair.prepare().await, Err(Scope)));
        // Dropping a claimed reservation would revoke this gate.
        assert!(gate.admit());
    }

    #[tokio::test]
    async fn pending_unmute_and_release_restore_mute_on_scope_loss() {
        for (retired, policy_loss) in [(false, false), (true, false), (true, true)] {
            let gate = PairGate::default();
            if retired {
                gate.revoke();
            }
            let policy_matches = Cell::new(true);
            let released = || policy_matches.get() && gate.revoked_and_idle();
            let current = || if retired { released() } else { gate.admit() };
            let muted = Cell::new(true);
            let deadline = Instant::now() + Duration::from_secs(60);
            let wait = while_current(deadline, current, async {
                muted.set(false);
                pending::<Result<()>>().await
            });
            let restore = async {
                assert!(!muted.replace(true));
                Ok(())
            };
            let withdraw = async {
                assert!(!muted.get());
                if policy_loss {
                    policy_matches.set(false);
                } else {
                    gate.permissions_changed();
                }
            };
            let (result, ()) = timeout(Duration::from_secs(2), async {
                tokio::join!(biased; restore_after(&gate, released, wait, restore), withdraw)
            })
            .await
            .expect("mute restoration should not wait for the admission deadline");
            assert_eq!(result, Err(Scope));
            assert!(muted.get());
        }
    }

    #[tokio::test]
    async fn withdrawal_as_unmute_completes_blocks_speech() {
        let gate = PairGate::default();
        let deadline = Instant::now() + Duration::from_secs(1);
        let result = while_current(deadline, || gate.admit(), async {
            gate.permissions_changed();
            Ok(())
        })
        .await;
        assert_eq!(result, Err(Scope));
    }

    #[test]
    fn unmute_preserves_output_mute_and_accepts_the_peers_input_transition() {
        let mut rows = [Some(true), Some(false)].map(|input_muted| ClientInfo {
            input_muted,
            output_muted: Some(false),
            ..Default::default()
        });
        let update = unmute_properties(&rows).unwrap();
        assert_eq!(update.input_muted, Some(false));
        assert_eq!(update.output_muted, None);
        for (index, output_muted) in [(0, Some(true)), (1, Some(true)), (0, None), (1, None)] {
            rows[index].output_muted = output_muted;
            assert!(matches!(unmute_properties(&rows), Err(Scope)));
            rows[index].output_muted = Some(false);
        }
    }

    #[tokio::test]
    async fn only_clean_retirement_and_restoration_can_succeed() {
        enum Withdrawal {
            None,
            Release,
            Restore,
            PolicyLost,
            Reverted,
        }
        use Withdrawal::*;
        for withdrawal in [None, Release, Restore, PolicyLost, Reverted] {
            let gate = Arc::new(PairGate::default());
            let listener_gate = Arc::downgrade(&gate);
            let restored = Cell::new(false);
            let policy_matches = Cell::new(true);
            let released = || policy_matches.get() && gate.revoked_and_idle();
            let deadline = Instant::now() + Duration::from_secs(1);
            let run = async {
                gate.revoke();
                while_current(deadline, released, async {
                    tokio::task::yield_now().await;
                    if matches!(withdrawal, Release) {
                        latch_scope_loss(&listener_gate);
                    }
                    Ok(7)
                })
                .await
            };
            let restore = async {
                assert!(!gate.admit());
                tokio::task::yield_now().await;
                match withdrawal {
                    Restore => latch_scope_loss(&listener_gate),
                    PolicyLost => policy_matches.set(false),
                    Reverted => {
                        policy_matches.set(false);
                        tokio::task::yield_now().await;
                        policy_matches.set(true);
                        // The notification can be delivered after the policy reverts.
                        latch_scope_loss(&listener_gate);
                    }
                    _ => {}
                }
                restored.set(true);
                Ok(())
            };
            let result = restore_after(&gate, released, run, restore).await;
            assert!(restored.get());
            assert_eq!(
                result,
                if matches!(withdrawal, None) {
                    Ok(7)
                } else {
                    Err(Scope)
                }
            );
        }
    }
}
