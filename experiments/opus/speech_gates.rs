//! Check the actual capture and playback gates against active speech.
//! Only synthetic fixtures and locally encoded packets are used.
use super::{
    level, silent_between_controls, sources, Channels, Decoder, LocalEncoder, PcmFrame,
    FRAME_SAMPLES, MAX_BYTES, RATE,
};
use crate::room_codec::decode_frame;
use ts6_audio::{CaptureCallback, CaptureSender, PlaybackCallback, PlaybackWriter, FRAME_MS};
use ts6_session::control::Intent;

#[path = "../../crates/audio/tests/common/mod.rs"]
mod control;
use control::{press, session, submit, Session};

// Choose from input alone. Each side keeps speaking over the whole gate
// transition. An already silent source would make a broken gate look safe.
fn active_window(input: &[PcmFrame]) -> &[PcmFrame] {
    input
        .windows(10)
        .find(|frames| frames.iter().filter(|f| level(f) > 500.0).count() >= 7)
        .expect("generated speech needs an active control window")
}

struct Stream {
    input: CaptureCallback,
    tx: CaptureSender,
    encoder: LocalEncoder,
    decoder: Decoder,
    writer: PlaybackWriter,
    output: PlaybackCallback,
}

impl Stream {
    fn prime_partial_playback(&mut self, frames: &[PcmFrame]) {
        let frame = frames
            .iter()
            .find(|pcm| {
                pcm[FRAME_SAMPLES / 2..]
                    .iter()
                    .any(|s| s.unsigned_abs() > 100)
            })
            .expect("active speech in the unrendered half");
        assert!(self.writer.queue(frame));
        let mut prefix = [0; FRAME_SAMPLES / 2];
        assert_eq!(self.output.render(&mut prefix), prefix.len());
        assert!(prefix == frame[..prefix.len()]);
        // Exercise both the callback's remaining samples and the next queued frame.
        assert!(self.writer.queue(frame));
    }

    fn assert_empty_playback(&mut self) {
        let mut tail = [i16::MAX; FRAME_SAMPLES * 2];
        assert_eq!(self.output.render(&mut tail), 0);
        assert!(tail.iter().all(|&sample| sample == 0));
    }

    fn new(pair: (CaptureCallback, CaptureSender), receiver: &mut Session) -> Self {
        let (input, tx) = pair;
        let (writer, output) = receiver
            .start_playback(receiver.snapshot().cursor())
            .unwrap();
        Self {
            input,
            tx,
            encoder: LocalEncoder::new().unwrap(),
            decoder: Decoder::new(RATE, Channels::Mono).unwrap(),
            writer,
            output,
        }
    }

    fn tick(
        &mut self,
        session: &Session,
        source: &PcmFrame,
        now: u64,
        send: bool,
        listen: bool,
    ) -> f64 {
        assert_eq!(self.input.capture(source, now), usize::from(send));
        let mut packet = [0; MAX_BYTES];
        let length = self
            .tx
            .transmit_next(session, now + FRAME_MS, |pcm, stamp| {
                assert_eq!(stamp, now);
                assert!(pcm == source);
                self.encoder.encode(pcm, &mut packet).unwrap()
            });
        assert_eq!(length.is_some(), send, "unexpected capture gate result");
        let mut decoded = [0; FRAME_SAMPLES];
        if let Some(len) = length {
            assert!(decode_frame(
                &mut self.decoder,
                &packet[..len],
                &mut decoded
            ));
            assert_eq!(self.writer.queue(&decoded), listen);
        }
        // Render into a non-silent buffer so no-op output fails the check.
        let mut rendered = [i16::MAX; FRAME_SAMPLES];
        let active = send && listen;
        assert_eq!(
            self.output.render(&mut rendered),
            if active { FRAME_SAMPLES } else { 0 }
        );
        if active {
            assert!(rendered == decoded, "unexpected samples on active route");
        } else {
            assert!(rendered.iter().all(|&x| x == 0));
        }
        level(&rendered)
    }
}

fn exercise(left: &[PcmFrame], right: &[PcmFrame], action: Intent) {
    let (mut a, mut ar) = session();
    let (mut b, mut br) = session();
    press(&mut a, 1);
    press(&mut b, 1);
    let mut outbound = Stream::new(ar.take().unwrap(), &mut b);
    let mut inbound = Stream::new(br.take().unwrap(), &mut a);
    let mut received = [0.0; 30];
    let mut heard = [0.0; 30];
    let deafen = matches!(action, Intent::Deafen(true));
    for tick in 0..30 {
        let now = tick as u64 * FRAME_MS;
        if tick == 10 {
            // Speech already in capture and playback queues must not escape
            // after the corresponding gate closes.
            assert_eq!(outbound.input.capture(&left[0], now), 1);
            if deafen {
                inbound.prime_partial_playback(right);
            }
            submit(&mut a, 2, action);
            if deafen {
                inbound.assert_empty_playback();
            }
            assert!(!a.snapshot().view.microphone_open);
            assert!(outbound
                .tx
                .transmit_next(&a, now, |_, _| panic!("stale capture"))
                .is_none());
        }
        if tick == 20 {
            if deafen {
                submit(&mut a, 3, Intent::Deafen(false));
                assert!(!inbound.writer.queue(&right[0]));
                inbound.decoder = Decoder::new(RATE, Channels::Mono).unwrap();
                (inbound.writer, inbound.output) = a.start_playback(a.snapshot().cursor()).unwrap();
                inbound.assert_empty_playback();
            }
            assert!(!a.snapshot().view.microphone_open);
            press(&mut a, 4);
            assert_eq!(outbound.input.capture(&left[0], now), 0);
            assert!(outbound
                .tx
                .transmit_next(&a, now, |_, _| panic!("reused capture"))
                .is_none());
            outbound = Stream::new(ar.take().unwrap(), &mut b);
            outbound.assert_empty_playback();
        }
        let open = !(10..20).contains(&tick);
        received[tick] = outbound.tick(&a, &left[tick % 10], now, open, true);
        heard[tick] = inbound.tick(&b, &right[tick % 10], now, true, open || !deafen);
    }
    let expected = |input: &[PcmFrame]| std::array::from_fn::<_, 30, _>(|i| level(&input[i % 10]));
    assert!(silent_between_controls(&expected(left), &received, 10..20));
    if deafen {
        assert!(silent_between_controls(&expected(right), &heard, 10..20));
    } else {
        assert!(heard[10..20].iter().filter(|&&v| v >= 100.0).count() >= 3);
    }
    inbound.prime_partial_playback(right);
    outbound.prime_partial_playback(left);
    a.close();
    inbound.assert_empty_playback();
    b.close();
    outbound.assert_empty_playback();
    assert!(outbound.tx.is_closed() && inbound.tx.is_closed());
    assert!(!outbound.writer.queue(&left[0]) && !inbound.writer.queue(&right[0]));
}

#[test]
#[ignore = "coordinator only, Windows speech synthesis to memory"]
fn active_speech_before_and_after_each_gate_in_both_directions() {
    assert_eq!(audiopus::version(), "libopus 1.6.1");
    let generated = sources();
    let [left, right] = generated.each_ref().map(|s| active_window(s));
    for action in [Intent::Mute, Intent::Release, Intent::Deafen(true)] {
        exercise(left, right, action);
        exercise(right, left, action);
    }
}
