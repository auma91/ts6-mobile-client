//! Local fixture encoding for the paired experiment. Never inspect a network
//! packet with the reference codec. The paired observer compares bytes first.
#![forbid(unsafe_code)]
use audiopus::{coder::Encoder, packet, Application, Bitrate, Channels, SampleRate};
use ts6_audio::{PcmFrame, FRAME_SAMPLES};

pub const RATE: SampleRate = SampleRate::Hz48000;
pub const MAX_BYTES: usize = 256; // Fixture envelope, not a wire limit.

/// Check the envelope of locally encoded samples only.
pub fn accepts(data: &[u8]) -> bool {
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

pub struct LocalEncoder(Encoder);

impl LocalEncoder {
    pub fn new() -> audiopus::Result<Self> {
        let mut encoder = Encoder::new(RATE, Channels::Mono, Application::Voip)?;
        encoder.set_bitrate(Bitrate::BitsPerSecond(32000))?;
        Ok(Self(encoder))
    }

    pub fn encode(&mut self, pcm: &PcmFrame, output: &mut [u8]) -> Option<usize> {
        let output = output.get_mut(..MAX_BYTES)?;
        let len = self.0.encode(pcm, output).ok()?;
        accepts(output.get(..len)?).then_some(len)
    }
}

#[cfg(any(windows, target_os = "android"))]
pub mod generated;

#[cfg(any(windows, target_os = "android"))]
pub mod track;
