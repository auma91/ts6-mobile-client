//! Compare received observations against a bounded ledger of locally encoded
//! speech. Only the ledger's own bytes go to libopus, never callback buffers.
use super::{
    generated::{level, matches_speech, sources},
    LocalEncoder, MAX_BYTES, RATE,
};
use audiopus::{coder::Decoder, packet::Packet, Channels};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use ts6_audio::{PcmFrame, FRAME_SAMPLES};

const MAX_DELAY: Duration = Duration::from_millis(250);
const MAX_PENDING: usize = 16;

struct Sent {
    index: usize,
    at: Instant,
    bytes: Vec<u8>,
}

pub struct Track {
    frames: Vec<PcmFrame>,
    expected: Vec<f64>,
    other: Vec<f64>,
    next: usize,
    observed: Vec<f64>,
    count: usize,
    delay: Duration,
    encoder: LocalEncoder,
    decoder: Decoder,
    pending: VecDeque<Sent>,
    failed: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    pub sent: usize,
    pub matched: usize,
    pub max_delay: Duration,
}

impl Track {
    /// Only the two fixed phrases are available to the sender.
    pub fn pair() -> Option<[Self; 2]> {
        if audiopus::version() != "libopus 1.6.1" {
            return None;
        }
        let [a, b] = sources()?;
        let levels = |v: &[PcmFrame]| v.iter().map(level).collect::<Vec<_>>();
        let (x, y) = (levels(&a), levels(&b));
        if !matches_speech(&x, &y, &x) || !matches_speech(&y, &x, &y) {
            return None;
        }
        Some([Self::new(a, x.clone(), y.clone())?, Self::new(b, y, x)?])
    }
    fn new(frames: Vec<PcmFrame>, expected: Vec<f64>, other: Vec<f64>) -> Option<Self> {
        Some(Self {
            observed: vec![0.0; frames.len()],
            frames,
            expected,
            other,
            next: 0,
            count: 0,
            delay: Duration::ZERO,
            encoder: LocalEncoder::new().ok()?,
            decoder: Decoder::new(RATE, Channels::Mono).ok()?,
            pending: VecDeque::with_capacity(MAX_PENDING),
            failed: false,
        })
    }

    /// Local active control for checking push-to-talk release. Does not
    /// advance the phrase, encoder or sequence ledger.
    pub fn active_control(&self) -> Option<&PcmFrame> {
        self.frames
            .get(self.expected.iter().position(|&rms| rms > 1000.0)?)
    }

    pub fn next_frame(&self) -> Option<&PcmFrame> {
        self.frames.get(self.next)
    }

    /// Called inside the project's authorized capture handoff. Stop the run
    /// if the SDK rejects the returned payload, without resubmission.
    pub fn encode(&mut self, pcm: &PcmFrame, at: Instant) -> Option<Vec<u8>> {
        if self.failed {
            return None;
        }
        self.failed = true;
        if self.next_frame()? != pcm || self.pending.len() >= MAX_PENDING {
            return None;
        }
        let mut out = [0; MAX_BYTES];
        let size = self.encoder.encode(pcm, &mut out)?;
        let bytes = out[..size].to_vec();
        self.pending.push_back(Sent {
            index: self.next,
            at,
            bytes: bytes.clone(),
        });
        self.next += 1;
        self.failed = false;
        Some(bytes)
    }

    /// Fail closed on unsolicited, late, reordered or repeated observations.
    /// A sequence is meaningful only within the original SDK session.
    /// Return only PCM decoded from our own verified ledger entry for the
    /// memory-only playback check. Never pass a callback buffer to libopus.
    pub fn observe(&mut self, bytes: &[u8], sequence: u16, arrival: Instant) -> Option<PcmFrame> {
        if self.failed {
            return None;
        }
        self.failed = true;
        // tsclient-rs 0.4.0 initializes the Voice counter to zero in a
        // fresh session. We are its only sender and have at most 500
        // frames. Reject remapping, including ambiguous initial silence.
        let index = usize::from(sequence).checked_sub(self.pending.front()?.index)?;
        if self.pending.get(index)?.bytes != bytes {
            return None;
        }
        self.pending.drain(..index);
        let sent = self.pending.pop_front()?;
        let delay = arrival.checked_duration_since(sent.at)?;
        if delay > MAX_DELAY {
            return None;
        }
        let mut pcm = [0; FRAME_SAMPLES];
        let packet = Packet::try_from(sent.bytes.as_slice()).ok()?;
        if self
            .decoder
            .decode(Some(packet), pcm.as_mut_slice().try_into().ok()?, false)
            .ok()?
            != FRAME_SAMPLES
        {
            return None;
        }
        self.observed[sent.index] = level(&pcm);
        self.count += 1;
        self.delay = self.delay.max(delay);
        self.failed = false;
        Some(pcm)
    }

    /// Require the complete source, at least 95% of its frames and an
    /// envelope that matches the other client's intended phrase.
    pub fn finish(self) -> Option<Report> {
        if self.failed
            || self.next == 0
            || self.next != self.frames.len()
            || self.count * 100 < self.next * 95
            || !matches_speech(&self.expected, &self.other, &self.observed)
        {
            return None;
        }
        Some(Report {
            sent: self.next,
            matched: self.count,
            max_delay: self.delay,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Track {
        assert_eq!(audiopus::version(), "libopus 1.6.1");
        Track::new(
            vec![[1000; FRAME_SAMPLES]; 2],
            vec![1000.0; 2],
            vec![0.0; 2],
        )
        .unwrap()
    }
    #[test]
    fn reject_foreign_or_repeated_frames_before_decoding() {
        let now = Instant::now();
        let mut track = fixture();
        assert!(track.encode(&[0; FRAME_SAMPLES], now).is_none());
        assert!(track.finish().is_none());
        let mut track = fixture();
        let packet = track.encode(&[1000; FRAME_SAMPLES], now).unwrap();
        assert!(track.observe(&[0xff], 1, now).is_none());
        assert!(track.observe(&packet, 0, now).is_none());
        assert_eq!(track.count, 0);
        let mut track = fixture();
        let packet = track.encode(&[1000; FRAME_SAMPLES], now).unwrap();
        track.observe(&packet, 0, now).unwrap();
        let next = track.encode(&[1000; FRAME_SAMPLES], now).unwrap();
        assert!(track.observe(&next, 0, now).is_none());
        assert_eq!(track.count, 1);
    }
    #[test]
    fn initial_loss_does_not_shift_identical_frames() {
        let now = Instant::now();
        let mut track = fixture();
        let packet = track.encode(&[1000; FRAME_SAMPLES], now).unwrap();
        let later = now + Duration::from_millis(20);
        track.pending.push_back(Sent {
            index: 1,
            at: later,
            bytes: packet.clone(),
        });
        track.observe(&packet, 1, later).unwrap();
        assert_eq!(track.delay, Duration::ZERO);
        assert!(track.pending.is_empty());
        assert_eq!(track.observed[0], 0.0);
    }

    #[test]
    fn stale_or_unobserved_packets_cannot_pass() {
        let now = Instant::now();
        let mut track = fixture();
        let packet = track.encode(&[1000; FRAME_SAMPLES], now).unwrap();
        assert!(track
            .observe(&packet, 0, now + MAX_DELAY + Duration::from_millis(1))
            .is_none());
        assert!(track.finish().is_none());
        let mut missing = fixture();
        while let Some(pcm) = missing.next_frame().copied() {
            missing.encode(&pcm, now).unwrap();
        }
        assert!(missing.finish().is_none());
    }

    #[test]
    #[ignore = "coordinator only, local Windows speech synthesis to memory"]
    fn speech_pair_is_distinct_and_handles_bounded_loss() {
        let tracks = Track::pair().unwrap();
        for mut track in tracks {
            let mut seq = 0u16;
            let start = Instant::now();
            while let Some(pcm) = track.next_frame().copied() {
                let at = start + Duration::from_millis(track.next as u64 * 20);
                let packet = track.encode(&pcm, at).unwrap();
                if track.next % 40 != 11 {
                    track
                        .observe(&packet, seq, at + Duration::from_millis(50))
                        .unwrap();
                }
                seq = seq.wrapping_add(1);
            }
            let report = track.finish().unwrap();
            assert!(report.matched < report.sent);
            assert_eq!(report.max_delay, Duration::from_millis(50));
        }
    }
}
