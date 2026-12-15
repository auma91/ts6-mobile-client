//! Compare the room receive path to a separate reference decoder per speaker.
//! Only locally generated synthetic packets may reach these decoders.
use super::*;
use audiopus::coder::GenericCtl;
use std::num::{NonZeroU16, NonZeroU64};
use ts6_audio::{
    wire::{
        playout::{self, Burst, Playout},
        IncomingPacket, LocalSlot, MappedSpeaker, OpusFrame, PacketKind, PacketOrigin, Room,
    },
    PacketAdmission, JITTER_DELAY_MS, MAX_SPEAKERS,
};
use ts6_session::{
    control::{Context, Control, Room as Channel},
    ports::mock::{FakeClock, MockAudio, MockKey, MockTransport},
    roster::{
        decoder::{EnterViewBatch, EnterViewCommand},
        MemberId, Roster, Stamp,
    },
};

struct Slot {
    owner: Option<MemberId>,
    decoder: Option<Decoder>,
}

struct Bank(Vec<Slot>);

impl Bank {
    fn new() -> audiopus::Result<Self> {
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

impl playout::Decoder for Bank {
    fn reset(&mut self, member: MemberId) {
        if let Some(slot) = self.0.iter_mut().find(|s| s.owner == Some(member)) {
            slot.owner = None;
            if let Some(decoder) = &mut slot.decoder {
                if decoder.reset_state().is_err() {
                    // Do not reuse a decoder with unknown history.
                    slot.decoder = None;
                }
            }
        }
    }

    fn decode(
        &mut self,
        member: MemberId,
        opus: OpusFrame<'_>,
        out: &mut PcmFrame,
    ) -> Option<usize> {
        let bytes = opus.as_bytes();
        if !accepts(bytes) {
            return None;
        }
        let slot = self
            .0
            .iter()
            .position(|s| s.owner == Some(member))
            .or_else(|| {
                self.0
                    .iter()
                    .position(|s| s.owner.is_none() && s.decoder.is_some())
            })?;
        let state = &mut self.0[slot];
        state.owner = Some(member);
        state
            .decoder
            .as_mut()?
            .decode(
                Some(packet::Packet::try_from(bytes).ok()?),
                out.as_mut_slice().try_into().ok()?,
                false,
            )
            .ok()
    }
}

fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

#[test]
fn two_room_streams_match_independent_decoders_across_wrap() {
    let context = Context::new(id(1), id(2), id(1));
    let key = MockKey {
        server: context.server,
        identity: context.identity,
        locked: false,
    };
    let mut control = Control::ready(
        context,
        id(10),
        &key,
        MockTransport::default(),
        MockAudio::default(),
        FakeClock::default(),
    )
    .unwrap();
    let context = control.snapshot().context;
    control
        .replace_tree(
            context,
            1,
            &[Channel {
                id: id(10),
                parent: None,
                locked: false,
                visible: None,
            }],
        )
        .unwrap();
    let mut roster = Roster::new(&control);
    let stamp = Stamp {
        cursor: control.snapshot().cursor(),
        sequence: id(1),
    };
    let local = LocalSlot {
        context,
        slot: NonZeroU16::new(7).unwrap(),
        member: MemberId(id(1)),
    };
    let rows = concat!(
        "notifycliententerview clid=7 ctid=10 client_nickname=Local client_type=0 client_unique_identifier=local=",
        "|clid=8 ctid=10 client_nickname=First client_type=0 client_unique_identifier=first=",
        "|clid=9 ctid=10 client_nickname=Second client_type=0 client_unique_identifier=second="
    );
    roster
        .replace_from_enter_view(
            &control,
            EnterViewBatch {
                stamp,
                local_slot: local.slot,
                local_member: local.member,
            },
            [EnterViewCommand {
                stamp,
                payload: rows.as_bytes(),
            }],
            |uid| match uid {
                "local=" => Some(local.member),
                "first=" => Some(MemberId(id(2))),
                "second=" => Some(MemberId(id(3))),
                _ => None,
            },
        )
        .unwrap();
    let bindings = [8, 9].map(|n| {
        let slot = NonZeroU16::new(n).unwrap();
        (
            slot,
            roster
                .resolve_slot(&control, stamp, slot)
                .unwrap()
                .member
                .id,
        )
    });
    let room = Room::current(&control, &mut roster, local).unwrap();
    let scope = room.scope();
    let mut playout = Playout::new(Bank::new().unwrap());
    let route = id(1);
    playout.sync(Some(&room), route, 0).unwrap();
    let encoders = [0, 1].map(|_| {
        let mut encoder = Encoder::new(RATE, Channels::Mono, Application::Voip).unwrap();
        encoder.set_bitrate(Bitrate::BitsPerSecond(32000)).unwrap();
        encoder
    });
    let mut references = [0, 1].map(|_| Decoder::new(RATE, Channels::Mono).unwrap());
    let mut due = std::collections::VecDeque::new();
    let burst = Burst {
        generation: id(1),
        first_sequence: u16::MAX - 3,
    };
    const COUNT: u16 = 64;
    for index in 0..=COUNT + (JITTER_DELAY_MS / FRAME_MS) as u16 {
        let now = u64::from(index) * FRAME_MS;
        if index <= COUNT {
            let mut sum = [0i16; FRAME_SAMPLES];
            for (i, (slot, member)) in bindings.iter().copied().enumerate() {
                let mut payload = [0; MAX_BYTES + 5];
                payload[..2]
                    .copy_from_slice(&burst.first_sequence.wrapping_add(index).to_be_bytes());
                payload[2..4].copy_from_slice(&slot.get().to_be_bytes());
                payload[4] = 4;
                let n = if index == COUNT {
                    0
                } else {
                    let input = signal(usize::from(index) + 77 * i);
                    let n = encoders[i].encode(&input, &mut payload[5..]).unwrap();
                    assert!(accepts(&payload[5..5 + n]));
                    let mut pcm = [0; FRAME_SAMPLES];
                    let pkt = packet::Packet::try_from(&payload[5..5 + n]).unwrap();
                    assert_eq!(
                        references[i]
                            .decode(Some(pkt), pcm.as_mut_slice().try_into().unwrap(), false)
                            .unwrap(),
                        FRAME_SAMPLES
                    );
                    for (out, sample) in sum.iter_mut().zip(pcm) {
                        *out = out.saturating_add(sample);
                    }
                    n
                };
                let voice = IncomingPacket::from_authenticated_parent(
                    PacketKind::Voice,
                    &payload[..5 + n],
                    Some(PacketOrigin {
                        scope,
                        room: id(10),
                        sender: member,
                        slot,
                    }),
                )
                .unwrap();
                assert_eq!(
                    playout.receive(
                        &room,
                        playout::Packet {
                            voice,
                            route,
                            burst
                        },
                        |wire_slot| {
                            bindings
                                .iter()
                                .find(|(s, _)| *s == wire_slot)
                                .map(|&(slot, member)| MappedSpeaker {
                                    scope,
                                    slot,
                                    member,
                                })
                        },
                        now
                    ),
                    Ok(PacketAdmission::Queued)
                );
            }
            if index < COUNT {
                assert!(sum.iter().any(|s| *s != 0));
            }
            due.push_back(sum);
        }
        let mut mixed = [1; FRAME_SAMPLES];
        assert!(playout.mix_due(&room, now, &mut mixed));
        if now < JITTER_DELAY_MS {
            assert!(mixed.iter().all(|s| *s == 0));
        } else {
            assert!(
                mixed == due.pop_front().unwrap(),
                "unexpected PCM at tick {index}"
            );
        }
    }
    assert!(due.is_empty());
}
