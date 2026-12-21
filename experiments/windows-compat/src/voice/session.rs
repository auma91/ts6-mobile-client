//! Local Session ownership for the verified generated-speech lab.

use super::send::CaptureClaim;
use super::{
    CaptureRevocation, GeneratedPtt, NativeSpeechSender, ObservationError, PairGate,
    PairedSpeechConsent, SpeakerConsent, SpeechSendError, matches_client, matches_pair,
    project_members, session_room_scope,
};
use crate::{
    lab_policy::{Placement, SpeechPolicy},
    native,
    projection::{Active, Projection},
};
use std::{
    cell::Cell,
    num::{NonZeroU16, NonZeroU64},
    ops::AsyncFnOnce,
    ptr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::time::sleep_until;
use ts6_audio::{PcmFrame, capture_source, wire::LocalSlot};
use ts6_bindings::{Session, roster::Stamp};
use ts6_codec_probe::track::{Receiver, Track};
use ts6_session::{
    ChannelId, RequestId,
    control::{Capability, Command, Context, Control, Error, Evidence, Permissions, Update},
    ports::{Admission, Clock, KeyPort, Transport},
    transport::KeyRequest,
};
use tsclient_rs::ClientInfo;
use zeroize::Zeroizing;

const CHECK_INTERVAL: Duration = Duration::from_millis(20);

/// Parent-verified consent and effective permission for one local endpoint.
pub struct SpeechSessionGrant<'a> {
    pub peer_slot: NonZeroU16,
    pub peer_uid: &'a str,
    pub agreed_policy: SpeechPolicy,
    pub effective_talk: (&'a str, i32),
    /// The parent installs the SDK permission listener before collecting evidence.
    pub gate: Arc<PairGate>,
    pub deadline: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeechSessionError {
    Scope,
    Deadline,
    Admission,
    Tree,
    Roster,
    Control,
    Send(SpeechSendError),
    Receive(ObservationError),
    Pump,
    Retire(native::Error),
}

impl From<SpeechSendError> for SpeechSessionError {
    fn from(error: SpeechSendError) -> Self {
        Self::Send(error)
    }
}

/// Borrowed endpoint for the parent's synchronized pump. Both directions use
/// the same local Session and consent until the pump returns.
pub trait SpeechIo {
    /// Check the identity of the gate held by this endpoint's capture.
    fn owns_gate(&self, gate: &PairGate) -> bool;
    fn has_next_frame(&self) -> bool;
    fn send_frame(&mut self, pcm: &PcmFrame) -> Result<Zeroizing<Vec<u8>>, SpeechSessionError>;
    fn try_recv_pcm(
        &self,
        reference: &mut Receiver,
    ) -> Result<Option<Zeroizing<PcmFrame>>, SpeechSessionError> {
        self.try_recv_timed_pcm(reference)
            .map(|received| received.map(|(_, pcm)| pcm))
    }

    /// Return verified PCM with the SDK packet's receive time.
    fn try_recv_timed_pcm(
        &self,
        reference: &mut Receiver,
    ) -> Result<Option<(Instant, Zeroizing<PcmFrame>)>, SpeechSessionError>;
    fn revocation(&self) -> CaptureRevocation;
}

struct Endpoint<'a, 'session, 'port, 'client> {
    capture: &'a mut GeneratedPtt<'session, Port<'port>, Elapsed, Elapsed>,
    sender: &'a NativeSpeechSender<'a, 'client>,
}

impl SpeechIo for Endpoint<'_, '_, '_, '_> {
    fn owns_gate(&self, gate: &PairGate) -> bool {
        ptr::eq(self.capture.gate().as_ref(), gate)
    }

    fn has_next_frame(&self) -> bool {
        self.capture.has_next_frame()
    }

    fn send_frame(&mut self, pcm: &PcmFrame) -> Result<Zeroizing<Vec<u8>>, SpeechSessionError> {
        self.sender
            .send_frame(self.capture, pcm)
            .map_err(SpeechSessionError::Send)
    }

    fn try_recv_timed_pcm(
        &self,
        reference: &mut Receiver,
    ) -> Result<Option<(Instant, Zeroizing<PcmFrame>)>, SpeechSessionError> {
        self.sender
            .try_recv_timed_pcm(self.capture, reference)
            .map_err(SpeechSessionError::Receive)
    }

    fn revocation(&self) -> CaptureRevocation {
        self.capture.revocation()
    }
}

/// Run one generated-speech Session. The pump yields while waiting for the
/// peer, supplies the staged PCM, and drains verified observations before
/// returning. Success includes the PTT silence proof and verified retirement.
/// To cancel, revoke the gate and keep polling this owner through retirement.
/// Dropping the owner closes its local capture and admission synchronously.
pub async fn run_speech<R>(
    projection: &Projection<'_>,
    placement: &Placement<'_>,
    grant: SpeechSessionGrant<'_>,
    track: Track,
    pump: impl AsyncFnOnce(&mut dyn SpeechIo) -> Result<R, SpeechSessionError>,
) -> Result<(R, usize), SpeechSessionError> {
    let reservation = SpeechReservation::claim(&grant.gate)?;
    run_reserved(projection, placement, grant, track, pump, reservation).await
}

pub(super) async fn run_reserved<R>(
    projection: &Projection<'_>,
    placement: &Placement<'_>,
    grant: SpeechSessionGrant<'_>,
    track: Track,
    pump: impl AsyncFnOnce(&mut dyn SpeechIo) -> Result<R, SpeechSessionError>,
    reservation: SpeechReservation,
) -> Result<(R, usize), SpeechSessionError> {
    let SpeechReservation { cleanup, claim } = reservation;
    if !Arc::ptr_eq(&cleanup.0, &grant.gate) {
        return Err(SpeechSessionError::Scope);
    }
    let active = &projection.active;
    let slot = u16::try_from(active.own)
        .ok()
        .and_then(NonZeroU16::new)
        .ok_or(SpeechSessionError::Scope)?;
    let uid = Zeroizing::new(active.client.uid());
    let peer = *projection
        .uids
        .get(grant.peer_uid)
        .ok_or(SpeechSessionError::Scope)?;
    if projection.incomplete_room
        || projection.uids.get(uid.as_str()) != Some(&projection.local)
        || !project_members(
            projection.members.iter(),
            active.room,
            projection.local,
            peer,
            true,
        )
    {
        return Err(SpeechSessionError::Scope);
    }

    let scope = Scope {
        active,
        placement,
        grant: &grant,
        local: (slot, uid.as_str()),
    };
    scope.authorize()?;
    let current = || scope.current();
    let retired = Cell::new(false);
    let port = Port {
        context: active.scope,
        room: active.room,
        current: &current,
        bound: None,
        retired: &retired,
    };
    let clock = Elapsed(Instant::now());
    let (source, mut registrations) = capture_source();
    let control = Control::ready(active.scope, active.room, &scope, port, source, clock)
        .map_err(|_| SpeechSessionError::Admission)?;
    let mut session = Session::open(control);
    let result = async {
        let context = session.snapshot().context;
        let local = LocalSlot {
            context,
            slot,
            member: projection.local,
        };
        session
            .replace_tree(context, 1, &projection.rooms)
            .map_err(|_| SpeechSessionError::Tree)?;
        session
            .replace_roster(
                Stamp {
                    cursor: session.snapshot().cursor(),
                    sequence: NonZeroU64::MIN,
                },
                projection.local,
                &projection.members,
            )
            .map_err(|_| SpeechSessionError::Roster)?;
        scope.authorize()?;
        session
            .update(
                context,
                2,
                Update::Permissions(
                    active.room,
                    Permissions {
                        talk: Capability::Available(Evidence::ServerPermissions),
                        ..Default::default()
                    },
                ),
            )
            .map_err(|_| SpeechSessionError::Control)?;
        session_room_scope(&session, local, active.room, peer, true)
            .ok_or(SpeechSessionError::Roster)?;
        scope.authorize()?;
        session
            .update(context, 3, Update::MicPermission(true))
            .map_err(|_| SpeechSessionError::Control)?;

        let speaker = SpeakerConsent {
            slot: grant.peer_slot,
            uid: grant.peer_uid,
            session: active.scope.epoch.get(),
            revision: active.revision,
            room: active.room,
            local,
            identities: &projection.uids,
            deadline: grant.deadline,
        };
        let consent = PairedSpeechConsent {
            speaker: &speaker,
            gate: &grant.gate,
            agreed_policy: grant.agreed_policy,
            effective_talk: grant.effective_talk,
        };
        NativeSpeechSender::with_claim(
            &mut session,
            &mut registrations,
            (placement, &consent, claim),
            (NonZeroU64::MIN, NonZeroU64::new(2).unwrap()),
            track,
            &clock,
            async |capture, sender| {
                let mut endpoint = Endpoint { capture, sender };
                let pumped = tokio::select! {
                    biased;
                    stop = scope.wait_for_stop() => Err(stop),
                    result = pump(&mut endpoint) => result,
                }?;
                scope.authorize()?;
                Ok(pumped)
            },
        )
        .await
    }
    .await;

    grant.gate.revoke();
    native::retire(session, || retired.get())
        .await
        .map_err(SpeechSessionError::Retire)?;
    result
}

struct RevokeOnDrop(Arc<PairGate>);

pub(super) struct SpeechReservation {
    cleanup: RevokeOnDrop,
    claim: CaptureClaim,
}

impl SpeechReservation {
    // Claim before registering callbacks or installing cleanup. The same
    // reservation accompanies the press through Session retirement.
    pub(super) fn claim(gate: &Arc<PairGate>) -> Result<Self, SpeechSendError> {
        let claim = CaptureClaim::take(Arc::clone(gate))?;
        Ok(Self {
            cleanup: RevokeOnDrop(Arc::clone(gate)),
            claim,
        })
    }
}

#[test]
fn rejected_session_never_installs_cleanup_for_the_active_press() {
    let gate = Arc::new(PairGate::default());
    let owner = SpeechReservation::claim(&gate).unwrap();
    assert!(SpeechReservation::claim(&gate).is_err());
    assert!(gate.admit());
    drop(owner);
    assert!(!gate.admit());
    assert!(SpeechReservation::claim(&gate).is_err());
}

impl Drop for RevokeOnDrop {
    fn drop(&mut self) {
        self.0.revoke();
    }
}

#[derive(Clone, Copy)]
struct Elapsed(Instant);

impl Clock for Elapsed {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
    }
}

struct Scope<'a, 'client> {
    active: &'a Active<'client>,
    placement: &'a Placement<'client>,
    grant: &'a SpeechSessionGrant<'a>,
    local: (NonZeroU16, &'a str),
}

impl Scope<'_, '_> {
    fn current(&self) -> bool {
        let active = self.active;
        let grant = self.grant;
        if Instant::now() >= grant.deadline
            || grant.gate.is_closed()
            || !ptr::eq(active.client, self.placement.client())
            || !active.current()
        {
            return false;
        }
        let members = [self.local, (grant.peer_slot, grant.peer_uid)];
        let Ok((policy, rows)) =
            self.placement
                .speech_policy_view(active.room, members, grant.effective_talk)
        else {
            return false;
        };
        policy == grant.agreed_policy
            && matches_pair(&rows, active.room, members)
            && rows.iter().all(speech_online)
            && active.client.self_client().is_some_and(|row| {
                matches_client(&row, active.room, self.local.0, self.local.1) && speech_online(&row)
            })
            && active.current()
            && !grant.gate.is_closed()
            && Instant::now() < grant.deadline
    }

    fn authorize(&self) -> Result<(), SpeechSessionError> {
        if Instant::now() >= self.grant.deadline {
            return Err(SpeechSessionError::Deadline);
        }
        if !self.current() || !self.grant.gate.admit() {
            return Err(SpeechSessionError::Scope);
        }
        Ok(())
    }

    async fn wait_for_stop(&self) -> SpeechSessionError {
        loop {
            let now = Instant::now();
            if now >= self.grant.deadline {
                return SpeechSessionError::Deadline;
            }
            if !self.current() {
                return SpeechSessionError::Scope;
            }
            sleep_until((now + CHECK_INTERVAL).min(self.grant.deadline).into()).await;
        }
    }
}

pub(super) fn speech_online(row: &ClientInfo) -> bool {
    row.input_muted == Some(false)
        && row.output_muted == Some(false)
        && row.input_hardware == Some(true)
        && row.output_hardware == Some(true)
}

impl KeyPort for Scope<'_, '_> {
    fn unlock(&self, _: NonZeroU64, _: NonZeroU64) -> Result<NonZeroU64, Error> {
        Err(Error::Unverified)
    }

    fn unlock_for_attempt(&self, context: Context) -> Result<NonZeroU64, Error> {
        (context == self.active.scope && self.current())
            .then_some(context.identity)
            .ok_or(Error::Stale)
    }
}

struct Port<'a> {
    context: Context,
    room: ChannelId,
    current: &'a dyn Fn() -> bool,
    bound: Option<Context>,
    retired: &'a Cell<bool>,
}

impl Transport for Port<'_> {
    fn check_attempt(
        &mut self,
        previous: Option<Context>,
        request: &mut KeyRequest,
        room: ChannelId,
    ) -> Result<(), Error> {
        (previous.is_none()
            && self.bound.is_none()
            && request.context() == self.context
            && room == self.room
            && (self.current)())
        .then_some(())
        .ok_or(Error::Stale)
    }

    fn bind_scope(&mut self, admission: Admission<'_>) -> Result<(), Error> {
        let issued = admission.context();
        let candidate = Context::new(issued.server, issued.identity, issued.epoch);
        if self.bound.is_some() || candidate != self.context || !(self.current)() {
            return Err(Error::Stale);
        }
        self.bound = Some(issued);
        Ok(())
    }

    fn enqueue(&mut self, _: Command) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn complete(&mut self, _: Context, _: RequestId) {}
    fn cancel(&mut self, _: Context, _: RequestId) {}

    fn disconnect(&mut self, context: Context) {
        if self.bound == Some(context) {
            self.bound = None;
            self.retired.set(true);
        }
    }
}
