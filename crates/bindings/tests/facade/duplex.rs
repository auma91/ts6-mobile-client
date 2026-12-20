use super::*;
use ts6_audio::{capture_source, CaptureRegistrations, CaptureSource, FRAME_SAMPLES};

type Endpoint = Session<MockTransport, CaptureSource, FakeClock>;

#[derive(Default)]
struct Probe {
    now: std::cell::Cell<u64>,
    callback: std::cell::RefCell<Option<ts6_audio::PlaybackCallback>>,
    rendered: std::cell::Cell<Option<(usize, i16)>>,
}

impl Probe {
    fn observe(&self) {
        if let Some(mut callback) = self.callback.take() {
            let mut sample = [9];
            self.rendered
                .set(Some((callback.render(&mut sample), sample[0])));
        }
    }
}

impl Transport for &Probe {
    fn enqueue(&mut self, _: Command) -> Result<(), Error> {
        Ok(())
    }
    fn complete(&mut self, _: Context, _: NonZeroU64) {
        self.observe();
    }
    fn cancel(&mut self, _: Context, _: NonZeroU64) {
        self.observe();
    }
    fn disconnect(&mut self, _: Context) {
        self.observe();
    }
}

#[test]
fn contradictory_move_denial_silences_playback_before_completion() {
    let probe = Probe::default();
    let s = moving(&probe);
    let c = s.snapshot().context;
    s.update(c, 1, Update::Placement(id(5))).unwrap();
    let (mut writer, callback) = s.start_playback(s.snapshot().cursor()).unwrap();
    assert!(writer.queue(&[24; FRAME_SAMPLES]));
    probe.callback.replace(Some(callback));
    s.update(c, 2, Update::Ack(id(1), false)).unwrap();
    assert_eq!(probe.rendered.get(), Some((0, 0)));
    assert_eq!(s.snapshot().view.phase, Phase::Reconnecting);
}

impl ts6_session::ports::Clock for &Probe {
    fn now_ms(&self) -> u64 {
        self.now.get()
    }
}

fn moving(probe: &Probe) -> Session<&Probe, CaptureSource, &Probe> {
    let (source, _) = capture_source();
    let s = Session::open(
        Control::ready(candidate(), id(4), &keys(candidate()), probe, source, probe).unwrap(),
    );
    s.submit(command(s.snapshot().context, 1, Intent::Move(id(5))))
        .unwrap();
    s
}

#[test]
fn playback_admission_drives_move_timeout_even_without_a_host_tick() {
    let probe = Probe::default();
    let s = moving(&probe);
    let cursor = s.snapshot().cursor();
    let (mut writer, callback) = s.start_playback(cursor).unwrap();
    assert!(writer.queue(&[24; FRAME_SAMPLES]));
    probe.callback.replace(Some(callback));
    probe.now.set(ts6_session::control::ACK_TIMEOUT_MS);
    assert!(matches!(s.start_playback(cursor), Err(Error::NotReady)));
    assert_eq!(s.snapshot().view.phase, Phase::Reconnecting);
    assert_eq!(probe.rendered.get(), Some((0, 0)));
    assert!(!writer.queue(&[24; FRAME_SAMPLES]));
}

#[test]
fn playback_is_silent_inside_transport_teardown() {
    for update in [
        Update::Lost,
        Update::Placement(id(5)),
        Update::MoveConfirmed(id(9), id(5)),
    ] {
        let probe = Probe::default();
        let (source, _) = capture_source();
        let s = Session::open(
            Control::ready(
                candidate(),
                id(4),
                &keys(candidate()),
                &probe,
                source,
                FakeClock::default(),
            )
            .unwrap(),
        );
        let c = s.snapshot().context;
        if update != Update::Lost {
            s.submit(command(
                c,
                1,
                Intent::Send {
                    target: Target::Channel(id(4)),
                    draft: id(2),
                },
            ))
            .unwrap();
        }
        let (mut writer, callback) = s.start_playback(s.snapshot().cursor()).unwrap();
        assert!(writer.queue(&[52; FRAME_SAMPLES]));
        probe.callback.replace(Some(callback));
        let result = s.update(c, 1, update);
        if matches!(update, Update::MoveConfirmed(..)) {
            assert_eq!(result, Err(Error::WrongTarget));
        } else {
            result.unwrap();
        }
        assert_eq!(probe.rendered.get(), Some((0, 0)), "{update:?}");
    }
}

fn endpoint() -> (Endpoint, CaptureRegistrations) {
    let (source, registrations) = capture_source();
    let channel = id(4);
    let session = Session::open(
        Control::ready(
            candidate(),
            channel,
            &keys(candidate()),
            MockTransport::default(),
            source,
            FakeClock::default(),
        )
        .unwrap(),
    );
    open_microphone(&session, channel);
    (session, registrations)
}

fn open_microphone(session: &Endpoint, channel: NonZeroU64) {
    let context = session.snapshot().context;
    session
        .update(
            context,
            1,
            Update::Permissions(
                channel,
                Permissions {
                    talk: Capability::Available(Evidence::Synthetic),
                    ..Permissions::default()
                },
            ),
        )
        .unwrap();
    session
        .update(context, 2, Update::MicPermission(true))
        .unwrap();
    let generation = session.snapshot().view.capture_generation;
    session
        .submit(command(context, 1, Intent::Press(generation)))
        .unwrap();
}

#[test]
fn two_rust_sessions_exchange_pcm_only_from_their_own_capture() {
    let (a, mut ar) = endpoint();
    let (b, mut br) = endpoint();
    let (before_a, before_b) = (a.snapshot(), b.snapshot());
    assert_eq!(before_a.context.server, before_b.context.server);
    assert_eq!(before_a.context.identity, before_b.context.identity);
    assert_eq!(before_a.context.epoch, before_b.context.epoch);
    assert_eq!(before_a.view.channel, before_b.view.channel);
    assert!(before_a.view.microphone_open && before_b.view.microphone_open);
    assert!(a.take_capture(&mut br).is_none());
    assert_eq!(a.snapshot(), before_a);
    assert_eq!(b.snapshot(), before_b);
    let (mut ac, mut at) = a.take_capture(&mut ar).unwrap();
    let (mut bc, mut bt) = b.take_capture(&mut br).unwrap();
    assert!(a.take_capture(&mut ar).is_none());
    assert!(b.take_capture(&mut br).is_none());
    let (mut aw, mut ao) = a.start_playback(a.snapshot().cursor()).unwrap();
    let (mut bw, mut bo) = b.start_playback(b.snapshot().cursor()).unwrap();
    let left = [213; FRAME_SAMPLES];
    let right = [-782; FRAME_SAMPLES];
    assert_eq!(ac.capture(&left, 20), 1);
    assert_eq!(bc.capture(&right, 20), 1);
    assert_eq!(a.transmit_next(&mut bt, 40, |_, _| panic!()), None::<()>);
    assert_eq!(
        a.transmit_next(&mut at, 40, |pcm, ms| (bw.queue(pcm), ms)),
        Some((true, 20))
    );
    assert_eq!(
        b.transmit_next(&mut bt, 40, |pcm, ms| (aw.queue(pcm), ms)),
        Some((true, 20))
    );
    let mut out = [0; FRAME_SAMPLES];
    assert_eq!(ao.render(&mut out), out.len());
    assert_eq!(out, right);
    assert_eq!(bo.render(&mut out), out.len());
    assert_eq!(out, left);
    a.submit(command(a.snapshot().context, 2, Intent::Mute))
        .unwrap();
    assert_eq!(ac.capture(&left, 40), 0);
    assert!(aw.queue(&right));
    assert_eq!(ao.render(&mut out), out.len());
    assert_eq!(out, right);
}

#[test]
fn muted_and_closed_sessions_cannot_claim_capture() {
    let (a, mut ar) = endpoint();
    let (b, mut br) = endpoint();
    a.submit(command(a.snapshot().context, 2, Intent::Mute))
        .unwrap();
    assert!(a.take_capture(&mut ar).is_none());
    assert!(a.take_capture(&mut br).is_none());
    ready(a.close());
    assert!(a.take_capture(&mut br).is_none());
    assert!(b.take_capture(&mut br).is_some());
}

#[test]
fn replacement_retires_only_the_old_stream_and_stale_interrupts_are_ignored() {
    let (s, _) = endpoint();
    let cursor = s.snapshot().cursor();
    let (mut old, mut previous) = s.start_playback(cursor).unwrap();
    let pcm = [57; FRAME_SAMPLES];
    assert!(old.queue(&pcm));
    let (mut writer, mut current) = s.start_playback(cursor).unwrap();
    assert!(!old.queue(&pcm));
    let mut out = pcm;
    assert_eq!(previous.render(&mut out), 0);
    assert_eq!(out, [0; FRAME_SAMPLES]);
    assert!(writer.queue(&pcm));
    assert_eq!(
        s.update(cursor.context, 2, Update::Interrupted),
        Err(Error::Duplicate)
    );
    assert_eq!(current.render(&mut out), out.len());
    assert_eq!(out, pcm);
    assert!(writer.queue(&pcm));
    drop(s);
    assert!(!writer.queue(&pcm));
    assert_eq!(current.render(&mut out), 0);
    assert_eq!(out, [0; FRAME_SAMPLES]);
}

#[test]
fn activated_capture_and_playback_retire_together_on_room_change() {
    let (s, mut registrations) = endpoint();
    let settings = ts6_audio::VoiceActivation::new(1000, 500, 0).unwrap();
    let (mut input, mut sender) = registrations.take_voice_activation(settings).unwrap();
    let cursor = s.snapshot().cursor();
    let (mut writer, mut output) = s.start_playback(cursor).unwrap();
    let remote = [-2400; FRAME_SAMPLES];
    let local = [1200; FRAME_SAMPLES];
    let mut rendered = [0; FRAME_SAMPLES];
    assert!(writer.queue(&remote));
    let start = Barrier::new(2);
    thread::scope(|scope| {
        let capture = scope.spawn(|| {
            start.wait();
            assert_eq!(input.capture(&[600; FRAME_SAMPLES], 0), 0);
            assert_eq!(input.capture(&local[..480], 20), 0);
            assert_eq!(input.capture(&local[480..], 30), 1);
        });
        start.wait();
        assert_eq!(output.render(&mut rendered), FRAME_SAMPLES);
        assert_eq!(rendered, remote);
        capture.join().unwrap();
    });
    assert_eq!(
        s.transmit_next(&mut sender, 40, |pcm, ms| (*pcm, ms)),
        Some((local, 20))
    );

    // Leave a complete and a partial frame in each direction.
    assert_eq!(input.capture(&[600; FRAME_SAMPLES + 480], 40), 1);
    assert!(writer.queue(&remote));
    assert!(writer.queue(&remote));
    assert_eq!(output.render(&mut rendered[..480]), 480);
    s.update(cursor.context, 3, Update::Placement(id(8)))
        .unwrap();
    assert_eq!(s.snapshot().view.channel, Some(id(8)));
    assert!(!s.snapshot().view.microphone_open);
    assert!(sender.is_closed());
    assert_eq!(input.capture(&local[480..], 70), 0);
    assert_eq!(
        s.transmit_next(&mut sender, 80, |_, _| panic!()),
        None::<()>
    );
    assert!(!writer.queue(&remote));
    assert_eq!(output.render(&mut rendered), 0);
    assert_eq!(rendered, [0; FRAME_SAMPLES]);
    assert!(s.start_playback(cursor).is_err());
    let (mut fresh, mut playback) = s.start_playback(s.snapshot().cursor()).unwrap();
    let new_room = [3300; FRAME_SAMPLES];
    assert!(fresh.queue(&new_room));
    assert_eq!(playback.render(&mut rendered), FRAME_SAMPLES);
    assert_eq!(rendered, new_room);
    assert_eq!(playback.render(&mut rendered), 0);
    assert_eq!(rendered, [0; FRAME_SAMPLES]);
    assert!(registrations.take_voice_activation(settings).is_none());
}

#[test]
fn revoke_queued_capture_and_partial_playback_even_with_endpoints_retained() {
    for event in 0..7 {
        let (s, mut registrations) = endpoint();
        let (mut capture, mut sender) = registrations.take().unwrap();
        let cursor = s.snapshot().cursor();
        let (mut writer, mut playback) = s.start_playback(cursor).unwrap();
        let pcm = [42; FRAME_SAMPLES];
        assert_eq!(capture.capture(&pcm, 0), 1);
        assert!(writer.queue(&pcm));
        assert!(writer.queue(&pcm));
        assert_eq!(playback.render(&mut [0; 8]), 8);
        let c = cursor.context;
        match event {
            0 => s.interrupt().unwrap(),
            1 => s.update(c, 3, Update::Interrupted).unwrap(),
            2 => s.update(c, 3, Update::Placement(id(8))).unwrap(),
            3 => s.update(c, 3, Update::Lost).unwrap(),
            4 => s.submit(command(c, 2, Intent::Deafen(true))).unwrap(),
            5 => {
                ready(s.close());
            }
            _ => assert_eq!(
                s.update(c, 3, Update::MoveConfirmed(id(20), id(8))),
                Err(Error::WrongTarget)
            ),
        }
        assert!(s.start_playback(cursor).is_err());
        assert_eq!(
            s.transmit_next(&mut sender, 20, |_, _| panic!()),
            None::<()>
        );
        assert!(!writer.queue(&pcm));
        let mut out = pcm;
        assert_eq!(playback.render(&mut out), 0);
        assert_eq!(out, [0; FRAME_SAMPLES]);
        if matches!(event, 3..=5) {
            assert!(s.start_playback(s.snapshot().cursor()).is_err());
        }
    }
}

#[test]
fn loss_then_same_channel_reconnect_keeps_old_duplex_endpoints_retired() {
    let (session, mut registrations) = endpoint();
    let before = session.snapshot();
    let channel = before.view.channel.unwrap();
    let (mut old_capture, mut old_sender) = registrations.take().unwrap();
    let (mut old_writer, mut old_playback) = session.start_playback(before.cursor()).unwrap();
    let old_capture_pcm = [142; FRAME_SAMPLES];
    let old_playback_pcm = [-252; FRAME_SAMPLES];
    assert_eq!(old_capture.capture(&old_capture_pcm, 20), 1);
    assert!(old_writer.queue(&old_playback_pcm));
    assert!(old_writer.queue(&old_playback_pcm));
    let mut partial = [0; 8];
    assert_eq!(old_playback.render(&mut partial), partial.len());
    assert_eq!(partial, [-252; 8]);

    let old = before.context;
    session.update(old, 3, Update::Lost).unwrap();
    assert_eq!(session.snapshot().view.phase, Phase::Reconnecting);
    let retry = Context::new(old.server, old.identity, id(old.epoch.get() + 1));
    session.reconnect(retry, channel, &keys(retry)).unwrap();
    let after = session.snapshot();
    assert_eq!(after.view.phase, Phase::Ready);
    assert_eq!(after.view.channel, Some(channel));
    assert_eq!(after.context.epoch, retry.epoch);
    assert!(!after.view.microphone_open);

    open_microphone(&session, channel);
    let (mut capture, mut sender) = registrations.take().unwrap();
    let (mut writer, mut playback) = session.start_playback(session.snapshot().cursor()).unwrap();
    let fresh_capture_pcm = [363; FRAME_SAMPLES];
    let fresh_playback_pcm = [-474; FRAME_SAMPLES];
    assert_eq!(capture.capture(&fresh_capture_pcm, 40), 1);
    assert!(writer.queue(&fresh_playback_pcm));

    // The old capture frame is still within the send age limit at 60 ms.
    assert_eq!(old_capture.capture(&old_capture_pcm, 60), 0);
    assert_eq!(
        session.transmit_next(&mut old_sender, 60, |pcm, ms| (*pcm, ms)),
        None
    );
    assert!(!old_writer.queue(&old_playback_pcm));
    let mut out = old_playback_pcm;
    assert_eq!(old_playback.render(&mut out), 0);
    assert_eq!(out, [0; FRAME_SAMPLES]);

    assert_eq!(
        session.transmit_next(&mut sender, 60, |pcm, ms| (*pcm, ms)),
        Some((fresh_capture_pcm, 40))
    );
    assert_eq!(playback.render(&mut out), FRAME_SAMPLES);
    assert_eq!(out, fresh_playback_pcm);
    assert_eq!(session.transmit_next(&mut sender, 60, |pcm, _| *pcm), None);
    assert_eq!(playback.render(&mut out), 0);
    assert_eq!(out, [0; FRAME_SAMPLES]);
}
