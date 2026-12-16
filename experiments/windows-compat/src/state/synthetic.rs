//! Capture registration shared by the SDK speech mode and its offline checks.
//! The only production caller supplies frames from the two fixed lab phrases.
use super::*;
use ts6_audio::{
    CaptureCallback, CaptureGuard, CaptureRegistrations, CaptureSender, CaptureSource, PcmFrame,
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
    pub(super) fn open(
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
        let active = self.active.take();
        let primed = active
            .as_deref()
            .is_some_and(|pcm| self.input.capture(pcm, now) == 1);
        // Always apply mute, even if there is no valid control frame.
        app.submit(Command {
            schema: SCHEMA,
            context: app.snapshot().context,
            id: Id::new(2).unwrap(),
            intent: Intent::Mute,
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

#[cfg(test)]
mod fixtures {
    include!("../../../../crates/audio/tests/common/mod.rs");
}

#[cfg(test)]
mod tests {
    use super::*;
    use ts6_audio::FRAME_SAMPLES;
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
            fixtures::press(&mut app, 1);
            let mut capture = Capture::open(&app, &mut registrations).unwrap();
            let start = Instant::now();
            let mut count = 0u16;
            while let Some(pcm) = track.next_frame().copied() {
                let now = u64::from(count) * ts6_audio::FRAME_MS;
                capture
                    .frame(&app, &pcm, now, |frame, guard, at| {
                        assert!(!guard.is_closed());
                        let time = start + Duration::from_millis(at);
                        let encoded = track.encode(frame, time).unwrap();
                        track.observe(&encoded, count, time).unwrap();
                        Ok(())
                    })
                    .unwrap();
                count += 1;
            }
            capture
                .mute(&mut app, u64::from(count) * ts6_audio::FRAME_MS)
                .unwrap();
            let report = track.finish().unwrap();
            assert!(report.sent > 1);
            assert_eq!(report.matched, report.sent);
            println!("local_capture_frames={}", report.matched);
        }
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
