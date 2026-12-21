use super::{
    NativeSpeechSender, PairedSpeechConsent, SpeechSendError, admit_scope, session_room_scope,
};
use crate::voice::{ObservationError, PairGate};
use std::ptr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;
use ts6_audio::{
    CaptureCallback, CaptureRegistrations, CaptureSender, CaptureSource, PcmFrame, wire,
};
use ts6_bindings::{Command, SCHEMA, Session, Snapshot};
use ts6_codec_probe::track::{Sender, Track};
use ts6_session::{
    RequestId,
    control::{Capability, Evidence, Intent, Phase},
    ports::{Clock, Transport},
};
use zeroize::Zeroizing;

/// Close this PTT ring from a cancellation or permission observer.
#[derive(Clone)]
pub struct CaptureRevocation {
    pub(super) gate: Arc<PairGate>,
    input: Arc<Mutex<Option<CaptureCallback>>>,
}

impl CaptureRevocation {
    /// Revoke SDK admission before closing the input and purging the ring.
    /// The Session owner still releases or interrupts the PTT state.
    pub fn revoke(&self) {
        self.gate.revoke();
        let input = self
            .input
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(input);
    }

    fn capture(&self, pcm: &PcmFrame, now_ms: u64) -> usize {
        self.input
            .lock()
            .ok()
            .and_then(|mut input| input.as_mut().map(|input| input.capture(pcm, now_ms)))
            .unwrap_or(0)
    }

    pub(super) fn capture_fixture(
        &self,
        supplied: &PcmFrame,
        expected: &PcmFrame,
        now_ms: u64,
    ) -> Result<(), SpeechSendError> {
        if supplied != expected || self.capture(supplied, now_ms) != 1 {
            return Err(SpeechSendError::Capture);
        }
        Ok(())
    }
}

/// Drive the future that owns a press, including while both directions are idle.
/// Dropping the losing future interrupts its original capture before returning.
pub(super) async fn until_expiry<T>(
    deadline: Instant,
    operation: impl std::future::Future<Output = T>,
) -> Result<T, SpeechSendError> {
    tokio::select! {
        biased;
        _ = tokio::time::sleep_until(deadline.into()) => Err(SpeechSendError::Scope),
        output = operation => {
            (Instant::now() < deadline).then_some(output).ok_or(SpeechSendError::Scope)
        }
    }
}

// The gate is permanently retired with its first capture. A later attempt
// must never acquire a revocation handle to that same gate.
pub(in crate::voice) struct CaptureClaim(Arc<PairGate>);

impl CaptureClaim {
    pub(in crate::voice) fn take(gate: Arc<PairGate>) -> Result<Self, SpeechSendError> {
        gate.1.set(()).map_err(|_| SpeechSendError::Scope)?;
        Ok(Self(gate))
    }
}

fn press_command(snapshot: Snapshot, id: RequestId) -> Command {
    Command {
        schema: SCHEMA,
        context: snapshot.context,
        id,
        intent: Intent::Press(snapshot.view.capture_generation),
    }
}

fn owns_capture(pressed: Snapshot, current: Snapshot) -> bool {
    pressed.context == current.context
        && pressed.view.capture_generation == current.view.capture_generation
        && current.view.microphone_open
}

fn interrupt_capture(
    session: &Session<impl Transport, CaptureSource, impl Clock>,
    pressed: Snapshot,
) {
    if owns_capture(pressed, session.snapshot()) {
        let _ = session.interrupt();
    }
}

/// Own the generated-only callback and exclusively borrow the Session.
#[must_use]
pub struct GeneratedPtt<'session, T: Transport, C: Clock, K: Clock> {
    pub(super) capture: PttCapture<'session, T, C>,
    pub(in crate::voice) project: wire::Scope,
    pub(super) clock: &'session K,
    pub(super) track: Sender,
    control: Zeroizing<PcmFrame>,
}

pub(super) struct PttCapture<'session, T: Transport, C: Clock> {
    pub(super) session: &'session mut Session<T, CaptureSource, C>,
    pub(super) sender: CaptureSender,
    pub(super) deadline: Instant,
    pub(super) revocation: CaptureRevocation,
    pressed: Snapshot,
    release_id: RequestId,
}

impl NativeSpeechSender<'_, '_> {
    /// Lend the active press to a single duplex operation. The grant deadline
    /// remains armed while the operation waits for audio or the remote peer.
    pub async fn with_generated<'session, T: Transport, C: Clock, K: Clock, R, E>(
        session: &'session mut Session<T, CaptureSource, C>,
        registrations: &mut CaptureRegistrations,
        (placement, consent, gate): (
            &super::Placement<'_>,
            &PairedSpeechConsent<'_>,
            Arc<PairGate>,
        ),
        requests: (RequestId, RequestId),
        track: Track,
        clock: &'session K,
        drive: impl AsyncFnOnce(
            &mut GeneratedPtt<'session, T, C, K>,
            &NativeSpeechSender<'_, '_>,
        ) -> Result<R, E>,
    ) -> Result<(R, usize), E>
    where
        E: From<SpeechSendError>,
    {
        if !ptr::eq(gate.as_ref(), consent.gate) {
            return Err(SpeechSendError::Scope.into());
        }
        let claim = CaptureClaim::take(gate)?;
        Self::with_claim(
            session,
            registrations,
            (placement, consent, claim),
            requests,
            track,
            clock,
            drive,
        )
        .await
    }

    pub(in crate::voice) async fn with_claim<'session, T: Transport, C: Clock, K: Clock, R, E>(
        session: &'session mut Session<T, CaptureSource, C>,
        registrations: &mut CaptureRegistrations,
        (placement, consent, claim): (
            &super::Placement<'_>,
            &PairedSpeechConsent<'_>,
            CaptureClaim,
        ),
        requests: (RequestId, RequestId),
        track: Track,
        clock: &'session K,
        drive: impl AsyncFnOnce(
            &mut GeneratedPtt<'session, T, C, K>,
            &NativeSpeechSender<'_, '_>,
        ) -> Result<R, E>,
    ) -> Result<(R, usize), E>
    where
        E: From<SpeechSendError>,
    {
        let deadline = consent.speaker.deadline;
        let mut press = Self::press_generated(
            session,
            registrations,
            (consent, claim),
            requests,
            track,
            clock,
        )?;
        until_expiry(deadline, async move {
            // Receiver drop revokes the gate. Only lend the callback a sender
            // so it cannot end observation before the release silence check.
            let receiver = super::NativeVoiceBridge::register_generated(placement, &press, consent)
                .map_err(|_| SpeechSendError::Scope)?;
            let sender = NativeSpeechSender::new(&receiver, placement, consent)
                .ok_or(SpeechSendError::Scope)?;
            let result = drive(&mut press, &sender).await?;
            let sent = press.release()?;
            drop(receiver);
            Ok((result, sent))
        })
        .await?
    }

    /// Take the sole generated capture from an admitted Session with paired
    /// consent and no hardware callbacks. Receiver setup uses the press cursor.
    fn press_generated<'session, T: Transport, C: Clock, K: Clock>(
        session: &'session mut Session<T, CaptureSource, C>,
        registrations: &mut CaptureRegistrations,
        (consent, claim): (&PairedSpeechConsent<'_>, CaptureClaim),
        (press_id, release_id): (RequestId, RequestId),
        track: Track,
        clock: &'session K,
    ) -> Result<GeneratedPtt<'session, T, C, K>, SpeechSendError> {
        let gate = claim.0.clone();
        if !ptr::eq(gate.as_ref(), consent.gate) {
            return Err(SpeechSendError::Scope);
        }
        let grant = consent.speaker;
        let before = session.snapshot();
        (move || {
            if !gate.admit()
                || Instant::now() >= grant.deadline
                || before.context != grant.local.context
                || before.context.epoch.get() != grant.session
                || before.view.phase != Phase::Ready
                || before.view.channel != Some(grant.room)
                || before.view.permissions.talk
                    != Capability::Available(Evidence::ServerPermissions)
                || !before.view.mic_allowed
                || before.view.deafened
            {
                return Err(SpeechSendError::Scope);
            }
            let peer = *grant
                .identities
                .get(grant.uid)
                .ok_or(SpeechSendError::Scope)?;
            session_room_scope(session, grant.local, grant.room, peer, true)
                .ok_or(SpeechSendError::Scope)?;
            let control = Zeroizing::new(*track.active_control().ok_or(SpeechSendError::Capture)?);
            let track = track.into_sender().ok_or(SpeechSendError::Capture)?;

            admit_scope(&gate, grant.deadline)?;
            let mut capture = PttCapture::press(
                session,
                registrations,
                before,
                (press_id, release_id),
                claim,
                grant.deadline,
            )?;
            let now_ms = clock.now_ms();
            if capture.revocation.capture(&control, now_ms) != 1
                || capture
                    .session
                    .transmit_next(&mut capture.sender, now_ms, |pcm, timestamp| {
                        pcm == &*control && timestamp == now_ms
                    })
                    != Some(true)
            {
                return Err(SpeechSendError::Capture);
            }
            let project = session_room_scope(capture.session, grant.local, grant.room, peer, true)
                .ok_or(SpeechSendError::Scope)?;
            admit_scope(&capture.revocation.gate, grant.deadline)?;
            Ok(GeneratedPtt {
                capture,
                project,
                clock,
                track,
                control,
            })
        })()
        .inspect_err(|_| consent.gate.revoke())
    }
}

impl<T: Transport, C: Clock, K: Clock> GeneratedPtt<'_, T, C, K> {
    /// Check whether the phrase has another frame before requesting native PCM.
    pub fn has_next_frame(&self) -> bool {
        self.track.next_frame().is_some()
    }

    pub(in crate::voice) fn gate(&self) -> &Arc<PairGate> {
        &self.capture.revocation.gate
    }

    pub(in crate::voice) fn session_for_receive(
        &self,
        gate: &PairGate,
    ) -> Result<&Session<T, CaptureSource, C>, ObservationError> {
        if !ptr::eq(self.gate().as_ref(), gate) {
            return Err(ObservationError::Invalidated);
        }
        self.capture
            .check_current()
            .map_err(|_| ObservationError::Invalidated)?;
        Ok(self.capture.session)
    }

    /// Install this handle in the parent's local cancellation path.
    pub fn revocation(&self) -> CaptureRevocation {
        self.capture.revocation.clone()
    }

    /// Release after draining observations and report the completed phrase.
    fn release(mut self) -> Result<usize, SpeechSendError> {
        self.capture
            .release_checked(&self.control, self.clock.now_ms())?;
        let count = self.track.finish().ok_or(SpeechSendError::Capture)?;
        let deadline = self.capture.deadline;
        drop(self.capture);
        (Instant::now() < deadline)
            .then_some(count)
            .ok_or(SpeechSendError::Scope)
    }
}

impl<'session, T: Transport, C: Clock> PttCapture<'session, T, C> {
    fn press(
        session: &'session mut Session<T, CaptureSource, C>,
        registrations: &mut CaptureRegistrations,
        before: Snapshot,
        (press_id, release_id): (RequestId, RequestId),
        CaptureClaim(gate): CaptureClaim,
        deadline: Instant,
    ) -> Result<Self, SpeechSendError> {
        if Instant::now() >= deadline || !gate.admit() || session.snapshot().view.microphone_open {
            gate.revoke();
            return Err(SpeechSendError::Scope);
        }
        session
            .submit(press_command(before, press_id))
            .map_err(|_| SpeechSendError::Capture)?;
        let pressed = session.snapshot();
        let Some((input, sender)) = session.take_capture(registrations) else {
            gate.revoke();
            interrupt_capture(session, pressed);
            return Err(SpeechSendError::Capture);
        };
        let capture = Self {
            session,
            sender,
            deadline,
            pressed,
            release_id,
            revocation: CaptureRevocation {
                gate,
                input: Arc::new(Mutex::new(Some(input))),
            },
        };
        capture.check_current()?;
        Ok(capture)
    }

    pub(super) fn for_gate(&mut self, gate: &PairGate) -> Result<&mut Self, SpeechSendError> {
        if !ptr::eq(self.revocation.gate.as_ref(), gate) {
            return Err(SpeechSendError::Scope);
        }
        Ok(self)
    }

    pub(super) fn check_current(&self) -> Result<(), SpeechSendError> {
        if Instant::now() >= self.deadline
            || !self.revocation.gate.admit()
            || !owns_capture(self.pressed, self.session.snapshot())
        {
            self.abort();
            return Err(SpeechSendError::Scope);
        }
        Ok(())
    }

    // Queue a nonzero control without encoding it and prove release purges it.
    fn release_checked(&mut self, control: &PcmFrame, now_ms: u64) -> Result<(), SpeechSendError> {
        self.check_current()?;
        let primed = self.revocation.gate.admit() && self.revocation.capture(control, now_ms) == 1;
        self.session
            .submit(Command {
                schema: SCHEMA,
                context: self.pressed.context,
                id: self.release_id,
                intent: Intent::Release,
            })
            .map_err(|_| SpeechSendError::Capture)?;
        let rejected = self.revocation.capture(control, now_ms) == 0;
        let empty = self
            .session
            .transmit_next(&mut self.sender, now_ms, |_, _| ())
            .is_none();
        if !primed
            || self.session.snapshot().view.microphone_open
            || !self.sender.is_closed()
            || !rejected
            || !empty
            || self.revocation.gate.is_closed()
        {
            return Err(SpeechSendError::Capture);
        }
        Ok(())
    }

    pub(super) fn abort(&self) {
        self.revocation.revoke();
        // Release applies Mute, which advances the generation before Drop.
        interrupt_capture(self.session, self.pressed);
    }
}

impl<T: Transport, C: Clock> Drop for PttCapture<'_, T, C> {
    fn drop(&mut self) {
        self.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use ts6_audio::{FRAME_SAMPLES, capture_source};
    use ts6_bindings::{Context, Update};
    use ts6_session::{
        control::{Control, Permissions},
        ports::mock::{FakeClock, MockKey, MockTransport},
    };

    type Endpoint = Session<MockTransport, CaptureSource, FakeClock>;
    const ID: RequestId = RequestId::MIN;
    const SECOND: RequestId = RequestId::new(2).unwrap();
    const CONTROL: PcmFrame = [1500; FRAME_SAMPLES];
    const KEYS: MockKey = MockKey {
        server: ID,
        identity: ID,
        locked: false,
    };

    fn endpoint() -> (Endpoint, CaptureRegistrations) {
        let (source, registrations) = capture_source();
        let session = Session::open(
            Control::ready(
                Context::new(ID, ID, ID),
                ID,
                &KEYS,
                MockTransport::default(),
                source,
                FakeClock::default(),
            )
            .unwrap(),
        );
        authorize(&session);
        (session, registrations)
    }

    fn authorize(session: &Endpoint) {
        let context = session.snapshot().context;
        let permissions = Permissions {
            talk: Capability::Available(Evidence::ServerPermissions),
            ..Default::default()
        };
        session
            .update(context, 2, Update::Permissions(ID, permissions))
            .unwrap();
        session
            .update(context, 3, Update::MicPermission(true))
            .unwrap();
    }

    fn pressed<'a>(
        session: &'a mut Endpoint,
        registrations: &mut CaptureRegistrations,
        before: Snapshot,
        deadline: Instant,
    ) -> Result<PttCapture<'a, MockTransport, FakeClock>, SpeechSendError> {
        PttCapture::press(
            session,
            registrations,
            before,
            (ID, SECOND),
            CaptureClaim::take(Arc::default())?,
            deadline,
        )
    }

    fn forward(session: &Endpoint, sender: &mut CaptureSender) -> Option<PcmFrame> {
        session.transmit_next(sender, 0, |pcm, _| *pcm)
    }

    #[test]
    fn two_sessions_cannot_share_a_capture_gate() {
        let (mut first, mut a) = endpoint();
        let (mut second, mut b) = endpoint();
        let deadline = Instant::now() + Duration::from_secs(60);
        let gate = Arc::new(PairGate::default());
        fn claim<'a>(
            session: &'a mut Endpoint,
            registrations: &mut CaptureRegistrations,
            before: Snapshot,
            gate: Arc<PairGate>,
            deadline: Instant,
        ) -> Result<PttCapture<'a, MockTransport, FakeClock>, SpeechSendError> {
            PttCapture::press(
                session,
                registrations,
                before,
                (ID, SECOND),
                CaptureClaim::take(gate)?,
                deadline,
            )
        }
        let before = first.snapshot();
        let mut active = claim(&mut first, &mut a, before, gate.clone(), deadline).unwrap();
        let other = second.snapshot();
        assert!(claim(&mut second, &mut b, other, gate.clone(), deadline).is_err());
        assert!(active.check_current().is_ok());
        assert_eq!(active.revocation.capture(&CONTROL, 0), 1);
        assert_eq!(forward(active.session, &mut active.sender), Some(CONTROL));
        drop(active);
        assert_eq!(second.snapshot(), other);
        assert!(b.take().is_none());
        assert!(CaptureClaim::take(gate).is_err());
    }

    #[test]
    fn foreign_sender_cannot_interrupt_another_press() {
        let (mut session, mut registrations) = endpoint();
        let before = session.snapshot();
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut ptt = pressed(&mut session, &mut registrations, before, deadline).unwrap();
        let gate = ptt.revocation.gate.clone();
        assert_eq!(ptt.revocation.capture(&CONTROL, 0), 1);
        assert!(matches!(
            ptt.for_gate(&PairGate::default()),
            Err(SpeechSendError::Scope)
        ));
        let own = ptt.for_gate(&gate).unwrap();
        assert!(own.check_current().is_ok());
        assert_eq!(forward(own.session, &mut own.sender), Some(CONTROL));
    }

    #[test]
    fn wrong_native_pcm_stays_out_of_capture() {
        let (mut session, mut registrations) = endpoint();
        let before = session.snapshot();
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut ptt = pressed(&mut session, &mut registrations, before, deadline).unwrap();
        let mut wrong = CONTROL;
        wrong[FRAME_SAMPLES - 1] -= 1;
        assert_eq!(
            ptt.revocation.capture_fixture(&wrong, &CONTROL, 0),
            Err(SpeechSendError::Capture)
        );
        assert_eq!(forward(ptt.session, &mut ptt.sender), None);
        ptt.revocation
            .capture_fixture(&CONTROL, &CONTROL, 0)
            .unwrap();
        assert_eq!(forward(ptt.session, &mut ptt.sender), Some(CONTROL));
    }

    #[test]
    fn expired_press_does_not_open_a_capture() {
        let (mut session, mut registrations) = endpoint();
        let before = session.snapshot();
        assert!(pressed(&mut session, &mut registrations, before, Instant::now()).is_err());
        assert_eq!(session.snapshot(), before);
        assert!(registrations.take().is_none());
    }

    #[test]
    fn revoked_and_expired_capture_are_purged() {
        for expired in [false, true] {
            let (mut session, mut registrations) = endpoint();
            let before = session.snapshot();
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut ptt = pressed(&mut session, &mut registrations, before, deadline).unwrap();
            let revocation = ptt.revocation.clone();
            assert_eq!(revocation.capture(&CONTROL, 0), 1);
            assert_eq!(forward(ptt.session, &mut ptt.sender), Some(CONTROL));
            assert_eq!(revocation.capture(&CONTROL, 0), 1);
            if expired {
                ptt.deadline = Instant::now();
            } else {
                revocation.revoke();
            }
            assert_eq!(ptt.check_current(), Err(SpeechSendError::Scope));
            assert!(!ptt.session.snapshot().view.microphone_open);
            assert!(!revocation.gate.admit());
            assert!(ptt.sender.is_closed());
            assert_eq!(revocation.capture(&CONTROL, 0), 0);
            assert_eq!(forward(ptt.session, &mut ptt.sender), None);
            assert_eq!(
                ptt.release_checked(&CONTROL, 0),
                Err(SpeechSendError::Scope)
            );
            drop(ptt);
            assert_eq!(revocation.capture(&CONTROL, 0), 0);
            assert!(!revocation.gate.admit());
            assert!(!session.snapshot().view.microphone_open);
        }
    }

    #[tokio::test]
    async fn idle_owner_expires_without_another_frame_or_release() {
        let (mut session, mut registrations) = endpoint();
        let before = session.snapshot();
        let deadline = Instant::now() + Duration::from_millis(50);
        let ptt = pressed(&mut session, &mut registrations, before, deadline).unwrap();
        let revoke = ptt.revocation.clone();
        assert_eq!(revoke.capture(&CONTROL, 0), 1);
        let idle = async move {
            std::future::pending::<()>().await;
            drop(ptt);
        };
        assert_eq!(
            until_expiry(deadline, idle).await,
            Err(SpeechSendError::Scope)
        );
        assert!(!session.snapshot().view.microphone_open);
        assert!(!revoke.gate.admit());
        assert_eq!(revoke.capture(&CONTROL, 0), 0);
    }

    #[test]
    fn stale_release_and_drop_preserve_replacement_capture() {
        for (reconnect, release) in [(false, true), (false, false), (true, true), (true, false)] {
            let (mut session, mut registrations) = endpoint();
            let before = session.snapshot();
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut ptt = pressed(&mut session, &mut registrations, before, deadline).unwrap();
            if reconnect {
                let context = ptt.session.snapshot().context;
                ptt.session.update(context, 4, Update::Lost).unwrap();
                let next = Context::new(context.server, context.identity, SECOND);
                ptt.session.reconnect(next, ID, &KEYS).unwrap();
                authorize(ptt.session);
            } else {
                ptt.release_checked(&CONTROL, 0).unwrap();
            }
            let command = press_command(ptt.session.snapshot(), RequestId::new(3).unwrap());
            ptt.session.submit(command).unwrap();
            let replacement = ptt.session.snapshot();
            let (mut input, mut sender) = registrations.take().unwrap();
            assert_eq!(input.capture(&CONTROL, 0), 1);
            if release {
                let result = ptt.release_checked(&CONTROL, 0);
                assert_eq!(result, Err(SpeechSendError::Scope));
            }
            drop(ptt);
            assert!(matches!(
                pressed(&mut session, &mut registrations, before, deadline),
                Err(SpeechSendError::Scope)
            ));
            assert_eq!(session.snapshot(), replacement);
            assert_eq!(forward(&session, &mut sender), Some(CONTROL));
        }
    }
}
