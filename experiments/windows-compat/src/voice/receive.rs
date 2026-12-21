use super::{
    GeneratedPtt, NativeVoiceBridge, ObservationError, PairGate, PairedSpeechConsent, Route,
    is_recent,
};
use crate::lab_policy::Placement;
use std::time::Instant;
use ts6_audio::{PcmFrame, wire::Speech};
use ts6_codec_probe::track::Receiver;
use ts6_session::ports::{Clock, Transport};
use zeroize::Zeroizing;

// A stale argument must never revoke a different press. Once ownership
// matches, any observation failure still retires the shared grant.
fn observe_owned<T>(
    owner: &PairGate,
    press: &PairGate,
    consent: &PairGate,
    operation: impl FnOnce() -> Result<T, ObservationError>,
    revoke: impl FnOnce(),
) -> Result<T, ObservationError> {
    if !std::ptr::eq(owner, press) || !std::ptr::eq(owner, consent) {
        return Err(ObservationError::Invalidated);
    }
    operation().inspect_err(|_| revoke())
}

impl<'client> NativeVoiceBridge<'client> {
    /// Observe the other fixture from the same Session and gate as this press.
    pub(super) fn register_generated(
        placement: &Placement<'client>,
        ptt: &GeneratedPtt<'_, impl Transport, impl Clock, impl Clock>,
        consent: &PairedSpeechConsent<'_>,
    ) -> Result<Self, ObservationError> {
        observe_owned(
            consent.gate,
            ptt.gate(),
            consent.gate,
            || {
                if !placement.owns_speech_dispatch() || !consent.gate.admit() {
                    return Err(ObservationError::Invalidated);
                }
                let session = ptt.session_for_receive(consent.gate)?;
                let bridge = Self::register_scoped(
                    placement.client(),
                    session,
                    consent.speaker,
                    Route::Channel,
                    ptt.gate().clone(),
                )
                .ok_or(ObservationError::Invalidated)?;
                bridge.check_speech_scope(session, placement, consent, ptt.project)?;
                Ok(bridge)
            },
            || consent.gate.revoke(),
        )
    }

    /// Poll one SDK observation and hand off PCM decoded from the locally
    /// staged reference for the opposite fixture with the SDK receive time.
    /// Keep one reference receiver for this grant and revoke the shared gate
    /// before stopping. The sequence and byte comparison must pass before the
    /// reference decodes its own bytes. The result remains an SDK observation
    /// of a lab fixture.
    pub(super) fn try_recv_timed_pcm(
        &self,
        ptt: &GeneratedPtt<'_, impl Transport, impl Clock, impl Clock>,
        placement: &Placement<'_>,
        consent: &PairedSpeechConsent<'_>,
        reference: &mut Receiver,
    ) -> Result<Option<(Instant, Zeroizing<PcmFrame>)>, ObservationError> {
        observe_owned(
            &self.0.state.gate,
            ptt.gate(),
            consent.gate,
            || {
                let session = ptt.session_for_receive(consent.gate)?;
                self.check_speech_scope(session, placement, consent, ptt.project)?;
                let packet = self.try_recv_checked(session)?;
                let received = if let Some(packet) = &packet {
                    let speech = packet.speech().map_err(|_| ObservationError::Dropped)?;
                    let Speech::Audio(frame) = speech else {
                        return Err(ObservationError::Dropped);
                    };
                    let pcm = reference
                        .observe(frame.as_bytes(), packet.sequence, packet.received_at)
                        .ok_or(ObservationError::Dropped)?;
                    let pcm = Zeroizing::new(pcm);

                    self.check_speech_scope(session, placement, consent, ptt.project)?;
                    if !is_recent(packet.received_at) {
                        return Err(ObservationError::Dropped);
                    }
                    Some((packet.received_at, pcm))
                } else {
                    None
                };

                // The PCM stays local to this call until handoff wins against
                // cancellation or an observer callback reporting loss.
                ptt.session_for_receive(consent.gate)?;
                if Instant::now() >= consent.speaker.deadline || !consent.gate.admit() {
                    return Err(ObservationError::Invalidated);
                }
                Ok(received)
            },
            || self.revoke(),
        )
    }
}

#[test]
fn foreign_press_or_consent_cannot_retire_receiver() {
    let owner = PairGate::default();
    let other = PairGate::default();
    for (press, consent) in [(&other, &owner), (&owner, &other), (&other, &other)] {
        let result = observe_owned::<()>(
            &owner,
            press,
            consent,
            || panic!("foreign observation"),
            || owner.revoke(),
        );
        assert_eq!(result, Err(ObservationError::Invalidated));
        assert!(owner.admit() && other.admit());
    }
    let result = observe_owned::<()>(
        &owner,
        &owner,
        &owner,
        || Err(ObservationError::Dropped),
        || owner.revoke(),
    );
    assert_eq!(result, Err(ObservationError::Dropped));
    assert!(!owner.admit() && other.admit());
}
