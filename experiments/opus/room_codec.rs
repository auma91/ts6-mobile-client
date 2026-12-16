//! Bounded worker-side codec for locally generated Opus fixtures.
use super::{accepts, Channels, Decoder, PcmFrame, RATE};
use audiopus::{coder::GenericCtl, packet};
use ts6_audio::{
    wire::{playout, OpusFrame},
    FRAME_SAMPLES, MAX_SPEAKERS,
};
use ts6_session::roster::MemberId;

pub(super) use ts6_codec_probe::LocalEncoder;

struct Slot {
    owner: Option<MemberId>,
    decoder: Option<Decoder>,
}

pub(super) struct DecoderBank(Vec<Slot>);

impl DecoderBank {
    pub(super) fn new() -> audiopus::Result<Self> {
        let mut slots = Vec::with_capacity(MAX_SPEAKERS);
        for _ in 0..MAX_SPEAKERS {
            slots.push(Slot {
                owner: None,
                decoder: Some(Decoder::new(RATE, Channels::Mono)?),
            });
        }
        Ok(Self(slots))
    }
}

impl playout::Decoder for DecoderBank {
    fn reset(&mut self, member: MemberId) {
        if let Some(slot) = self.0.iter_mut().find(|slot| slot.owner == Some(member)) {
            slot.owner = None;
            if let Some(decoder) = &mut slot.decoder {
                if decoder.reset_state().is_err() {
                    // Retire this slot when its codec history cannot be cleared.
                    slot.decoder = None;
                }
            }
        }
    }

    fn decode(
        &mut self,
        member: MemberId,
        opus: OpusFrame<'_>,
        output: &mut PcmFrame,
    ) -> Option<usize> {
        let bytes = opus.as_bytes();
        if !accepts(bytes) {
            return None;
        }
        let slot = self
            .0
            .iter()
            .position(|slot| slot.owner == Some(member))
            .or_else(|| {
                self.0
                    .iter()
                    .position(|slot| slot.owner.is_none() && slot.decoder.is_some())
            })?;
        let state = &mut self.0[slot];
        state.owner = Some(member);
        decode_frame(state.decoder.as_mut()?, bytes, output).then_some(FRAME_SAMPLES)
    }
}

pub(super) fn decode_frame(decoder: &mut Decoder, bytes: &[u8], output: &mut PcmFrame) -> bool {
    packet::Packet::try_from(bytes)
        .and_then(|packet| decoder.decode(Some(packet), output.as_mut_slice().try_into()?, false))
        == Ok(FRAME_SAMPLES)
}
