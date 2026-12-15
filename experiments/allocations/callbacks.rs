#![deny(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

mod observer;

use observer::Trace;
use std::{hint::black_box, num::NonZeroU64};
use ts6_audio::{
    capture_source, playback, CaptureCallback, CaptureRegistrations, CaptureSource, PcmFrame,
    PlaybackCallback, FRAME_MS, FRAME_SAMPLES, RING_FRAMES,
};
use ts6_session::{
    control::{
        Capability, Command, Context, Control, Evidence, Intent, Permissions, Update, SCHEMA,
    },
    ports::mock::{FakeClock, MockKey, MockTransport},
};

const ROUNDS: usize = 2_000;
const SAMPLES: usize = FRAME_SAMPLES * RING_FRAMES;
const SPLIT: usize = FRAME_SAMPLES + FRAME_SAMPLES / 2;
const GAP: usize = 17;

type Session = Control<MockTransport, CaptureSource, FakeClock>;

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn session() -> (Session, CaptureRegistrations) {
    let candidate = Context::new(id(1), id(2), id(3));
    let keys = MockKey {
        server: candidate.server,
        identity: candidate.identity,
        locked: false,
    };
    let channel = id(4);
    let (source, registrations) = capture_source();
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
    let permissions = Permissions {
        talk: Capability::Available(Evidence::Synthetic),
        ..Permissions::default()
    };
    session
        .update(context, 1, Update::Permissions(channel, permissions))
        .unwrap();
    session
        .update(context, 2, Update::MicPermission(true))
        .unwrap();
    (session, registrations)
}

fn press(session: &mut Session, request: u64) {
    let snapshot = session.snapshot();
    session
        .submit(Command {
            schema: SCHEMA,
            context: snapshot.context,
            id: id(request),
            intent: Intent::Press(snapshot.view.capture_generation),
        })
        .unwrap();
}

impl Trace {
    fn capture(
        &mut self,
        input: &mut CaptureCallback,
        pcm: &[i16],
        ms: u64,
        expected_frames: usize,
    ) {
        let frames = self.measure(|| black_box(input).capture(black_box(pcm), black_box(ms)));
        assert_eq!(frames, expected_frames);
    }

    fn render(&mut self, output: &mut PlaybackCallback, pcm: &mut [i16], expected_samples: usize) {
        let samples = self.measure(|| black_box(output).render(black_box(pcm)));
        assert_eq!(samples, expected_samples);
    }
}

fn check_activation() {
    let settings = ts6_audio::VoiceActivation::new(1000, 500, 1).unwrap();
    let mut calls = Trace::default();
    let loud = [1000; SPLIT];
    let quiet = [499; FRAME_SAMPLES];
    for round in 0..ROUNDS {
        let (mut session, mut registrations) = session();
        press(&mut session, 1);
        let (mut input, mut sender) = registrations.take_voice_activation(settings).unwrap();
        calls.capture(&mut input, &quiet, 0, 0);
        calls.capture(&mut input, &loud, 20, 1);
        calls.capture(&mut input, &loud[..480], 50, 1);
        assert_eq!(
            sender.transmit_next(&session, 60, |pcm, ms| (*pcm, ms)),
            Some(([1000; FRAME_SAMPLES], 20))
        );
        calls.capture(&mut input, &quiet, 60, 1);
        assert!(!sender.is_closed());
        match round % 4 {
            0 => calls.capture(&mut input, &quiet, 80, 0),
            1 => calls.capture(&mut input, &[0; FRAME_SAMPLES], 80, 0),
            2 => calls.capture(&mut input, &loud, 82, 0),
            _ => calls.capture(&mut input, &[1000; FRAME_SAMPLES * 3], 80, 2),
        }
        assert!(sender.is_closed());
        assert_eq!(sender.transmit_next(&session, 100, |_, _| ()), None);
        calls.capture(&mut input, &loud, 140, 0);
    }
    calls.verify("voice activation", ROUNDS * 6);
}

fn main() {
    observer::self_test();
    check_activation();
    let (mut session, mut registrations) = session();
    press(&mut session, 1);
    let (mut input, mut sender) = registrations.take().unwrap();
    let (mut writer, mut output) = playback();
    let mut captures = Trace::default();
    let mut renders = Trace::default();

    let frames: [PcmFrame; RING_FRAMES] = std::array::from_fn(|frame| {
        std::array::from_fn(|sample| (frame * FRAME_SAMPLES + sample + 1) as i16)
    });
    let pcm = frames.as_flattened();
    let overflow = [-1; FRAME_SAMPLES];
    let mut buffer = [-1; SAMPLES + GAP];
    let mut ms = 0;
    for _ in 0..ROUNDS {
        // One frame, half a frame, then the remaining PCM across frame boundaries.
        let split_ms = ms + FRAME_MS + FRAME_MS / 2;
        let full_ms = ms + RING_FRAMES as u64 * FRAME_MS;
        captures.capture(&mut input, &frames[0], ms, 1);
        captures.capture(&mut input, &pcm[FRAME_SAMPLES..SPLIT], ms + FRAME_MS, 0);
        captures.capture(&mut input, &pcm[SPLIT..], split_ms, RING_FRAMES - 1);
        captures.capture(&mut input, &overflow, full_ms, 0);

        // Drain on the owner at the inclusive age limit, outside the trace.
        for (index, frame) in frames.iter().enumerate() {
            let sent = sender.transmit_next(&session, full_ms, |data, timestamp| {
                assert_eq!(data, frame);
                timestamp
            });
            assert_eq!(sent, Some(ms + index as u64 * FRAME_MS));
            assert!(writer.queue(frame));
        }
        assert!(sender.transmit_next(&session, full_ms, |_, _| ()).is_none());
        assert!(!writer.queue(&overflow));
        ms = full_ms + FRAME_MS;

        buffer.fill(-1);
        renders.render(&mut output, &mut buffer[..FRAME_SAMPLES], FRAME_SAMPLES);
        renders.render(
            &mut output,
            &mut buffer[FRAME_SAMPLES..SPLIT],
            FRAME_SAMPLES / 2,
        );
        renders.render(&mut output, &mut buffer[SPLIT..], SAMPLES - SPLIT);
        assert_eq!(&buffer[..SAMPLES], pcm);
        assert_eq!(&buffer[SAMPLES..], &[0; GAP]);
        renders.render(&mut output, &mut buffer[..FRAME_SAMPLES], 0);
        assert_eq!(&buffer[..FRAME_SAMPLES], &[0; FRAME_SAMPLES]);
    }
    assert_eq!(sender.stats().overrun_frames, ROUNDS as u64);
    assert_eq!(sender.stats().expired_frames, 0);
    assert_eq!(writer.stats().overrun_frames, ROUNDS as u64);
    let missing = ((FRAME_SAMPLES + GAP) * ROUNDS) as u64;
    assert_eq!(writer.stats().underrun_samples, missing);

    // Stop with both queued and partially copied PCM. Keep the old callbacks
    // alive while a new registration and output route are active.
    captures.capture(&mut input, &pcm[..SPLIT], ms, 1);
    assert!(writer.queue(&frames[0]));
    assert!(writer.queue(&frames[1]));
    renders.render(&mut output, &mut buffer[..1], 1);
    assert_eq!(buffer[0], pcm[0]);
    session.interrupt();
    writer.stop();
    assert!(!writer.queue(&overflow));

    let mut stale_captures = Trace::default();
    let mut stale_renders = Trace::default();
    let old_registration = input.registration();
    let mut check_stopped = |session: &Session, now| {
        stale_captures.capture(&mut input, &overflow, now, 0);
        assert!(!session.can_transmit_audio(old_registration));
        assert!(sender.transmit_next(session, now, |_, _| ()).is_none());
        buffer.fill(-1);
        stale_renders.render(&mut output, &mut buffer, 0);
        assert_eq!(buffer, [0; SAMPLES + GAP]);
    };
    ms += 2 * FRAME_MS;
    check_stopped(&session, ms);
    press(&mut session, 2);
    let (mut fresh_input, mut fresh_sender) = registrations.take().unwrap();
    let (mut fresh_writer, mut fresh_output) = playback();
    assert_ne!(old_registration, fresh_input.registration());
    assert!(fresh_writer.queue(&frames[0]));

    for _ in 1..ROUNDS {
        ms += FRAME_MS;
        check_stopped(&session, ms);
    }
    assert_eq!(writer.stats().underrun_samples, missing);
    captures.capture(&mut fresh_input, &frames[0], ms, 1);
    assert_eq!(
        fresh_sender.transmit_next(&session, ms, |data, _| *data),
        Some(frames[0])
    );
    renders.render(
        &mut fresh_output,
        &mut buffer[..FRAME_SAMPLES],
        FRAME_SAMPLES,
    );
    assert_eq!(&buffer[..FRAME_SAMPLES], &frames[0]);

    captures.verify("capture", 4 * ROUNDS + 2);
    renders.verify("render", 4 * ROUNDS + 2);
    stale_captures.verify("stale capture", ROUNDS);
    stale_renders.verify("stale render", ROUNDS);
}
