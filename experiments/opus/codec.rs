//! Windows-only offline reference-codec experiment. No protocol framing.
#![forbid(unsafe_code)]

use audiopus::{
    coder::{Decoder, Encoder},
    packet, Application, Bitrate, Channels, SampleRate,
};
use std::time::{Duration, Instant};
use ts6_audio::{playback, PcmFrame, FRAME_MS, FRAME_SAMPLES, SAMPLE_RATE_HZ};

const RATE: SampleRate = SampleRate::Hz48000;
const MAX_BYTES: usize = 256; // Fixture envelope, not a wire limit.
const FRAMES: usize = 1000;

fn accepts(data: &[u8]) -> bool {
    if data.is_empty() || data.len() > MAX_BYTES {
        return false;
    }
    let Ok(pkt) = packet::Packet::try_from(data) else {
        return false;
    };
    packet::nb_channels(pkt) == Ok(Channels::Mono)
        && packet::Packet::try_from(data).and_then(|frame| packet::nb_samples(frame, RATE))
            == Ok(FRAME_SAMPLES)
}

fn signal(index: usize) -> PcmFrame {
    std::array::from_fn(|n| {
        let t = (index * FRAME_SAMPLES + n) as f64 / SAMPLE_RATE_HZ as f64;
        let tone = |hz: f64| (std::f64::consts::TAU * t * hz).sin();
        ((0.7 + 0.3 * tone(3.0)) * (8000.0 * tone(220.0) + 3000.0 * tone(660.0))) as i16
    })
}

fn experiment(bps: i32) -> audiopus::Result<()> {
    let mut sender = Encoder::new(RATE, Channels::Mono, Application::Voip)?;
    sender.set_bitrate(Bitrate::BitsPerSecond(bps))?;
    sender.set_packet_loss_perc(3)?;
    let mut receiver = Decoder::new(RATE, Channels::Mono)?;
    let (mut writer, mut callback) = playback();
    let mut bytes = [0; MAX_BYTES];
    let mut decoded = [0; FRAME_SAMPLES];
    let mut output = [0; FRAME_SAMPLES];
    let mut delays = [Duration::ZERO; FRAMES];
    let mut largest = 0;
    let mut concealed = 0;
    let mut recovered = 0;
    let mut last_loss = false;
    for (index, delay) in delays.iter_mut().enumerate() {
        let pcm = signal(index);
        let start = Instant::now();
        let len = sender.encode(&pcm, &mut bytes)?;
        largest = largest.max(len);
        assert!(accepts(&bytes[..len]));
        let lost = (index * 37 + 17) % 100 < 3;
        let next = if lost {
            concealed += 1;
            None
        } else {
            Some(packet::Packet::try_from(&bytes[..len])?)
        };
        let count = receiver.decode(next, decoded.as_mut_slice().try_into()?, false)?;
        *delay = start.elapsed();
        assert_eq!(count, FRAME_SAMPLES);
        assert!(writer.queue(&decoded));
        assert_eq!(callback.render(&mut output), FRAME_SAMPLES);
        assert_eq!(output, decoded);
        if !lost {
            assert!(output.iter().any(|s| s.unsigned_abs() > 100));
            if last_loss {
                recovered += 1;
            }
        }
        last_loss = lost;
    }
    assert_eq!((concealed, recovered), (30, 30));
    writer.stop();
    assert_eq!(callback.render(&mut output), 0);
    assert_eq!(output, [0; FRAME_SAMPLES]);
    delays.sort_unstable();
    let late = delays
        .iter()
        .filter(|d| **d >= Duration::from_millis(FRAME_MS))
        .count();
    println!("bps={bps} frames={FRAMES} concealed={concealed} recovered={recovered} max_bytes={largest} lookahead_samples={} p95_us={} late={late}",sender.lookahead()?,delays[FRAMES*95/100-1].as_micros());
    Ok(())
}

fn main() -> audiopus::Result<()> {
    println!("{}", audiopus::version());
    assert_eq!(audiopus::version(), "libopus 1.6.1");
    assert_eq!((SAMPLE_RATE_HZ, FRAME_MS, FRAME_SAMPLES), (48000, 20, 960));
    for rate in [16000, 32000, 64000] {
        experiment(rate)?;
    }
    Ok(())
}

#[cfg(test)]
mod duplex;

#[cfg(test)]
mod room;

#[cfg(test)]
mod room_codec;

#[cfg(test)]
mod session_room;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_out_of_envelope_frames() -> audiopus::Result<()> {
        assert!(!accepts(&[]));
        assert!(!accepts(&[0; MAX_BYTES + 1]));
        let mono = Encoder::new(RATE, Channels::Mono, Application::Voip)?;
        let mut data = [0; MAX_BYTES];
        let pcm = signal(1);
        let short = mono.encode(&pcm[..FRAME_SAMPLES / 2], &mut data)?;
        assert!(!accepts(&data[..short]));
        let normal = mono.encode(&pcm, &mut data)?;
        assert!(accepts(&data[..normal]));
        Ok(())
    }

    #[test]
    fn lost_frames_and_recovery() -> audiopus::Result<()> {
        assert_eq!(audiopus::version(), "libopus 1.6.1");
        experiment(32000)
    }
}

#[cfg(all(test, windows))]
mod speech;
