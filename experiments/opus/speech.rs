//! Offline comparison for the later lab. Only locally encoded packets reach
//! the decoder. No microphone, output device, server or external fixture.
use super::{
    packet, room_codec::LocalEncoder, Channels, Decoder, PcmFrame, FRAME_SAMPLES, MAX_BYTES, RATE,
};
use ts6_codec_probe::generated::{level, matches_speech, similarity};

#[path = "speech_gates.rs"]
mod gates;

fn sources() -> [Vec<PcmFrame>; 2] {
    ts6_codec_probe::generated::sources().expect("offline speech generation failed")
}

// A silent output disconnected for the entire interval is not mute evidence.
// Supply levels from the decoded stream and the concurrent generated source.
fn silent_between_controls(
    source: &[f64],
    received: &[f64],
    quiet: std::ops::Range<usize>,
) -> bool {
    let active = |levels: &[f64]| levels.iter().filter(|&&x| x >= 100.0).count() >= 3;
    source.len() == received.len()
        && quiet.start >= 10
        && quiet.len() >= 5
        && quiet.end <= source.len().saturating_sub(10)
        && active(&source[quiet.clone()])
        && active(&received[quiet.start - 10..quiet.start])
        && active(&received[quiet.end..quiet.end + 10])
        && received[quiet].iter().all(|&x| x <= 1.0)
}

#[test]
#[ignore = "coordinator only, uses local Windows System.Speech with in-memory output"]
fn compare_distinct_speech_after_opus() {
    assert_eq!(audiopus::version(), "libopus 1.6.1");
    let input = sources();
    let levels = input
        .each_ref()
        .map(|s| s.iter().map(level).collect::<Vec<_>>());
    let mut received: [Vec<f64>; 2] = std::array::from_fn(|_| Vec::new());
    let mut encoders: [_; 2] = std::array::from_fn(|_| LocalEncoder::new().unwrap());
    let mut decoders: [_; 2] = std::array::from_fn(|_| Decoder::new(RATE, Channels::Mono).unwrap());
    for tick in 0..input[0].len().max(input[1].len()) {
        for side in 0..2 {
            let Some(frame) = input[side].get(tick) else {
                continue;
            };
            let mut bytes = [0; MAX_BYTES];
            let len = encoders[side].encode(frame, &mut bytes).unwrap();
            let packet = packet::Packet::try_from(&bytes[..len]).unwrap();
            let mut out = [0; FRAME_SAMPLES];
            let peer = 1 - side;
            let n = decoders[peer]
                .decode(Some(packet), out.as_mut_slice().try_into().unwrap(), false)
                .unwrap();
            assert_eq!(n, FRAME_SAMPLES);
            received[peer].push(level(&out));
        }
    }
    for side in 0..2 {
        let peer = 1 - side;
        let signal = &received[peer];
        let (score, lag) = similarity(&levels[side], signal);
        println!(
            "direction={side} frames={} score={score:.3} lag_frames={lag}",
            signal.len()
        );
        assert!(matches_speech(&levels[side], &levels[peer], signal));
        assert!(!matches_speech(&levels[peer], &levels[side], signal));
        assert!(!matches_speech(&levels[side], &levels[peer], &[]));
        let quiet: Vec<_> = signal.iter().map(|x| x / 65536.0).collect();
        assert!(similarity(&levels[side], &quiet).0 >= 0.85);
        assert!(!matches_speech(&levels[side], &levels[peer], &quiet));
        let mut delayed = vec![0.0; 5];
        delayed.extend(
            signal
                .iter()
                .enumerate()
                .map(|(i, &x)| if i % 40 == 11 { 0.0 } else { x }),
        );
        assert!(matches_speech(&levels[side], &levels[peer], &delayed));
    }
}

#[test]
fn silence_needs_active_source_and_both_controls() {
    let source = [300.0; 30];
    let mut observed = source;
    observed[10..20].fill(0.0);
    assert!(silent_between_controls(&source, &observed, 10..20));
    assert!(!silent_between_controls(&observed, &observed, 10..20));
    assert!(!silent_between_controls(&source, &source, 10..20));
    assert!(!silent_between_controls(&source, &[0.0; 30], 10..20));
    observed[20..].fill(0.0);
    assert!(!silent_between_controls(&source, &observed, 10..20));
}
