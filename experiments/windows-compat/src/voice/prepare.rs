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
    sync::Arc,
    task::Poll,
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout, timeout_at};
use ts6_codec_probe::track::Track;
use tsclient_rs::ClientUpdateProperties;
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
    /// Call only after independent peer proof, while both rows are muted.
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
        client.on_own_permissions_changed(Arc::new(move |_| {
            if let Some(gate) = gate.upgrade() {
                gate.permissions_changed()
            }
        }));
        // The other endpoint's expected mute change advances the SDK revision
        // during the barrier. Latch membership loss even if it is later undone.
        let gate = Arc::downgrade(&self.gate);
        let revoke = Arc::new(move |_| {
            if let Some(gate) = gate.upgrade() {
                gate.revoke()
            }
        });
        client.on_client_enter(revoke.clone());
        client.on_client_leave(revoke.clone());
        client.on_client_moved(revoke.clone());
        client.on_channel_edited(revoke.clone());
        client.on_channel_deleted(revoke);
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

    fn current(&self) -> Result<Vec<tsclient_rs::ClientInfo>> {
        if Instant::now() >= self.pair.deadline {
            return Err(Deadline);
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
        if self.policy != policy || !self.pair.gate.admit() {
            return Err(Scope);
        }
        Ok(rows)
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
        let run = async {
            if timeout_at(pair.deadline.into(), peer_policy)
                .await
                .map_err(|_| Deadline)??
                != self.fingerprint()
            {
                return Err(Scope);
            }
            self.current()?;
            // Only memory-backed generated input and output are attached.
            unmute_while_admitted(&pair.gate, pair.deadline, async {
                if !pair.placement.owns_speech_dispatch() {
                    return Err(Scope);
                }
                client
                    .update_client(&ClientUpdateProperties {
                        input_muted: Some(false),
                        output_muted: Some(false),
                        input_hardware: Some(true),
                        output_hardware: Some(true),
                        ..Default::default()
                    })
                    .await
                    .map_err(|_| Scope)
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
            // Both sessions must retire before changing either SDK mute row.
            timeout_at(pair.deadline.into(), both_released)
                .await
                .map_err(|_| Deadline)??;
            Ok(done)
        };
        restore_after(&pair.gate, run, async {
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

async fn unmute_while_admitted(
    gate: &PairGate,
    deadline: Instant,
    update: impl Future<Output = Result<()>>,
) -> Result<()> {
    let mut update = std::pin::pin!(update);
    let checked = poll_fn(|cx| {
        if !gate.admit() {
            return Poll::Ready(Err(Scope));
        }
        let result = update.as_mut().poll(cx);
        if !gate.admit() {
            return Poll::Ready(Err(Scope));
        }
        result
    });
    tokio::select! {
        biased;
        // The SDK update may stay pending without waking on gate loss.
        () = async {
            while gate.admit() {
                sleep(CHECK_INTERVAL).await;
            }
        } => Err(Scope),
        result = timeout_at(deadline.into(), checked) => result.map_err(|_| Deadline)?,
    }
}

async fn restore_after<T>(
    gate: &PairGate,
    run: impl Future<Output = Result<T>>,
    restore: impl Future<Output = Result<()>>,
) -> Result<T> {
    let result = run.await;
    gate.revoke();
    restore.await?;
    let done = result?;
    // Normal retirement has already revoked the gate. Permission withdrawal
    // stays latched across the release barrier and SDK mute restoration.
    gate.revoked_and_idle().then_some(done).ok_or(Scope)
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
    async fn withdrawal_during_pending_unmute_restores_mute_promptly() {
        let gate = PairGate::default();
        let muted = Cell::new(true);
        let deadline = Instant::now() + Duration::from_secs(60);
        let unmute = unmute_while_admitted(&gate, deadline, async {
            muted.set(false);
            pending().await
        });
        let restore = async {
            assert!(!muted.replace(true));
            Ok(())
        };
        let withdraw = async {
            assert!(!muted.get());
            gate.permissions_changed();
        };
        let (result, ()) = timeout(Duration::from_secs(2), async {
            tokio::join!(biased; restore_after(&gate, unmute, restore), withdraw)
        })
        .await
        .expect("mute restoration should not wait for the update deadline");
        assert_eq!(result, Err(Scope));
        assert!(muted.get());
    }

    #[tokio::test]
    async fn withdrawal_as_unmute_completes_blocks_speech() {
        let gate = PairGate::default();
        let deadline = Instant::now() + Duration::from_secs(1);
        let result = unmute_while_admitted(&gate, deadline, async {
            gate.permissions_changed();
            Ok(())
        })
        .await;
        assert_eq!(result, Err(Scope));
    }

    #[tokio::test]
    async fn only_clean_retirement_and_restoration_can_succeed() {
        enum Withdrawal {
            None,
            Release,
            Restore,
        }
        for withdrawal in [Withdrawal::None, Withdrawal::Release, Withdrawal::Restore] {
            let gate = PairGate::default();
            let restored = Cell::new(false);
            let run = async {
                gate.revoke();
                tokio::task::yield_now().await;
                if matches!(withdrawal, Withdrawal::Release) {
                    gate.permissions_changed();
                }
                Ok(7)
            };
            let restore = async {
                assert!(!gate.admit());
                tokio::task::yield_now().await;
                if matches!(withdrawal, Withdrawal::Restore) {
                    gate.permissions_changed();
                }
                restored.set(true);
                Ok(())
            };
            let result = restore_after(&gate, run, restore).await;
            assert!(restored.get());
            assert_eq!(
                result,
                if matches!(withdrawal, Withdrawal::None) {
                    Ok(7)
                } else {
                    Err(Scope)
                }
            );
        }
    }
}
