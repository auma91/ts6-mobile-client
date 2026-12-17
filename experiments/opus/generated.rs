//! Fixed generated phrases and their energy envelopes.
use std::io::Read;
#[cfg(windows)]
use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use ts6_audio::{PcmFrame, FRAME_SAMPLES};

const MAX_PCM_BYTES: usize = 960_000;
const MAX_SOURCE_BYTES: usize = 2 * (4 + MAX_PCM_BYTES);

#[cfg(windows)]
pub fn sources() -> Option<[Vec<PcmFrame>; 2]> {
    let shell = std::path::PathBuf::from(std::env::var_os("SystemRoot")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut child = Command::new(shell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("speech.ps1"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Drain concurrently so the child never blocks on a full pipe.
    let pipe = child.stdout.take()?;
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let result = pipe
            .take((MAX_SOURCE_BYTES + 1) as u64)
            .read_to_end(&mut out)
            .map(|_| out);
        let _ = send.send(result);
    });
    let limit = Instant::now() + Duration::from_secs(12);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if Instant::now() < limit => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                // Cleanup must not extend the admission deadline.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return None;
            }
        }
    }
    let output = receive
        .recv_timeout(limit.checked_duration_since(Instant::now())?)
        .ok()?
        .ok()?;
    parse_sources(&output)
}

pub(super) fn parse_sources(mut bytes: &[u8]) -> Option<[Vec<PcmFrame>; 2]> {
    if bytes.len() > MAX_SOURCE_BYTES {
        return None;
    }
    let mut sources = [Vec::new(), Vec::new()];
    for dest in &mut sources {
        let mut size = [0; 4];
        bytes.read_exact(&mut size).ok()?;
        let n = u32::from_le_bytes(size) as usize;
        if !(48_000..=MAX_PCM_BYTES).contains(&n) || !n.is_multiple_of(2) || bytes.len() < n {
            return None;
        }
        let (pcm, tail) = bytes.split_at(n);
        bytes = tail;
        *dest = pcm
            .chunks(FRAME_SAMPLES * 2)
            .map(|frame| {
                let mut samples = [0; FRAME_SAMPLES];
                for (dst, pair) in samples.iter_mut().zip(frame.as_chunks::<2>().0) {
                    *dst = i16::from_le_bytes(*pair);
                }
                samples
            })
            .collect();
    }
    bytes.is_empty().then_some(sources)
}

// Compare the 20 ms energy envelopes after bounded alignment. Score missing
// or silent frames against the full reference so trimming cannot inflate a match.
pub fn level(pcm: &PcmFrame) -> f64 {
    let power = pcm.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / FRAME_SAMPLES as f64;
    power.sqrt()
}

pub fn similarity(reference: &[f64], received: &[f64]) -> (f64, usize) {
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

pub fn matches_speech(reference: &[f64], other: &[f64], received: &[f64]) -> bool {
    // Correlation is invariant under scaling. Require at least three active
    // 20 ms frames, using the same RMS threshold as the mute controls.
    if received.iter().filter(|&&rms| rms >= 100.0).take(3).count() < 3 {
        return false;
    }
    let (score, _) = similarity(reference, received);
    score >= 0.85 && score >= similarity(other, received).0 + 0.10
}
