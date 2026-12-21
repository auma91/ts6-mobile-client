//! Compare received observations against a bounded ledger of locally encoded
//! speech. Only the ledger's own bytes go to libopus, never callback buffers.
use super::{
    generated::{level, matches_speech, parse_sources},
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
const MAX_OBSERVATION_AGE: Duration = Duration::from_millis(250);
const MAX_ARRIVAL_GAP: Duration = Duration::from_millis(250);
const PAIRED_REFERENCE_VERSION: &str = "libopus 1.6.1";

/// Whether the linked codec matches the reference required for paired speech.
pub fn has_paired_reference_codec() -> bool {
    is_paired_reference_version(audiopus::version())
}

fn is_paired_reference_version(version: &str) -> bool {
    version == PAIRED_REFERENCE_VERSION
}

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

pub struct Sender(Track);

pub struct Receiver {
    reference: Track,
    started: Instant,
    last_arrival: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ReceiverReport {
    pub expected: usize,
    pub matched: usize,
}

impl Track {
    /// Only the two fixed phrases are available to the sender.
    #[cfg(windows)]
    pub fn pair() -> Option<[Self; 2]> {
        Self::verified_pair(super::generated::sources)
    }

    /// Load the same two fixed phrases from the owner's pre-staged generator
    /// output. The caller supplies trusted local bytes before the session.
    pub fn pair_from_bytes(bytes: &[u8]) -> Option<[Self; 2]> {
        Self::verified_pair(|| parse_sources(bytes))
    }

    fn verified_pair(load: impl FnOnce() -> Option<[Vec<PcmFrame>; 2]>) -> Option<[Self; 2]> {
        if !has_paired_reference_codec() {
            return None;
        }
        let [a, b] = load()?;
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

    /// Consume this endpoint's unused track for cross-process sending.
    pub fn into_sender(self) -> Option<Sender> {
        self.is_unused().then_some(Sender(self))
    }

    /// Consume the opposite endpoint's unused track as the local reference
    /// for observations from that endpoint's fresh SDK session.
    pub fn into_receiver(self) -> Option<Receiver> {
        if !self.is_unused() {
            return None;
        }
        Some(Receiver {
            reference: self,
            started: Instant::now(),
            last_arrival: None,
        })
    }

    fn is_unused(&self) -> bool {
        !self.failed && self.next == 0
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
        if self.pending.len() >= MAX_PENDING {
            self.failed = true;
            return None;
        }
        let index = self.next;
        let bytes = self.encode_frame(pcm)?;
        self.pending.push_back(Sent {
            index,
            at,
            bytes: bytes.clone(),
        });
        Some(bytes)
    }

    fn encode_frame(&mut self, pcm: &PcmFrame) -> Option<Vec<u8>> {
        if self.failed {
            return None;
        }
        self.failed = true;
        if self.next_frame()? != pcm {
            return None;
        }
        let mut out = [0; MAX_BYTES];
        let size = self.encode_next(&mut out)?;
        self.failed = false;
        Some(out[..size].to_vec())
    }

    fn encode_next(&mut self, output: &mut [u8]) -> Option<usize> {
        let size = self.encoder.encode(self.frames.get(self.next)?, output)?;
        self.next += 1;
        Some(size)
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
        let pcm = self.decode_local(sent.index, &sent.bytes)?;
        self.delay = self.delay.max(delay);
        self.failed = false;
        Some(pcm)
    }

    fn decode_local(&mut self, index: usize, bytes: &[u8]) -> Option<PcmFrame> {
        let mut pcm = [0; FRAME_SAMPLES];
        let packet = Packet::try_from(bytes).ok()?;
        if self
            .decoder
            .decode(Some(packet), pcm.as_mut_slice().try_into().ok()?, false)
            .ok()?
            != FRAME_SAMPLES
        {
            return None;
        }
        self.observed[index] = level(&pcm);
        self.count += 1;
        Some(pcm)
    }

    fn matches_source(&self) -> bool {
        self.count * 100 >= self.frames.len() * 95
            && matches_speech(&self.expected, &self.other, &self.observed)
    }

    /// Require the complete source, at least 95% of its frames and an
    /// envelope that matches the other client's intended phrase.
    pub fn finish(self) -> Option<Report> {
        if self.failed || self.next == 0 || self.next != self.frames.len() || !self.matches_source()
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

impl Sender {
    pub fn next_frame(&self) -> Option<&PcmFrame> {
        self.0.next_frame()
    }

    /// Encode the next fixed frame inside the authorized capture handoff.
    /// Stop the run if the SDK rejects the payload, without resubmission.
    pub fn encode(&mut self, pcm: &PcmFrame) -> Option<Vec<u8>> {
        self.0.encode_frame(pcm)
    }

    /// Return the encoded count once the entire source has been processed.
    pub fn finish(self) -> Option<usize> {
        let track = self.0;
        (!track.failed && track.next != 0 && track.next == track.frames.len()).then_some(track.next)
    }
}

impl Receiver {
    /// Verify a fresh SDK observation against the opposite track's exact
    /// sequence and packet bytes. The sequence starts at zero in the peer's
    /// fresh session. Stamp arrival on this process's clock at observation.
    pub fn observe(&mut self, bytes: &[u8], sequence: u16, arrival: Instant) -> Option<PcmFrame> {
        let track = &mut self.reference;
        if track.failed {
            return None;
        }
        track.failed = true;
        let index = usize::from(sequence);
        let skipped = index.checked_sub(track.next)?;
        if index >= track.frames.len()
            || skipped >= MAX_PENDING
            || arrival < self.started
            || Instant::now().checked_duration_since(arrival)? > MAX_OBSERVATION_AGE
            || self.last_arrival.is_some_and(|last| {
                arrival
                    .checked_duration_since(last)
                    .is_none_or(|gap| gap > MAX_ARRIVAL_GAP)
            })
        {
            return None;
        }

        // Advance the local encoder through lost frames to preserve its state.
        let mut packet = [0; MAX_BYTES];
        for _ in 0..skipped {
            track.encode_next(&mut packet)?;
        }
        let size = track.encode_next(&mut packet)?;
        let local = &packet[..size];
        if local != bytes {
            return None;
        }
        let pcm = track.decode_local(index, local)?;
        self.last_arrival = Some(arrival);
        track.failed = false;
        Some(pcm)
    }

    /// Verify the complete local reference and report the number of matches.
    pub fn finish(mut self) -> Option<ReceiverReport> {
        let track = &mut self.reference;
        let expected = track.frames.len();
        if track.failed || expected - track.next > MAX_PENDING || !track.matches_source() {
            return None;
        }
        let mut packet = [0; MAX_BYTES];
        while track.next < expected {
            track.encode_next(&mut packet)?;
        }
        Some(ReceiverReport {
            expected,
            matched: track.count,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_reference_rejects_the_fixed_point_flavor() {
        assert!(is_paired_reference_version(PAIRED_REFERENCE_VERSION));
        assert!(!is_paired_reference_version("libopus 1.6.1-fixed"));
    }

    fn fixture() -> Track {
        assert!(has_paired_reference_codec());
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
    fn paired_receiver_rejects_repeated_foreign_and_stale_observations() {
        let mut sender = fixture().into_sender().unwrap();
        let frame = *sender.next_frame().unwrap();
        sender.encode(&frame).unwrap();
        let packet = sender.encode(&frame).unwrap();
        assert_eq!(sender.finish(), Some(2));

        let mut receiver = fixture().into_receiver().unwrap();
        let arrival = Instant::now();
        receiver.observe(&packet, 1, arrival).unwrap();
        assert_eq!(receiver.reference.observed[0], 0.0);
        assert!(receiver.observe(&packet, 1, arrival).is_none());
        assert_eq!(receiver.reference.count, 1);

        let mut receiver = fixture().into_receiver().unwrap();
        assert!(receiver.observe(&[0xff], 1, Instant::now()).is_none());
        assert!(receiver.observe(&packet, 1, Instant::now()).is_none());
        assert_eq!(receiver.reference.count, 0);

        let mut receiver = fixture().into_receiver().unwrap();
        receiver.started -= MAX_OBSERVATION_AGE + Duration::from_millis(1);
        let stale = receiver.started;
        assert!(receiver.observe(&packet, 1, stale).is_none());
        assert_eq!(receiver.reference.count, 0);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "coordinator only, local Windows speech synthesis to memory"]
    fn speech_pair_is_distinct_and_handles_bounded_loss() {
        let tracks = Track::pair().unwrap();
        for mut track in tracks {
            let mut peer = Track::new(
                track.frames.clone(),
                track.expected.clone(),
                track.other.clone(),
            )
            .unwrap()
            .into_receiver()
            .unwrap();
            let mut seq = 0u16;
            let start = Instant::now();
            while let Some(pcm) = track.next_frame().copied() {
                let at = start + Duration::from_millis(track.next as u64 * 20);
                let packet = track.encode(&pcm, at).unwrap();
                if track.next % 40 != 11 {
                    let decoded = track
                        .observe(&packet, seq, at + Duration::from_millis(50))
                        .unwrap();
                    assert_eq!(peer.observe(&packet, seq, Instant::now()), Some(decoded));
                }
                seq = seq.wrapping_add(1);
            }
            let report = track.finish().unwrap();
            let remote = peer.finish().unwrap();
            assert_eq!(remote.matched, report.matched);
            assert_eq!(remote.expected, report.sent);
            assert!(report.matched < report.sent);
            assert_eq!(report.max_delay, Duration::from_millis(50));
        }
    }
}
