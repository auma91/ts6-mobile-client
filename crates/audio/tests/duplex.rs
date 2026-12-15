//! Portable fake-device proof. See ../README.md for the schedule and limits.
#![forbid(unsafe_code)]

mod common;
mod profile;

use common::{id, press, session, submit, Session};
use std::{
    sync::mpsc::{sync_channel, Receiver, SyncSender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use ts6_audio::{
    playback, AudioCapture, CaptureCallback, CaptureSender, CaptureStats, JitterStats, Mixer,
    PacketAdmission, PcmFrame, PlaybackStats, PlaybackWriter, SpeakerGain, FRAME_MS, FRAME_SAMPLES,
    JITTER_DELAY_MS, MAX_CAPTURE_AGE_MS, RING_FRAMES,
};
use ts6_session::control::Intent;

const FRAMES: u16 = 2_000;
const SILENCE: PcmFrame = [0; FRAME_SAMPLES];

// Fake hardware. Only one outstanding tick per device. Synchronization, sample
// generation and observations all sit outside the measured callback calls.
struct Device<T, R> {
    tick: SyncSender<T>,
    done: Receiver<R>,
    worker: JoinHandle<Vec<Duration>>,
}

impl<T: Send + 'static, R: Send + 'static> Device<T, R> {
    fn spawn(mut callback: impl FnMut(T) -> (R, Duration) + Send + 'static) -> Self {
        let (tick, ticks) = sync_channel(1);
        let (ack, done) = sync_channel(1);
        let worker = thread::spawn(move || {
            let mut times = Vec::with_capacity(usize::from(FRAMES) + 32);
            for tick in ticks {
                let (result, elapsed) = callback(tick);
                times.push(elapsed);
                if ack.send(result).is_err() {
                    break;
                }
            }
            times
        });
        Self { tick, done, worker }
    }

    fn start(&self, tick: T) {
        self.tick.send(tick).unwrap();
    }

    fn finish(&self) -> R {
        self.done
            .recv_timeout(Duration::from_secs(60))
            .expect("device stopped making progress")
    }

    fn stop(self, name: &str) {
        drop(self.tick);
        let mut times = self.worker.join().unwrap();
        times.sort_unstable();
        let budget = Duration::from_millis(FRAME_MS);
        let misses = times.iter().filter(|&&time| time > budget).count();
        eprintln!(
            "{name} calls={} p99={:?} max={:?} over_{FRAME_MS}ms={misses}",
            times.len(),
            times[times.len() * 99 / 100],
            times.last().unwrap()
        );
    }
}

type Input = Device<u64, usize>;
type Output = Device<(), (usize, PcmFrame)>;

// 1 kHz triangle, tagged by frame so a stale slot cannot pass as the next tone.
fn tone(ms: u64) -> PcmFrame {
    let amplitude = 200 + ((ms / FRAME_MS) % 800) as i16;
    std::array::from_fn(|i| (24 - (2 * (i % 48) as i16 - 48).abs()) * amplitude)
}

// A voiced 200 Hz triangle with a 240 ms attack/decay envelope and short
// pauses. Vary the peak from syllable to syllable. No recorded speech.
fn syllable(seq: u16) -> PcmFrame {
    let peak = 40 + (seq / 12 % 50) as i32;
    std::array::from_fn(|i| {
        let ms = i32::from(seq % 12) * 20 + (i / 48) as i32;
        let envelope = (100 - (ms - 100).abs()).max(0);
        let wave = 120 - (2 * (i % 240) as i32 - 240).abs();
        (wave * peak * envelope / 100) as i16
    })
}

struct Duplex {
    token: AudioCapture,
    sender: CaptureSender,
    writer: PlaybackWriter,
    input: Input,
    output: Output,
}

impl Duplex {
    fn new((mut capture, sender): (CaptureCallback, CaptureSender)) -> Self {
        let token = capture.registration();
        let (writer, mut render) = playback();
        let input = Device::spawn(move |ms| {
            let pcm = tone(ms);
            let before = Instant::now();
            (capture.capture(&pcm, ms), before.elapsed())
        });
        let output = Device::spawn(move |()| {
            let mut pcm = [i16::MAX; FRAME_SAMPLES];
            let before = Instant::now();
            let count = render.render(&mut pcm);
            ((count, pcm), before.elapsed())
        });
        Self {
            token,
            sender,
            writer,
            input,
            output,
        }
    }

    fn send(&mut self, session: &Session, now: u64, expected_age: u64) {
        let sent = self.sender.transmit_next(session, now, |pcm, timestamp| {
            assert!(session.can_transmit_audio(self.token));
            assert_eq!(now.checked_sub(timestamp), Some(expected_age));
            assert!(expected_age <= MAX_CAPTURE_AGE_MS);
            assert_eq!(pcm, &tone(timestamp));
        });
        assert_eq!(sent, Some(()), "no send at {now}");
    }

    // Stall both consumers until both queues reject writes. Drain the exact FIFO
    // prefix on playback, but expire the entire capture backlog at the sender.
    fn overload(&mut self, session: &Session, start: u64) -> u64 {
        let mut now = start;
        for slot in 0..RING_FRAMES + 2 {
            self.input.start(now);
            assert_eq!(self.writer.queue(&tone(now)), slot < RING_FRAMES);
            assert_eq!(self.input.finish(), usize::from(slot < RING_FRAMES));
            now += FRAME_MS;
        }
        for slot in 0..RING_FRAMES {
            self.output.start(());
            assert_eq!(
                self.output.finish(),
                (FRAME_SAMPLES, tone(start + slot as u64 * FRAME_MS))
            );
            now += FRAME_MS;
        }
        self.output.start(());
        self.input.start(now);
        assert_eq!(self.output.finish(), (0, SILENCE));
        assert_eq!(self.input.finish(), 0);
        assert!(self
            .sender
            .transmit_next(session, now, |_, _| panic!("expired send"))
            .is_none());
        now + 2 * FRAME_MS
    }

    fn stream(&mut self, session: &Session, start: u64, seed: u32) -> u64 {
        let (lost, arrivals) = profile::arrivals(FRAMES, seed);
        let mut arrivals = arrivals.into_iter().peekable();
        let speaker = id(1);
        let mut mixer = Mixer::new(start);
        assert!(mixer.set_gain(speaker, SpeakerGain::UNITY));

        // Prime both rings. During a tick each consumer can race the producer
        // without changing which frame is due or whether either queue is full.
        self.input.start(start - FRAME_MS);
        let mut expected = tone(start);
        assert!(self.writer.queue(&expected));
        assert_eq!(self.input.finish(), 1);
        let end = start + u64::from(FRAMES) * FRAME_MS + JITTER_DELAY_MS;
        let mut mixed = SILENCE;
        for now in (start..end).step_by(FRAME_MS as usize) {
            self.input.start(now);
            self.output.start(());
            self.send(session, now, FRAME_MS);

            while arrivals.peek().is_some_and(|&(ms, _)| start + ms <= now) {
                let (ms, seq) = arrivals.next().unwrap();
                assert_eq!(
                    mixer.push(speaker, seq, syllable(seq), start + ms),
                    Some(PacketAdmission::Queued)
                );
            }
            assert!(mixer.mix_due(now, &mut mixed));
            assert!(self.writer.queue(&mixed));
            assert_eq!(self.input.finish(), 1);
            assert_eq!(self.output.finish(), (FRAME_SAMPLES, expected), "at {now}");
            expected = match (now - start).checked_sub(JITTER_DELAY_MS) {
                None => SILENCE,
                Some(elapsed) => {
                    let seq = (elapsed / FRAME_MS) as u16;
                    if lost[usize::from(seq)] {
                        syllable(seq - 1).map(|sample| sample / 2)
                    } else {
                        syllable(seq)
                    }
                }
            };
        }
        assert!(arrivals.next().is_none());
        self.output.start(());
        assert_eq!(self.output.finish(), (FRAME_SAMPLES, expected));

        // Skip three worker deadlines. The next due frame must replace the gap
        // immediately, with no catch-up burst. Leave fresh PCM queued for closure.
        let recovery = end + 3 * FRAME_MS;
        let seq = FRAMES + 3;
        assert_eq!(
            mixer.push(speaker, seq, tone(recovery), recovery - JITTER_DELAY_MS),
            Some(PacketAdmission::Queued)
        );
        assert!(mixer.mix_due(recovery, &mut mixed));
        assert_eq!(mixed, tone(recovery));
        assert!(!mixer.mix_due(recovery, &mut mixed));
        assert!(self.writer.queue(&mixed));
        let losses = u64::from(FRAMES) * 3 / 100;
        let stats = mixer.stats(speaker).unwrap();
        eprintln!("seed={seed} frames={FRAMES} {stats:?}");
        assert_eq!(
            stats,
            JitterStats {
                lost_frames: losses,
                concealed_frames: losses,
                missed_deadlines: 3,
                ..JitterStats::default()
            }
        );
        self.send(session, recovery, MAX_CAPTURE_AGE_MS);
        self.input.start(recovery);
        assert_eq!(self.input.finish(), 1);
        recovery + FRAME_MS
    }

    fn check_retired(&mut self, session: &Session, ms: u64, gate: Gate) {
        self.input.start(ms);
        self.output.start(());
        assert_eq!(self.input.finish(), 0);
        assert_eq!(self.output.finish(), (0, SILENCE));
        assert!(!session.can_transmit_audio(self.token));
        assert!(self
            .sender
            .transmit_next(session, ms, |_, _| panic!("send after {gate:?}"))
            .is_none());
    }
}

#[derive(Debug, Clone, Copy)]
enum Gate {
    Mute,
    Release,
    Deafen,
    Interrupt,
    Close,
}

#[test]
fn duplex_ring_proof() {
    let (mut session, mut registrations) = session();
    let mut now = 0;
    press(&mut session, 1);
    for (index, gate) in [
        Gate::Mute,
        Gate::Release,
        Gate::Deafen,
        Gate::Interrupt,
        Gate::Close,
    ]
    .into_iter()
    .enumerate()
    {
        let seed = 42 + index as u32;
        let mut audio = Duplex::new(registrations.take().unwrap());
        assert!(session.can_transmit_audio(audio.token));
        let start = audio.overload(&session, now);
        now = audio.stream(&session, start, seed);

        // One fresh frame is queued. A second may publish before closure
        // wins the race, but neither may reach the send closure afterwards.
        audio.input.start(now);
        let request = 2 + index as u64 * 3;
        match gate {
            Gate::Mute => submit(&mut session, request, Intent::Mute),
            Gate::Release => submit(&mut session, request, Intent::Release),
            Gate::Deafen => submit(&mut session, request, Intent::Deafen(true)),
            Gate::Interrupt => session.interrupt(),
            Gate::Close => session.close(),
        }
        assert!(audio.input.finish() <= 1);
        assert!(!session.snapshot().view.microphone_open);
        assert!(!session.can_transmit_audio(audio.token));
        assert!(registrations.take().is_none());

        // Mute and release leave listening available. Deafen, interruption
        // and close retire playback with a frame still queued.
        if matches!(gate, Gate::Mute | Gate::Release) {
            audio.output.start(());
            assert_eq!(audio.output.finish(), (FRAME_SAMPLES, tone(now - FRAME_MS)));
        }
        audio.writer.stop();
        audio.check_retired(&session, now + FRAME_MS, gate);
        if matches!(gate, Gate::Deafen) {
            assert!(session.snapshot().view.deafened);
            submit(&mut session, request + 1, Intent::Deafen(false));
            assert!(!session.snapshot().view.microphone_open);
            assert!(registrations.take().is_none());
        }
        if !matches!(gate, Gate::Close) {
            press(&mut session, request + 2);
            assert!(session.snapshot().view.microphone_open);
            audio.check_retired(&session, now + 2 * FRAME_MS, gate);
        }
        assert!(!audio.writer.queue(&tone(now)));
        assert_eq!(
            audio.sender.stats(),
            CaptureStats {
                overrun_frames: 3,
                expired_frames: RING_FRAMES as u64,
            }
        );
        assert_eq!(
            audio.writer.stats(),
            PlaybackStats {
                overrun_frames: 2,
                underrun_samples: FRAME_SAMPLES as u64,
            }
        );
        eprintln!(
            "{gate:?} {:?} {:?}",
            audio.sender.stats(),
            audio.writer.stats()
        );
        audio.input.stop("capture");
        audio.output.stop("playback");
        now += 3 * FRAME_MS;
    }
}
