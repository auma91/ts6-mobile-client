use std::{
    num::NonZeroU64,
    sync::{Arc, Barrier},
    thread,
    time::{Duration, Instant},
};
use ts6_audio::{
    capture_source, playback, CaptureRegistrations, CaptureSource, PcmFrame, FRAME_MS,
    FRAME_SAMPLES, MAX_CAPTURE_AGE_MS, RING_FRAMES,
};
use ts6_session::{
    control::{
        Capability, Command, Context, Control, Error, Evidence, Intent, Permissions, Update, SCHEMA,
    },
    ports::mock::{FakeClock, MockKey, MockTransport},
};

type Session = Control<MockTransport, CaptureSource, FakeClock>;

fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

fn session() -> (Session, CaptureRegistrations) {
    let candidate = Context::new(id(7), id(8), id(1));
    let keys = MockKey {
        server: candidate.server,
        identity: candidate.identity,
        locked: false,
    };
    let (source, registrations) = capture_source();
    let channel = id(9);
    let mut session = Control::ready(
        candidate,
        channel,
        &keys,
        MockTransport::default(),
        source,
        FakeClock::default(),
    )
    .unwrap();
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
    (session, registrations)
}

fn submit(session: &mut Session, request: u64, intent: Intent) {
    session
        .submit(Command {
            context: session.snapshot().context,
            id: id(request),
            intent,
            schema: SCHEMA,
        })
        .unwrap();
}

fn press(session: &mut Session, request: u64) {
    submit(
        session,
        request,
        Intent::Press(session.snapshot().view.capture_generation),
    );
}

// Original deterministic 1 kHz triangle wave sampled at 48 kHz.
fn tone() -> PcmFrame {
    std::array::from_fn(|sample| {
        let phase = (sample % 48) as i16;
        (24 - (phase * 2 - 48).abs()) * 400
    })
}

#[test]
fn capture_framing_deadlines_and_overrun_are_bounded() {
    let (mut session, mut registrations) = session();
    assert!(registrations.take().is_none());
    press(&mut session, 1);
    let (mut callback, mut sender) = registrations.take().unwrap();
    assert!(registrations.take().is_none());
    let tone = tone();
    assert_eq!(callback.capture(&tone[..96], 10), 0);
    let tail = [&tone[96..], &tone[..]].concat();
    assert_eq!(callback.capture(&tail, 12), 2);
    assert_eq!(
        sender.transmit_next(&session, 50, |pcm, timestamp| (*pcm, timestamp)),
        Some((tone, 10))
    );
    assert_eq!(
        sender.transmit_next(&session, 50, |pcm, timestamp| (*pcm, timestamp)),
        Some((tone, 30))
    );

    for slot in 0..=RING_FRAMES {
        assert_eq!(
            callback.capture(&[slot as i16; FRAME_SAMPLES], 100 + slot as u64 * FRAME_MS),
            usize::from(slot < RING_FRAMES)
        );
    }
    let now = 101 + MAX_CAPTURE_AGE_MS;
    assert_eq!(
        sender.transmit_next(&session, now, |pcm, timestamp| (pcm[0], timestamp)),
        Some((1, 120))
    );
    for slot in 2..RING_FRAMES {
        assert_eq!(
            sender.transmit_next(&session, now, |pcm, _| pcm[0]),
            Some(slot as i16)
        );
    }
    assert!(sender.transmit_next(&session, now, |_, _| ()).is_none());
    let stats = sender.stats();
    assert_eq!(stats.overrun_frames, 1);
    assert_eq!(stats.expired_frames, 1);
}

#[test]
fn queued_pcm_can_only_transmit_on_its_original_session() {
    let (mut first, mut first_registrations) = session();
    let (mut second, mut second_registrations) = session();
    press(&mut first, 1);
    press(&mut second, 1);
    let (mut first_input, mut first_sender) = first_registrations.take().unwrap();
    let (second_input, _second_sender) = second_registrations.take().unwrap();
    assert_eq!(
        first.snapshot().context.epoch,
        second.snapshot().context.epoch
    );
    assert_ne!(first.snapshot().context, second.snapshot().context);
    assert_ne!(first_input.registration(), second_input.registration());
    let release = Command {
        schema: SCHEMA,
        context: first.snapshot().context,
        id: id(2),
        intent: Intent::Release,
    };
    assert_eq!(second.submit(release), Err(Error::Stale));
    assert!(second.can_transmit_audio(second_input.registration()));
    assert_eq!(first_input.capture(&tone(), 0), 1);
    assert!(first_sender
        .transmit_next(&second, 20, |_, _| unreachable!())
        .is_none());
    assert_eq!(
        first_sender.transmit_next(&first, 20, |pcm, _| *pcm),
        Some(tone())
    );
}

#[test]
fn release_deafen_route_change_and_close_discard_original_tokens() {
    let (mut session, mut registrations) = session();
    let tone = tone();
    press(&mut session, 1);
    let (mut old_callback, mut old_sender) = registrations.take().unwrap();
    assert_eq!(old_callback.capture(&tone, 0), 1);
    let old = old_callback.registration();

    submit(&mut session, 2, Intent::Release);
    assert!(!session.can_transmit_audio(old));
    assert_eq!(old_callback.capture(&tone, 20), 0);
    assert!(old_sender
        .transmit_next(&session, 20, |_, _| unreachable!())
        .is_none());

    press(&mut session, 3);
    let (mut callback, mut sender) = registrations.take().unwrap();
    assert_ne!(old, callback.registration());
    assert_eq!(old_callback.capture(&tone, 40), 0);
    assert!(old_sender
        .transmit_next(&session, 40, |_, _| unreachable!())
        .is_none());
    assert_eq!(callback.capture(&tone, 40), 1);
    assert!(sender.transmit_next(&session, 60, |_, _| ()).is_some());
    assert_eq!(callback.capture(&tone, 60), 1);

    submit(&mut session, 4, Intent::Deafen(true));
    assert_eq!(callback.capture(&tone, 80), 0);
    assert!(sender
        .transmit_next(&session, 80, |_, _| unreachable!())
        .is_none());
    submit(&mut session, 5, Intent::Deafen(false));
    assert!(registrations.take().is_none());
    assert!(!session.snapshot().view.microphone_open);

    press(&mut session, 6);
    let (mut callback, mut sender) = registrations.take().unwrap();
    assert_eq!(callback.capture(&tone, 80), 1);
    session.interrupt();
    assert!(registrations.take().is_none());
    assert_eq!(callback.capture(&tone, 100), 0);
    assert!(sender
        .transmit_next(&session, 100, |_, _| unreachable!())
        .is_none());
    assert!(!session.snapshot().view.microphone_open);

    press(&mut session, 7);
    let (mut callback, mut sender) = registrations.take().unwrap();
    assert_eq!(callback.capture(&tone, 100), 1);
    session.close();
    assert_eq!(callback.capture(&tone, 120), 0);
    assert!(sender
        .transmit_next(&session, 120, |_, _| unreachable!())
        .is_none());
}

#[test]
fn interrupted_device_can_quiesce_after_new_registration() {
    let (mut session, mut registrations) = session();
    press(&mut session, 1);
    let (mut old_callback, mut old_sender) = registrations.take().unwrap();
    let started = Arc::new(Barrier::new(2));
    let restarted = Arc::new(Barrier::new(2));
    let device = {
        let started = Arc::clone(&started);
        let restarted = Arc::clone(&restarted);
        thread::spawn(move || {
            let tone = tone();
            assert_eq!(old_callback.capture(&tone, 0), 1);
            started.wait();
            for _ in 0..512 {
                old_callback.capture(&tone, 20);
            }
            restarted.wait();
            for _ in 0..512 {
                assert_eq!(old_callback.capture(&tone, 20), 0);
            }
        })
    };
    started.wait();
    session.interrupt();
    press(&mut session, 2);
    let (mut callback, mut sender) = registrations.take().unwrap();
    restarted.wait();
    device.join().unwrap();
    assert!(old_sender
        .transmit_next(&session, 40, |_, _| unreachable!())
        .is_none());
    assert_eq!(callback.capture(&tone(), 40), 1);
    assert_eq!(
        sender.transmit_next(&session, 60, |pcm, _| *pcm),
        Some(tone())
    );
}

#[test]
fn duplex_ring_stress_preserves_pcm_and_progress() {
    const FRAMES: i16 = 10_000;
    let (mut session, mut registrations) = session();
    press(&mut session, 1);
    let (mut input, mut sender) = registrations.take().unwrap();
    let (mut writer, mut output) = playback();
    let started = Arc::new(Barrier::new(2));
    let device = {
        let started = Arc::clone(&started);
        thread::spawn(move || {
            let mut timings = Vec::with_capacity(FRAMES as usize * 2);
            let mut next_input = 1;
            let mut next_output = 1;
            let mut buffer = [0; FRAME_SAMPLES];
            started.wait();
            let expires = Instant::now() + Duration::from_secs(15);
            while next_input <= FRAMES || next_output <= FRAMES {
                assert!(Instant::now() < expires, "device progress deadline");
                let mut progressed = false;
                if next_input <= FRAMES {
                    let pcm = [next_input; FRAME_SAMPLES];
                    let before = Instant::now();
                    if input.capture(&pcm, 0) == 1 {
                        timings.push(before.elapsed().as_nanos());
                        next_input += 1;
                        progressed = true;
                    }
                }
                if next_output <= FRAMES {
                    let before = Instant::now();
                    if output.render(&mut buffer) == FRAME_SAMPLES {
                        timings.push(before.elapsed().as_nanos());
                        assert_eq!(buffer, [-next_output; FRAME_SAMPLES]);
                        next_output += 1;
                        progressed = true;
                    } else {
                        assert_eq!(buffer, [0; FRAME_SAMPLES]);
                    }
                }
                if !progressed {
                    thread::yield_now();
                }
            }
            // Keep the input registration alive until the sender drains it.
            (input, output, timings)
        })
    };
    started.wait();
    let before = Instant::now();
    let expires = before + Duration::from_secs(15);
    let mut next_input = 1;
    let mut next_output = 1;
    while next_input <= FRAMES || next_output <= FRAMES {
        assert!(Instant::now() < expires, "worker progress deadline");
        let mut progressed = false;
        if next_output <= FRAMES && writer.queue(&[-next_output; FRAME_SAMPLES]) {
            next_output += 1;
            progressed = true;
        }
        if next_input <= FRAMES
            && sender
                .transmit_next(&session, 20, |pcm, _| {
                    assert_eq!(pcm, &[next_input; FRAME_SAMPLES]);
                })
                .is_some()
        {
            next_input += 1;
            progressed = true;
        }
        if !progressed {
            thread::yield_now();
        }
    }
    let (_input, _output, mut timings) = device.join().unwrap();
    assert_eq!(timings.len(), FRAMES as usize * 2);
    assert_eq!(sender.stats().expired_frames, 0);
    timings.sort_unstable();
    eprintln!(
        "{FRAMES} frames per direction in {:?}; successful callback p95={} ns, p99={} ns, max={} ns; capture overruns={}, playback overruns={}, underrun samples={}",
        before.elapsed(),
        timings[timings.len() * 95 / 100],
        timings[timings.len() * 99 / 100],
        timings[timings.len() - 1],
        sender.stats().overrun_frames,
        writer.stats().overrun_frames,
        writer.stats().underrun_samples
    );
}
