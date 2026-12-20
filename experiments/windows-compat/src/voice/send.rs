use super::{
    Active, NativeVoiceBridge, ObservationError, PairGate, Route, SpeakerConsent, is_recent,
    matches_client, matches_pair, session_room_scope,
};
use crate::lab_policy::{Placement, SpeechPolicy};
use std::ptr;
use std::time::Instant;
use ts6_audio::{CaptureSource, CaptureStats, FRAME_MS, wire};
use ts6_bindings::Session;
use ts6_session::{
    control::{Capability, Evidence, Phase},
    ports::{Clock, Transport},
};
use tsclient_rs::{ClientInfo, Codec};
use zeroize::Zeroizing;

mod capture;
pub use capture::{CaptureRevocation, GeneratedPtt};

/// Terminal failure of the scoped lab send. The pair must be retired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeechSendError {
    Scope,
    Capture,
    Encode,
    Enqueue,
}

/// This endpoint's scoped authorization for the private isolated pair.
/// The parent issues it only after verifying isolation, reciprocal consent,
/// and agreement between both endpoints' `Placement::speech_policy` results.
pub struct PairedSpeechConsent<'a> {
    /// Includes the independently approved peer UID and its current slot.
    pub speaker: &'a SpeakerConsent<'a>,
    /// This endpoint's revocable gate, shared with its native receiver.
    pub gate: &'a PairGate,
    pub agreed_policy: SpeechPolicy,
    /// The name and value from this endpoint's effective permission result,
    /// checked against the consent's session, room and revision by the parent.
    pub effective_talk: (&'a str, i32),
}

impl PairedSpeechConsent<'_> {
    fn matches(&self, active: &Active) -> bool {
        let grant = self.speaker;
        active.scope.session == grant.session
            && active.scope.room == grant.room
            && active.scope.view_revision == grant.revision
            && active.scope.deadline == grant.deadline
            && active.local == grant.local
            && active.speaker.slot == grant.slot
            && active.speaker.uid.as_str() == grant.uid
            && grant.identities.get(grant.uid) == Some(&active.speaker.member)
    }
}

impl<'client> NativeVoiceBridge<'client> {
    /// Bind observations to this generated press, including its private
    /// Session instance, post-press scope and revocation gate.
    pub fn register_generated(
        placement: &Placement<'client>,
        ptt: &GeneratedPtt<'_, impl Transport, impl Clock, impl Clock>,
        consent: &PairedSpeechConsent<'_>,
    ) -> Result<Self, SpeechSendError> {
        let capture = &ptt.capture;
        (|| {
            let gate = &capture.revocation.gate;
            if !ptr::eq(gate.as_ref(), consent.gate)
                || !placement.owns_speech_dispatch()
                || !gate.admit()
            {
                return Err(SpeechSendError::Scope);
            }
            capture.check_current()?;
            let bridge = Self::register_scoped(
                placement.client(),
                capture.session,
                consent.speaker,
                Route::Channel,
                gate.clone(),
            )
            .ok_or(SpeechSendError::Scope)?;
            NativeSpeechSender::new(&bridge, placement, consent)
                .ok_or(SpeechSendError::Scope)?
                .check(capture.session, ptt.project)?;
            Ok(bridge)
        })()
        .inspect_err(|_| consent.gate.revoke())
    }
}

/// One direction of a parent-approved private, isolated, two-person speech lab.
pub struct NativeSpeechSender<'a, 'client> {
    receiver: &'a NativeVoiceBridge<'client>,
    placement: &'a Placement<'client>,
    consent: &'a PairedSpeechConsent<'a>,
}

impl<'a, 'client> NativeSpeechSender<'a, 'client> {
    /// Bind to the existing local receiver and the parent's authorization.
    /// Before reading the effective permission, the parent wires SDK permission
    /// changes to this endpoint's gate. It revokes both endpoint authorizations
    /// on pause, withdrawal, permission change, observer loss or any failure.
    pub fn new(
        receiver: &'a NativeVoiceBridge<'client>,
        placement: &'a Placement<'client>,
        consent: &'a PairedSpeechConsent<'a>,
    ) -> Option<Self> {
        if !ptr::eq(receiver.0.state.gate.as_ref(), consent.gate)
            || !ptr::eq(receiver.0.client, placement.client())
            || !placement.owns_speech_dispatch()
        {
            consent.gate.revoke();
            return None;
        }
        (!consent.gate.is_closed()).then_some(Self {
            receiver,
            placement,
            consent,
        })
    }

    /// Submit the next staged fixture frame through the local Session. `None`
    /// means the staged phrase is exhausted. Returned bytes describe the local
    /// SDK enqueue for comparison with SDK observations. They provide no
    /// authenticated packet provenance.
    pub fn send_frame(
        &self,
        ptt: &mut GeneratedPtt<'_, impl Transport, impl Clock, impl Clock>,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, SpeechSendError> {
        let client = self.receiver.0.client;
        let gate = self.consent.gate;
        let capture = &mut ptt.capture;
        let deadline = capture.deadline.min(self.consent.speaker.deadline);
        let result = (|| {
            if !ptr::eq(capture.revocation.gate.as_ref(), gate) {
                return Err(SpeechSendError::Scope);
            }
            capture.check_current()?;
            self.check(capture.session, ptt.project)?;
            let captured_ms = ptt.clock.now_ms();
            admit_scope(gate, deadline)?;
            if capture.sender.is_closed() {
                return Err(SpeechSendError::Capture);
            }
            let Some(expected) = ptt.track.next_frame() else {
                return Ok(None);
            };
            if capture.revocation.capture(expected, captured_ms) != 1 {
                return Err(SpeechSendError::Capture);
            }
            let admitted_ms = ptt.clock.now_ms();
            if !capture_is_fresh(captured_ms, admitted_ms, admitted_ms) {
                return Err(SpeechSendError::Capture);
            }
            if capture.sender.stats() != CaptureStats::default() {
                return Err(SpeechSendError::Capture);
            }
            // Only match and copy under the Session lock. Exclusive owner
            // access keeps the local Rust session stable until SDK enqueue.
            let pcm = capture
                .session
                .transmit_next(&mut capture.sender, admitted_ms, |frame, timestamp| {
                    (timestamp == captured_ms && frame == expected).then(|| Zeroizing::new(*frame))
                })
                .flatten()
                .ok_or(SpeechSendError::Capture)?;
            let started_ms = ptt.clock.now_ms();
            if capture.sender.is_closed() || capture.sender.stats() != CaptureStats::default() {
                return Err(SpeechSendError::Capture);
            }
            admit_frame(gate, deadline, captured_ms, admitted_ms, started_ms)?;

            let bytes = Zeroizing::new(ptt.track.encode(&pcm).ok_or(SpeechSendError::Encode)?);
            let packet = bytes.to_vec();

            self.check(capture.session, ptt.project)?;
            let now_ms = ptt.clock.now_ms();
            if capture.sender.is_closed() || capture.sender.stats() != CaptureStats::default() {
                return Err(SpeechSendError::Capture);
            }
            // The private worker also drives SDK inbound updates. Do not yield
            // or invoke caller code between this final view check and enqueue.
            let speaker = self.consent.speaker;
            if !self.placement.owns_speech_dispatch()
                || client.session() != speaker.session
                || client.channel_id() != speaker.room.get()
                || client.view_revision() != speaker.revision
            {
                return Err(SpeechSendError::Scope);
            }
            admit_frame(gate, deadline, captured_ms, started_ms, now_ms)?;
            client
                .send_voice(packet, Codec::OpusVoice as i32)
                .map_err(|_| SpeechSendError::Enqueue)?;
            Ok(Some(bytes))
        })();
        if result.is_err() {
            gate.revoke();
            capture.abort();
        }
        result
    }

    fn check(
        &self,
        session: &Session<impl Transport, CaptureSource, impl Clock>,
        original: wire::Scope,
    ) -> Result<(), SpeechSendError> {
        let view = session.snapshot().view;
        if view.phase != Phase::Ready
            || view.permissions.talk != Capability::Available(Evidence::ServerPermissions)
            || !view.mic_allowed
            || !view.microphone_open
            || view.deafened
        {
            return Err(SpeechSendError::Scope);
        }
        let bridge = &self.receiver.0;
        let client = bridge.client;
        bridge
            .state
            .poll(|active| {
                let scope = active.scope;
                if self.consent.gate.is_closed()
                    || active.route != Route::Channel
                    || !self.consent.matches(active)
                    || active.project != original
                    || !scope.is_current(client)
                    || session_room_scope(
                        session,
                        active.local,
                        scope.room,
                        active.speaker.member,
                        true,
                    ) != Some(active.project)
                {
                    return Err(ObservationError::Invalidated);
                }
                let members = [
                    (active.local.slot, active.local_uid.as_str()),
                    (active.speaker.slot, active.speaker.uid.as_str()),
                ];
                let (policy, rows) = self
                    .placement
                    .speech_policy_view(scope.room, members, self.consent.effective_talk)
                    .map_err(|_| ObservationError::Invalidated)?;
                if !client.self_client().is_some_and(|row| {
                    matches_client(&row, scope.room, active.local.slot, &active.local_uid)
                        && speech_online(&row)
                }) || !matches_pair(&rows, scope.room, members)
                    || !rows.iter().all(speech_online)
                    || policy != self.consent.agreed_policy
                    || !scope.is_current(client)
                {
                    return Err(ObservationError::Invalidated);
                }
                if active
                    .pending
                    .iter()
                    .any(|packet| !is_recent(packet.received_at))
                {
                    return Err(ObservationError::Dropped);
                }
                Ok(())
            })
            .map_err(|_| SpeechSendError::Scope)
    }
}

fn speech_online(row: &ClientInfo) -> bool {
    row.input_muted == Some(false)
        && row.output_muted == Some(false)
        && row.input_hardware == Some(true)
        && row.output_hardware == Some(true)
}

fn capture_is_fresh(captured_ms: u64, admitted_ms: u64, now_ms: u64) -> bool {
    now_ms >= admitted_ms
        && now_ms
            .checked_sub(captured_ms)
            .is_some_and(|age| age <= FRAME_MS)
}

fn admit_frame(
    gate: &PairGate,
    deadline: Instant,
    captured_ms: u64,
    admitted_ms: u64,
    now_ms: u64,
) -> Result<(), SpeechSendError> {
    if !capture_is_fresh(captured_ms, admitted_ms, now_ms) {
        return Err(SpeechSendError::Capture);
    }
    admit_scope(gate, deadline)
}

fn admit_scope(gate: &PairGate, deadline: Instant) -> Result<(), SpeechSendError> {
    (Instant::now() < deadline && gate.admit())
        .then_some(())
        .ok_or(SpeechSendError::Scope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::Observation;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn observer_loss_after_initial_admission_blocks_a_fresh_frame() {
        let gate = Arc::new(PairGate::default());
        let observer = Observation::new((), gate.clone());
        let deadline = Instant::now() + Duration::from_secs(60);
        assert_eq!(admit_frame(&gate, deadline, 10, 12, 12), Ok(()));

        // Lose a callback while the observer is busy during the encode window.
        let busy = observer.try_observe().unwrap();
        gate.record(|| observer.try_observe().is_some());
        drop(busy);
        assert_eq!(
            admit_frame(&gate, deadline, 10, 12, 13),
            Err(SpeechSendError::Scope)
        );
        assert_eq!(observer.poll(|_| Ok(())), Err(ObservationError::Dropped));
    }
}
