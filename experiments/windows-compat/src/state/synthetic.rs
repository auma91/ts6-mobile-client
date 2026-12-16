//! Capture registration shared by the SDK speech mode and its offline checks.
//! The only production caller supplies frames from the two fixed lab phrases.
use super::*;
use ts6_audio::{
    CaptureCallback, CaptureGuard, CaptureRegistrations, CaptureSender, CaptureSource,
    FRAME_SAMPLES, PcmFrame,
};
use ts6_session::control::{Intent, SCHEMA};

pub(super) struct Capture {
    input: CaptureCallback,
    sender: CaptureSender,
    // Dropping this guard closes the ring. Keep it for the entire PTT interval.
    guard: CaptureGuard,
    active: Option<Box<PcmFrame>>,
}

impl Capture {
    // The first press stays local. Challenge its stale endpoints after
    // release and again after an independently registered second press.
    pub(super) fn begin(
        app: &mut Control<impl Transport, CaptureSource, impl Clock>,
        registrations: &mut CaptureRegistrations,
        active: &PcmFrame,
        now: u64,
    ) -> Result<Self, &'static str> {
        let mut press = |state: &mut Control<_, CaptureSource, _>, request| {
            let snapshot = state.snapshot();
            state
                .submit(Command {
                    schema: SCHEMA,
                    context: snapshot.context,
                    id: Id::new(request).unwrap(),
                    intent: Intent::Press(snapshot.view.capture_generation),
                })
                .map_err(|_| "speech_press")?;
            Self::open(state, registrations)
        };
        let mut old = press(app, 1)?;
        let local = |pcm: &PcmFrame, guard: &CaptureGuard, _at: u64| {
            if pcm != active || guard.is_closed() {
                return Err("speech_ptt_control");
            }
            Ok(())
        };
        old.frame(app, active, now, local)?;
        old.stop(app, now, Intent::Release, 2)?;
        let mut current = press(app, 3)?;
        if current.input.registration() == old.input.registration()
            || old.input.capture(active, now) != 0
            || old.sender.transmit_next(app, now, |_, _| ()).is_some()
        {
            return Err("speech_ptt_stale");
        }
        current.frame(app, active, now, local)?;
        // The terminal mute control must come from the actual phrase.
        current.active = None;
        Ok(current)
    }

    fn open(
        app: &Control<impl Transport, CaptureSource, impl Clock>,
        registrations: &mut CaptureRegistrations,
    ) -> Result<Self, &'static str> {
        let (input, sender) = registrations.take().ok_or("speech_registration")?;
        let guard = sender.guard(app).ok_or("speech_gate")?;
        Ok(Self {
            input,
            sender,
            guard,
            active: None,
        })
    }

    pub(super) fn frame(
        &mut self,
        app: &Control<impl Transport, CaptureSource, impl Clock>,
        pcm: &PcmFrame,
        now: u64,
        submit: impl FnOnce(&PcmFrame, &CaptureGuard, u64) -> Run,
    ) -> Run {
        if self.input.capture(pcm, now) != 1 {
            return Err("speech_capture");
        }
        self.sender
            .transmit_next(app, now, |frame, at| submit(frame, &self.guard, at))
            .ok_or("speech_stopped")??;
        if self.active.is_none() && pcm.iter().any(|sample| sample.unsigned_abs() > 1000) {
            self.active = Some(Box::new(*pcm));
        }
        Ok(())
    }

    // Challenge the real registration with previously submitted speech.
    // No encoder or SDK callback is reachable from this check.
    pub(super) fn mute(
        &mut self,
        app: &mut Control<impl Transport, CaptureSource, impl Clock>,
        now: u64,
    ) -> Run {
        self.stop(app, now, Intent::Mute, 4)
    }

    fn stop(
        &mut self,
        app: &mut Control<impl Transport, CaptureSource, impl Clock>,
        now: u64,
        intent: Intent,
        request: u64,
    ) -> Run {
        let active = self.active.take();
        let primed = active
            .as_deref()
            .is_some_and(|pcm| self.input.capture(pcm, now) == 1);
        // Always stop capture, even if there is no valid control frame.
        app.submit(Command {
            schema: SCHEMA,
            context: app.snapshot().context,
            id: Id::new(request).unwrap(),
            intent,
        })
        .map_err(|_| "speech_mute")?;
        let active = active.ok_or("speech_silent_control")?;
        if !primed {
            return Err("speech_pre_mute");
        }
        if app.snapshot().view.microphone_open
            || !self.guard.is_closed()
            || !self.sender.is_closed()
            || self.input.capture(&*active, now) != 0
            || self.sender.transmit_next(app, now, |_, _| ()).is_some()
        {
            return Err("speech_gate");
        }
        Ok(())
    }
}

/// No device or network decoder. Only the local ledger's matched phrase
/// can supply the receiver's in-memory callback.
pub(super) struct Playback {
    writer: ts6_audio::PlaybackWriter,
    callback: ts6_audio::PlaybackCallback,
    active: Option<Box<PcmFrame>>,
}

impl Playback {
    pub(super) fn open(
        app: &mut Control<impl Transport, CaptureSource, impl Clock>,
    ) -> Result<Self, &'static str> {
        let (writer, callback) = app
            .start_playback(app.snapshot().cursor())
            .map_err(|_| "speech_route")?;
        let mut route = Self {
            writer,
            callback,
            active: None,
        };
        // A stale frame might match the next positive control exactly.
        route.expect_empty()?;
        Ok(route)
    }

    pub(super) fn render(&mut self, pcm: &PcmFrame) -> Run {
        let mut rendered = [0; FRAME_SAMPLES];
        if !self.writer.queue(pcm)
            || self.callback.render(&mut rendered) != FRAME_SAMPLES
            || &rendered != pcm
        {
            return Err("speech_render");
        }
        if self.active.is_none()
            && rendered
                .as_chunks::<{ FRAME_SAMPLES / 2 }>()
                .0
                .iter()
                .all(|half| half.iter().any(|sample| sample.unsigned_abs() > 1000))
        {
            self.active = Some(Box::new(rendered));
        }
        Ok(())
    }

    fn prime(&mut self, active: &PcmFrame) -> Run {
        let mut prefix = [0; FRAME_SAMPLES / 2];
        if !self.writer.queue(active)
            || self.callback.render(&mut prefix) != prefix.len()
            || prefix != active[..prefix.len()]
            || !self.writer.queue(active)
        {
            return Err("speech_prime_output");
        }
        Ok(())
    }

    fn silence(&mut self, control: &PcmFrame) -> Run {
        if self.writer.queue(control) {
            return Err("speech_residual");
        }
        self.expect_empty()
    }

    fn expect_empty(&mut self) -> Run {
        let mut output = [i16::MAX; FRAME_SAMPLES * 2];
        if self.callback.render(&mut output) != 0 || output.iter().any(|&s| s != 0) {
            return Err("speech_residual");
        }
        Ok(())
    }

    // Exercise both partial and queued audio. Keep the retired endpoint
    // alive until the replacement route has rendered its positive control.
    pub(super) fn deafen_and_close(
        &mut self,
        app: &mut Control<impl Transport, CaptureSource, impl Clock>,
    ) -> Run {
        let active = self.active.take().ok_or("speech_quiet_output")?;
        if app.snapshot().view.microphone_open {
            return Err("speech_not_muted");
        }
        self.prime(&active)?;
        for (request, on) in [(5, true), (6, false)] {
            app.submit(Command {
                schema: SCHEMA,
                context: app.snapshot().context,
                id: Id::new(request).unwrap(),
                intent: Intent::Deafen(on),
            })
            .map_err(|_| "speech_deafen")?;
            let view = app.snapshot().view;
            if view.deafened != on || view.microphone_open {
                return Err("speech_deafen_state");
            }
            self.silence(&active)?;
        }
        let mut restored = Self::open(app)?;
        restored.render(&active)?;
        self.silence(&active)?;
        restored.prime(&active)?;
        if app.snapshot().view.microphone_open {
            return Err("speech_capture_reopened");
        }
        app.close();
        if app.snapshot().view.microphone_open || app.snapshot().view.phase != Phase::Closed {
            return Err("speech_close");
        }
        restored.silence(&active)
    }
}

#[cfg(test)]
mod fixtures {
    include!("../../../../crates/audio/tests/common/mod.rs");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queued_audio_cannot_pass_the_initial_silence_check() {
        let (mut app, _) = fixtures::session();
        let mut playback = Playback::open(&mut app).unwrap();
        assert!(playback.writer.queue(&[2100; FRAME_SAMPLES]));
        assert_eq!(playback.expect_empty(), Err("speech_residual"));
    }

    #[test]
    fn deafen_clears_partial_and_pending_playback_before_reopening() {
        let (mut app, _) = fixtures::session();
        let mut playback = Playback::open(&mut app).unwrap();
        let mut partial = [0; FRAME_SAMPLES];
        partial[..FRAME_SAMPLES / 2].fill(2000);
        playback.render(&partial).unwrap();
        assert_eq!(
            playback.deafen_and_close(&mut app),
            Err("speech_quiet_output")
        );
        playback.render(&[2100; FRAME_SAMPLES]).unwrap();
        playback.deafen_and_close(&mut app).unwrap();
        assert_eq!(app.snapshot().view.phase, Phase::Closed);
        assert!(playback.render(&[2100; FRAME_SAMPLES]).is_err());
    }
    #[test]
    fn silence_cannot_supply_the_mute_control() {
        let (mut app, mut registrations) = fixtures::session();
        fixtures::press(&mut app, 1);
        let mut capture = Capture::open(&app, &mut registrations).unwrap();
        capture
            .frame(&app, &[0; FRAME_SAMPLES], 0, |_, _, _| Ok(()))
            .unwrap();
        assert_eq!(capture.mute(&mut app, 20), Err("speech_silent_control"));
        assert!(!app.snapshot().view.microphone_open);
        assert!(capture.guard.is_closed());
    }

    #[cfg(feature = "lab-speech")]
    #[test]
    #[ignore = "coordinator only, local Windows speech synthesis to memory"]
    fn both_generated_tracks_cross_capture_and_stop_on_mute() {
        use ts6_codec_probe::track::Track;
        for mut track in Track::pair().unwrap() {
            let (mut app, mut registrations) = fixtures::session();
            let mut capture = Capture::begin(
                &mut app,
                &mut registrations,
                track.active_control().unwrap(),
                0,
            )
            .unwrap();
            let (mut receiver, _) = fixtures::session();
            let mut playback = Playback::open(&mut receiver).unwrap();
            let start = Instant::now();
            let mut count = 0u16;
            while let Some(pcm) = track.next_frame().copied() {
                let now = u64::from(count) * ts6_audio::FRAME_MS;
                capture
                    .frame(&app, &pcm, now, |frame, guard, at| {
                        assert!(!guard.is_closed());
                        let time = start + Duration::from_millis(at);
                        let encoded = track.encode(frame, time).unwrap();
                        let decoded = track.observe(&encoded, count, time).unwrap();
                        playback.render(&decoded)
                    })
                    .unwrap();
                count += 1;
            }
            capture
                .mute(&mut app, u64::from(count) * ts6_audio::FRAME_MS)
                .unwrap();
            playback.deafen_and_close(&mut receiver).unwrap();
            let report = track.finish().unwrap();
            assert!(report.sent > 1);
            assert_eq!(report.matched, report.sent);
            println!("local_capture_frames={}", report.matched);
        }
    }

    #[test]
    fn release_retires_the_first_registration_and_never_primes_the_live_phrase() {
        let (mut app, mut registrations) = fixtures::session();
        assert!(matches!(
            Capture::begin(&mut app, &mut registrations, &[0; FRAME_SAMPLES], 0),
            Err("speech_silent_control")
        ));
        assert!(!app.snapshot().view.microphone_open);
        let (mut app, mut registrations) = fixtures::session();
        let mut capture =
            Capture::begin(&mut app, &mut registrations, &[2100; FRAME_SAMPLES], 0).unwrap();
        assert!(app.snapshot().view.microphone_open);
        assert_eq!(capture.mute(&mut app, 20), Err("speech_silent_control"));
        assert!(!app.snapshot().view.microphone_open);
    }

    #[test]
    fn multiple_frames_share_capture_until_mute_clears_queued_and_new_speech() {
        let (mut app, mut registrations) = fixtures::session();
        fixtures::press(&mut app, 1);
        let mut capture = Capture::open(&app, &mut registrations).unwrap();
        let mut deliveries = 0;
        for (now, sample) in [(0, 0), (20, 1900), (40, 2200)] {
            let input = [sample; FRAME_SAMPLES];
            capture
                .frame(&app, &input, now, |pcm, guard, at| {
                    assert!(!guard.is_closed());
                    assert_eq!(at, now);
                    assert_eq!(pcm, &input);
                    deliveries += 1;
                    Ok(())
                })
                .unwrap();
        }
        capture.mute(&mut app, 60).unwrap();
        assert_eq!(deliveries, 3);
        assert!(
            capture
                .frame(&app, &[1900; FRAME_SAMPLES], 80, |_, _, _| panic!("muted"))
                .is_err()
        );
    }
}
