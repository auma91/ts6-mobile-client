//! One direct acquisition after Driver route approval. No peer attestation.
use super::{
    proof::{Receipt, Sent},
    Cause, Config, Flow, FlowError, ProofWait, Stage, State,
};
use crate::{
    direct::{self, Direct, Error},
    profile::{os_nonce, Profile},
    AckConfig, Inputs,
};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    task::Poll,
};
use ts6_peer_proof::ActiveSetup;
use ts6_session::transport::{
    init1::{
        udp::{UdpOpening, UdpSetupClock},
        ClientBuild,
    },
    Attempt, Failure, SETUP_TIMEOUT_MS,
};

/// Keep this pair on the serialized owner outside the backend. The wire
/// revision is private to ClientBuild, so construct the descriptor from the
/// approved profile instead of comparing only its public fields.
pub struct ProfileBuild<'a> {
    profile: &'a Profile,
    build: ClientBuild<'a>,
}

impl<'a> ProfileBuild<'a> {
    pub fn new(profile: &'a Profile) -> Result<Self, Error> {
        Ok(Self {
            profile,
            build: profile.build().map_err(|_| Error::BuildDenied)?,
        })
    }

    pub fn build(&self) -> &ClientBuild<'a> {
        &self.build
    }
}

/// Exclusive owner until a terminal poll or drop. No retry or socket access.
pub struct Acquisition<'a> {
    local: SocketAddr,
    flow: Flow<'a, UdpSetupClock>,
    proof: Option<ProofWait<'a, UdpSetupClock>>,
}

impl<'a> Acquisition<'a> {
    /// Call once inside Backend::acquire with the original resolution batch,
    /// approved attempt and address, driver clock clone and absolute cutoff.
    /// Approval covers this profile, opening, step 4, replays and fragment ACKs.
    /// Both callbacks must be bounded and synchronous. Sample the live owner,
    /// consent and Unix time afresh. Return None permanently on withdrawal.
    pub fn begin(
        configured: &'a ProfileBuild<'a>,
        answers: &[u8],
        (attempt, endpoint): (Attempt, SocketAddr),
        clock: UdpSetupClock,
        deadline_ms: u64,
        approve: &dyn Fn(Attempt, SocketAddr) -> bool,
        active: &'a dyn Fn() -> Option<ActiveSetup>,
    ) -> Result<Self, Error> {
        Self::begin_with(
            (configured.profile, Some(configured.build())),
            answers,
            (attempt, endpoint),
            clock,
            deadline_ms,
            approve,
            active,
        )
    }

    /// The caller can only drive the disposable proof to completion or drop it.
    pub(super) fn disposable(
        profile: &'a Profile,
        answers: &[u8],
        attempt: Attempt,
        approve: &'a dyn Fn(Attempt, SocketAddr) -> bool,
        active: &'a dyn Fn() -> Option<ActiveSetup>,
    ) -> Result<impl FnMut() -> Poll<Result<(), FlowError>> + 'a, Error> {
        let mut opening = Self::begin_with(
            (profile, None),
            answers,
            (attempt, profile.endpoint()),
            UdpSetupClock::start(),
            SETUP_TIMEOUT_MS,
            approve,
            active,
        )?;
        Ok(move || {
            opening
                .poll_with(|proof| proof.poll_disposable(approve))
                .map_ok(|(_, ())| ())
        })
    }

    fn begin_with(
        (profile, build): (&'a Profile, Option<&'a ClientBuild<'a>>),
        answers: &[u8],
        (attempt, endpoint): (Attempt, SocketAddr),
        clock: UdpSetupClock,
        deadline_ms: u64,
        approve: &dyn Fn(Attempt, SocketAddr) -> bool,
        active: &'a dyn Fn() -> Option<ActiveSetup>,
    ) -> Result<Self, Error> {
        if endpoint != profile.endpoint() || direct::select_answer(answers) != Some(endpoint) {
            return Err(Error::Transport(Failure::Endpoint));
        }
        let preview = Direct::preview_until(attempt, endpoint, clock.clone(), deadline_ms)
            .map_err(Error::Transport)?;
        let authorization = direct::Config {
            build,
            trust: Some(profile.trust()),
            authorize_build: &|candidate| build.is_some_and(|b| std::ptr::eq(candidate, b)),
            approve,
            active,
            entropy: &os_nonce,
        };
        let clientek_revision = profile.clientek_revision();
        let opening = preview.begin_with(authorization, clientek_revision)?;

        let bind = match endpoint {
            SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        };
        let live = || direct::check_live(active, attempt, endpoint, &clock, deadline_ms);
        let lost = |_| Error::Transport(Failure::Lost);
        live()?;
        let socket = UdpSocket::bind((bind, 0)).map_err(lost)?;
        socket.set_nonblocking(true).map_err(lost)?;
        live()?;
        socket.connect(endpoint).map_err(lost)?;
        let opening = if clientek_revision.is_some() {
            UdpOpening::adopt_clientek_connected(opening, attempt, endpoint, socket)
        } else {
            UdpOpening::adopt_connected(opening, attempt, endpoint, socket)
        }
        .map_err(Error::Transport)?;
        let local = opening.local_addr().map_err(Error::Transport)?;
        live()?;

        let trust = profile.trust();
        let config = Config {
            endpoint,
            build,
            inputs: Inputs {
                first_id: 0,
                placeholder_key: *br"c:\windows\syste",
                placeholder_nonce: *br"m\firewall32.cpl",
                pin: trust.pin,
                authorized_root: trust.authorized_root,
            },
            acks: AckConfig {
                first_ack_id: 0,
                client_id: 0,
            },
            // Direct already consumed the only opening approval.
            approve: &|_, _| None,
            active,
        };
        Ok(Self {
            local,
            flow: Flow {
                config,
                attempt,
                clock,
                deadline_ms,
                identity_level: profile.identity_level(),
                state: State::Opening(opening),
            },
            proof: None,
        })
    }

    /// Advance one bounded turn. Staging always yields before any proof I/O.
    /// Separately authorize the disposable proof and ACK on every request.
    /// Ready is terminal. The receipt confers no trust or credential authority.
    pub fn poll(
        &mut self,
        approve_proof: impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Poll<Result<(SocketAddr, Receipt<UdpSetupClock>), FlowError>> {
        self.poll_with(|proof| proof.poll(approve_proof))
    }

    /// For peers waiting for clientinit, stop after the approved clientek
    /// send without reading an ACK. Use this method throughout acquisition.
    /// Sample consent afresh on every call. Ready is terminal and grants
    /// neither peer trust nor permission to use credentials.
    pub fn poll_sent(
        &mut self,
        approve_proof: impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Poll<Result<(SocketAddr, Sent<UdpSetupClock>), FlowError>> {
        self.poll_with(|proof| proof.poll_sent(approve_proof))
    }

    fn poll_with<T>(
        &mut self,
        poll: impl FnOnce(&mut ProofWait<'a, UdpSetupClock>) -> Poll<Result<T, Cause>>,
    ) -> Poll<Result<(SocketAddr, T), FlowError>> {
        if let Some(proof) = &mut self.proof {
            return poll(proof)
                .map_ok(|result| (self.local, result))
                .map_err(|cause| FlowError {
                    stage: Stage::ConfirmKey,
                    cause,
                });
        }
        if let Poll::Ready(staged) = self.flow.poll_staged() {
            self.proof = Some(staged?);
        }
        Poll::Pending
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::tests::support::{omega, point, NOW, PIN_SEED};
    use sha2::{Digest, Sha256};
    use std::{cell::Cell, num::NonZeroU64};

    const ATTEMPT: Attempt = Attempt {
        server: NonZeroU64::MIN,
        epoch: NonZeroU64::MIN,
    };
    const ANSWERS: &[u8] = b"9987\n1 192.0.2.1\n.\n";

    fn profile() -> Profile {
        fn hex(bytes: &[u8]) -> String {
            bytes.iter().map(|b| format!("{b:02x}")).collect()
        }
        let manifest = format!(
            "ts6-profile-v2\nendpoint=192.0.2.1:9987\nos=Windows\n\
             version=Synthetic\nrevision=81\nsignature={}\npin={}\n\
             authorized_root={}\nidentity_level=2\n",
            "2a".repeat(64),
            hex(&omega(PIN_SEED)),
            hex(&point(7))
        );
        let bytes = manifest.as_bytes();
        Profile::parse(bytes, &Sha256::digest(bytes).into()).unwrap()
    }

    #[test]
    fn disposable_acquisition_rejects_a_signed_profile_before_approval() {
        let profile = profile();
        let active = || {
            Some(ActiveSetup {
                attempt: ATTEMPT,
                endpoint: profile.endpoint(),
                unix_seconds: NOW,
            })
        };
        let result = Acquisition::disposable(
            &profile,
            ANSWERS,
            ATTEMPT,
            &|_, _| panic!("signed profile reached disposable approval"),
            &active,
        );
        assert_eq!(result.err(), Some(Error::MissingBuild));
    }

    #[test]
    fn driver_route_profile_and_complete_batch_must_agree_before_approval() {
        let profile = profile();
        let configured = ProfileBuild::new(&profile).unwrap();
        let reject = |endpoint, answers: &[u8], deadline| {
            Acquisition::begin(
                &configured,
                answers,
                (ATTEMPT, endpoint),
                UdpSetupClock::start(),
                deadline,
                &|_, _| panic!("premature approval"),
                &|| panic!("premature activation"),
            )
            .err()
        };
        let endpoint = profile.endpoint();
        let other = ([192, 0, 2, 2], 9987).into();
        for (selected, batch) in [
            (other, ANSWERS),
            (other, b"9987\n1 192.0.2.2\n.\n"),
            (endpoint, b"9988\n1 192.0.2.1\n.\n"),
            (endpoint, b"9987\n1 192.0.2.2\n1 192.0.2.1\n.\n"),
            (endpoint, b"9987\n1 192.0.2.1\n28 ff02::1\n.\n"),
        ] {
            assert_eq!(
                reject(selected, batch, SETUP_TIMEOUT_MS),
                Some(Error::Transport(Failure::Endpoint))
            );
        }
        assert_eq!(
            reject(endpoint, ANSWERS, 0),
            Some(Error::Transport(Failure::Timeout))
        );
    }

    #[test]
    fn denial_or_scope_change_during_opening_approval_stops_before_bind() {
        let profile = profile();
        let configured = ProfileBuild::new(&profile).unwrap();
        let endpoint = profile.endpoint();
        let reject = |approved, current| {
            let called = Cell::new(false);
            let result = Acquisition::begin(
                &configured,
                ANSWERS,
                (ATTEMPT, endpoint),
                UdpSetupClock::start(),
                SETUP_TIMEOUT_MS,
                &|id, peer| {
                    assert_eq!((id, peer), (ATTEMPT, endpoint));
                    assert!(!called.replace(true));
                    approved
                },
                &|| {
                    let (attempt, endpoint) = if called.get() {
                        current?
                    } else {
                        (ATTEMPT, endpoint)
                    };
                    Some(ActiveSetup {
                        attempt,
                        endpoint,
                        unix_seconds: NOW,
                    })
                },
            )
            .err();
            assert!(called.get());
            result
        };
        assert_eq!(
            reject(false, Some((ATTEMPT, endpoint))),
            Some(Error::ApprovalDenied)
        );
        assert_eq!(reject(true, None), Some(Error::Cancelled));
        let stale = Attempt {
            epoch: ATTEMPT.epoch.saturating_add(1),
            ..ATTEMPT
        };
        assert_eq!(
            reject(true, Some((stale, endpoint))),
            Some(Error::Transport(Failure::Stale))
        );
        let changed = ([192, 0, 2, 1], 9988).into();
        assert_eq!(
            reject(true, Some((ATTEMPT, changed))),
            Some(Error::Transport(Failure::Endpoint))
        );
    }
}
