//! Display evidence at the foreground welcome commit.

use super::{visible::VisibleRoom, Current, Error as LoginError, Login, Port};
use std::{cell::RefCell, num::NonZeroU64};
use ts6_peer_proof::Ts6Self;
use ts6_session::{
    control::{Control, Phase, Snapshot},
    ports::{AudioSource, Clock},
    transport::{
        welcome::mute::{self, MuteBinding, SelfMute},
        Backend, Driver,
    },
};

/// Presence confirms the committed tree, own placement and closed local mic.
/// The count covers other regular occupants visible in the same observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WelcomeEvidence {
    pub observed_other_regular_occupants: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Busy,
    Binding(mute::Error),
    Login(LoginError),
}

impl<P: Port, F: FnMut() -> Option<Current>> Login<P, F> {
    /// Prepare the binding on the driver's accepted welcome. Call in the same
    /// serialized turn as successful Control admission, with the self proof
    /// from this login. The returned binding remains usable by the mute flow.
    pub fn post_welcome_evidence<B: Backend, C: Clock>(
        &mut self,
        driver: &RefCell<Driver<B, C>>,
        control: &Control<&RefCell<Driver<B, C>>, impl AudioSource, impl Clock>,
        binding: MuteBinding,
        expected: &Ts6Self,
    ) -> Result<(SelfMute, Option<WelcomeEvidence>), Error> {
        // Keep the Driver's accepted context and sequence stable during sampling.
        let driver = driver.try_borrow().map_err(|_| Error::Busy)?;
        let snapshot = control.snapshot();
        let bound = binding
            .bind(&driver, snapshot.context)
            .map_err(Error::Binding)?;
        let active = self
            .active
            .as_ref()
            .ok_or(Error::Login(LoginError::Closed))?;
        let Some(sequence) = bound.last_sequence().filter(|sequence| {
            sequence.get() == active.last_sequence && bound.belongs_to(&active.welcome)
        }) else {
            return Ok((bound, None));
        };

        let evidence =
            project(snapshot, sequence, || self.visible_room(expected)).map_err(Error::Login)?;
        Ok((bound, evidence))
    }
}

fn project(
    snapshot: Snapshot,
    sequence: NonZeroU64,
    observe: impl FnOnce() -> Result<Option<VisibleRoom>, LoginError>,
) -> Result<Option<WelcomeEvidence>, LoginError> {
    let Some(channel) = snapshot.view.channel else {
        return Ok(None);
    };
    if snapshot.view.phase != Phase::Ready || snapshot.view.microphone_open {
        return Ok(None);
    }

    Ok(observe()?
        .filter(|sample| sample.sequence == sequence && sample.channel == channel)
        .map(|sample| WelcomeEvidence {
            observed_other_regular_occupants: sample.observed_others,
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ts6_session::{
        control::Context,
        ports::mock::{FakeClock, MockAudio, MockKey, MockTransport},
    };

    fn id(value: u64) -> NonZeroU64 {
        NonZeroU64::new(value).unwrap()
    }

    fn placed() -> Snapshot {
        let candidate = Context::new(id(1), id(2), id(3));
        let keys = MockKey {
            server: candidate.server,
            identity: candidate.identity,
            locked: false,
        };
        Control::ready(
            candidate,
            id(4),
            &keys,
            MockTransport::default(),
            MockAudio::default(),
            FakeClock::default(),
        )
        .ok()
        .unwrap()
        .snapshot()
    }

    #[test]
    fn unavailable_and_zero_visible_others_are_distinct() {
        let snapshot = placed();
        assert_eq!(project(snapshot, id(7), || Ok(None)), Ok(None));
        for count in [0, 2] {
            assert_eq!(
                project(snapshot, id(7), || Ok(Some(VisibleRoom {
                    channel: id(4),
                    sequence: id(7),
                    observed_others: count,
                }))),
                Ok(Some(WelcomeEvidence {
                    observed_other_regular_occupants: count,
                }))
            );
        }
    }

    #[test]
    fn requires_the_current_sequence_and_channel() {
        let snapshot = placed();
        for (channel, sequence) in [(id(5), id(7)), (id(4), id(6)), (id(4), id(8))] {
            assert_eq!(
                project(snapshot, id(7), || Ok(Some(VisibleRoom {
                    channel,
                    sequence,
                    observed_others: 2,
                }))),
                Ok(None)
            );
        }
    }

    #[test]
    fn samples_only_while_placed_ready_and_actually_muted() {
        let snapshot = placed();
        let mut unplaced = snapshot;
        unplaced.view.channel = None;
        let mut reconnecting = snapshot;
        reconnecting.view.phase = Phase::Reconnecting;
        let mut mic_open = snapshot;
        mic_open.view.microphone_open = true;
        for snapshot in [unplaced, reconnecting, mic_open] {
            assert_eq!(project(snapshot, id(7), || panic!("sampled")), Ok(None));
        }
    }
}
