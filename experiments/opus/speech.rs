//! Offline comparison for the later lab. Only locally encoded packets reach
//! the decoder. No microphone, output device, server or external fixture.
use super::{
    packet, room_codec::LocalEncoder, Channels, Decoder, PcmFrame, FRAME_SAMPLES, MAX_BYTES, RATE,
};
use std::{io::Read, process::Command};

#[path = "speech_gates.rs"]
mod gates;

fn sources() -> [Vec<PcmFrame>; 2] {
    let shell = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let output = Command::new(shell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("speech.ps1"),
        ])
        .output()
        .expect("start offline speech synthesizer");
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "offline speech generation failed"
    );
    let mut bytes = output.stdout.as_slice();
    let sources = std::array::from_fn(|_| {
        let mut size = [0; 4];
        bytes.read_exact(&mut size).unwrap();
        let n = u32::from_le_bytes(size) as usize;
        assert!((48000..=960000).contains(&n) && n.is_multiple_of(2));
        let (pcm, tail) = bytes.split_at(n);
        bytes = tail;
        pcm.chunks(FRAME_SAMPLES * 2)
            .map(|frame| {
                let mut samples = [0; FRAME_SAMPLES];
                for (dst, pair) in samples.iter_mut().zip(frame.as_chunks::<2>().0) {
                    *dst = i16::from_le_bytes(*pair);
                }
                samples
            })
            .collect()
    });
    assert!(bytes.is_empty());
    sources
}

// Compare the 20 ms energy envelopes after bounded alignment. Score missing
// or silent frames against the full reference so trimming cannot inflate a match.
fn level(pcm: &PcmFrame) -> f64 {
    let power = pcm.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / FRAME_SAMPLES as f64;
    power.sqrt()
}

fn similarity(reference: &[f64], received: &[f64]) -> (f64, usize) {
    let norm = |levels: &[f64]| levels.iter().map(|v| v * v).sum::<f64>().sqrt();
    let divisor = norm(reference) * norm(received);
    if divisor == 0.0 {
        return (0.0, 0);
    }
    (0..=10)
        .map(|offset| {
            let dot = reference
                .iter()
                .zip(received.iter().skip(offset))
                .map(|(x, y)| x * y)
                .sum::<f64>();
            (dot / divisor, offset)
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .unwrap()
}

fn matches_speech(reference: &[f64], other: &[f64], received: &[f64]) -> bool {
    // Correlation is invariant under scaling. Require at least three active
    // 20 ms frames, using the same RMS threshold as the mute controls.
    if received.iter().filter(|&&rms| rms >= 100.0).take(3).count() < 3 {
        return false;
    }
    let (score, _) = similarity(reference, received);
    score >= 0.85 && score >= similarity(other, received).0 + 0.10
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
