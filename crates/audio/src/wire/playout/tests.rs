use super::*;
use crate::{
    playback,
    wire::{
        tests::{id, mapping, member, Fixture},
        PacketKind, PacketOrigin,
    },
};
use ts6_session::control::Intent;

#[derive(Default)]
struct SyntheticDecoder {
    calls: Vec<(MemberId, u8)>,
    resets: Vec<MemberId>,
}

impl Decoder for SyntheticDecoder {
    fn decode(
        &mut self,
        member: MemberId,
        opus: OpusFrame<'_>,
        output: &mut PcmFrame,
    ) -> Option<usize> {
        let value = opus.as_bytes()[0];
        self.calls.push((member, value));
        output.fill(i16::from(value));
        // The failing fixture writes data but reports a short frame.
        Some(if value == 255 {
            FRAME_SAMPLES - 1
        } else {
            FRAME_SAMPLES
        })
    }

    fn reset(&mut self, member: MemberId) {
        self.resets.push(member);
    }
}

#[derive(Clone, Copy)]
struct Source {
    scope: Scope,
    member: u64,
    slot: u16,
    route: NonZeroU64,
    burst: Burst,
}

impl Source {
    fn new(room: &Room<'_>, member: u64, route: u64, first_sequence: u16) -> Self {
        Self {
            scope: room.scope(),
            member,
            slot: 0x1234,
            route: id(route),
            burst: Burst {
                generation: id(1),
                first_sequence,
            },
        }
    }

    fn mapped(self) -> MappedSpeaker {
        mapping(self.scope, NonZeroU16::new(self.slot).unwrap(), self.member)
    }

    fn input(
        self,
        playout: &mut Playout<SyntheticDecoder>,
        room: &Room<'_>,
        sequence: u16,
        value: Option<u8>,
        now: u64,
    ) -> Result<PacketAdmission, Error> {
        let [hi, lo] = sequence.to_be_bytes();
        let [slot_hi, slot_lo] = self.slot.to_be_bytes();
        let payload = [hi, lo, slot_hi, slot_lo, 4, value.unwrap_or_default()];
        playout.receive(
            room,
            Packet {
                voice: IncomingPacket::from_authenticated_parent(
                    PacketKind::Voice,
                    &payload[..5 + usize::from(value.is_some())],
                    Some(PacketOrigin {
                        scope: self.scope,
                        room: self.scope.channel,
                        sender: MemberId(id(self.member)),
                        slot: NonZeroU16::new(self.slot).unwrap(),
                    }),
                )
                .unwrap(),
                route: self.route,
                burst: self.burst,
            },
            |slot| Some(mapping(room.scope(), slot, self.member)),
            now,
        )
    }
}

fn mix(playout: &mut Playout<SyntheticDecoder>, room: &Room<'_>, now: u64, expected: i16) {
    let mut output = [-1; FRAME_SAMPLES];
    assert!(playout.mix_due(room, now, &mut output), "tick {now}");
    assert_eq!(output, [expected; FRAME_SAMPLES], "tick {now}");
    assert!(!playout.mix_due(room, now, &mut output));
}

#[test]
fn fresh_route_joins_mid_burst_with_bounded_reorder_and_normal_delay() {
    let mut fixture = Fixture::new();
    let room = Room::current(&fixture.control, &mut fixture.roster, fixture.local).unwrap();
    for reorder in [false, true] {
        let mut playout = Playout::new(SyntheticDecoder::default());
        let source = Source::new(&room, 200, 1, 100);
        playout.sync(Some(&room), source.route, 200).unwrap();
        assert_eq!(
            source.input(&mut playout, &room, 108, Some(80), 200),
            Ok(PacketAdmission::Queued)
        );
        if reorder {
            assert_eq!(
                source.input(&mut playout, &room, 105, Some(50), 205),
                Ok(PacketAdmission::Late)
            );
            assert_eq!(
                source.input(&mut playout, &room, 107, Some(70), 216),
                Ok(PacketAdmission::Queued)
            );
        }
        assert_eq!(
            source.input(&mut playout, &room, 109, Some(90), 220),
            Ok(PacketAdmission::Queued)
        );
        mix(&mut playout, &room, 220, 0);
        mix(&mut playout, &room, 240, if reorder { 70 } else { 80 });
        mix(&mut playout, &room, 260, if reorder { 80 } else { 90 });
        if reorder {
            mix(&mut playout, &room, 280, 90);
        }
    }
}

#[test]
fn route_replacement_and_reactivation_keep_burst_replay_bounds() {
    let mut fixture = Fixture::new();
    let room = Room::current(&fixture.control, &mut fixture.roster, fixture.local).unwrap();
    let mut playout = Playout::new(SyntheticDecoder::default());
    let old = Source::new(&room, 200, 1, 100);
    let current = Source {
        burst: Burst {
            generation: id(2),
            first_sequence: 500,
        },
        ..old
    };
    playout.sync(Some(&room), old.route, 0).unwrap();
    assert_eq!(
        old.input(&mut playout, &room, 100, Some(20), 0),
        Ok(PacketAdmission::Queued)
    );
    mix(&mut playout, &room, 40, 20);
    for (seq, now) in [(500, 41), (501, 61)] {
        assert_eq!(
            current.input(&mut playout, &room, seq, Some(99), now),
            Ok(PacketAdmission::Queued)
        );
    }
    let second_route = Source {
        route: id(2),
        ..current
    };
    playout.sync(Some(&room), second_route.route, 80).unwrap();
    assert_eq!(
        old.input(&mut playout, &room, 101, Some(99), 80),
        Err(Error::StaleRoute)
    );
    assert_eq!(
        Source {
            route: second_route.route,
            ..old
        }
        .input(&mut playout, &room, 101, Some(99), 80),
        Err(Error::RetiredBurst)
    );
    for seq in [500, 501] {
        assert_eq!(
            second_route.input(&mut playout, &room, seq, Some(99), 80),
            Ok(PacketAdmission::Late)
        );
    }
    assert_eq!(
        second_route.input(&mut playout, &room, 504, Some(40), 80),
        Ok(PacketAdmission::Queued)
    );
    assert_eq!(
        second_route.input(&mut playout, &room, 503, Some(30), 81),
        Ok(PacketAdmission::Queued)
    );
    mix(&mut playout, &room, 100, 0);
    mix(&mut playout, &room, 120, 30);
    mix(&mut playout, &room, 140, 40);
    playout.sync(None, second_route.route, 141).unwrap();

    let third_route = Source {
        route: id(3),
        ..current
    };
    playout.sync(Some(&room), third_route.route, 200).unwrap();
    assert_eq!(
        Source {
            route: third_route.route,
            ..old
        }
        .input(&mut playout, &room, 101, Some(99), 200),
        Err(Error::RetiredBurst)
    );
    for seq in [502, 503, 504] {
        assert_eq!(
            third_route.input(&mut playout, &room, seq, Some(99), 200),
            Ok(PacketAdmission::Late)
        );
    }
    assert_eq!(
        third_route.input(&mut playout, &room, 505, Some(50), 200),
        Ok(PacketAdmission::Queued)
    );
    mix(&mut playout, &room, 220, 0);
    mix(&mut playout, &room, 240, 50);
}

#[test]
fn reorders_wrapped_packets_before_decode_and_stops_at_the_marker() {
    let mut fixture = Fixture::new();
    let room = Room::current(&fixture.control, &mut fixture.roster, fixture.local).unwrap();
    let mut playout = Playout::new(SyntheticDecoder::default());
    let source = Source::new(&room, 200, 1, u16::MAX);
    playout.sync(Some(&room), source.route, 0).unwrap();
    for (seq, value, now, expected) in [
        (0, Some(80), 0, PacketAdmission::Queued),
        (u16::MAX, Some(40), 10, PacketAdmission::Queued),
        (u16::MAX, Some(90), 12, PacketAdmission::Duplicate),
        (9, Some(90), 14, PacketAdmission::OutsideWindow),
        (4, None, 16, PacketAdmission::Queued),
        (3, Some(120), 18, PacketAdmission::Queued),
        (4, None, 19, PacketAdmission::Duplicate),
    ] {
        assert_eq!(
            source.input(&mut playout, &room, seq, value, now),
            Ok(expected)
        );
    }
    assert!(playout.decoder.calls.is_empty());
    for (now, expected) in [(20, 0), (40, 40), (60, 80), (80, 40), (100, 0), (120, 120)] {
        mix(&mut playout, &room, now, expected);
    }
    assert_eq!(
        source.input(&mut playout, &room, 1, Some(22), 121),
        Ok(PacketAdmission::Late)
    );
    mix(&mut playout, &room, 140, 0);
    mix(&mut playout, &room, 160, 0);
    assert_eq!(
        playout.decoder.calls,
        [
            (MemberId(id(200)), 40),
            (MemberId(id(200)), 80),
            (MemberId(id(200)), 120)
        ]
    );
    assert_eq!(playout.decoder.resets, [MemberId(id(200)); 2]);
}

#[test]
fn requires_proven_restart_and_discards_the_old_burst_before_decoding() {
    let mut fixture = Fixture::new();
    let room = Room::current(&fixture.control, &mut fixture.roster, fixture.local).unwrap();
    let mut playout = Playout::new(SyntheticDecoder::default());
    let old = Source::new(&room, 200, 1, 100);
    playout.sync(Some(&room), old.route, 0).unwrap();
    assert_eq!(
        old.input(&mut playout, &room, 100, Some(64), 0),
        Ok(PacketAdmission::Queued)
    );
    assert_eq!(
        old.input(&mut playout, &room, 101, Some(90), 20),
        Ok(PacketAdmission::Queued)
    );
    mix(&mut playout, &room, 40, 64);
    let ambiguous = Source {
        burst: Burst {
            first_sequence: 0,
            ..old.burst
        },
        ..old
    };
    assert_eq!(
        ambiguous.input(&mut playout, &room, 0, Some(92), 45),
        Err(Error::AmbiguousBurst)
    );
    assert_eq!(
        old.input(&mut playout, &room, 102, Some(93), 46),
        Err(Error::AmbiguousBurst)
    );
    mix(&mut playout, &room, 60, 0);
    assert_eq!(playout.decoder.resets, [MemberId(id(200))]);
    let new = Source {
        burst: Burst {
            generation: id(2),
            first_sequence: 0,
        },
        ..old
    };
    assert_eq!(
        new.input(&mut playout, &room, 0, Some(96), 62),
        Ok(PacketAdmission::Queued)
    );
    assert_eq!(
        old.input(&mut playout, &room, 102, None, 63),
        Err(Error::RetiredBurst)
    );
    mix(&mut playout, &room, 100, 0);
    mix(&mut playout, &room, 120, 96);
    mix(&mut playout, &room, 140, 0);
    assert_eq!(playout.decoder.resets, [MemberId(id(200)); 2]);
}

#[test]
fn a_late_marker_closes_the_burst_without_creating_a_tick() {
    let mut fixture = Fixture::new();
    let room = Room::current(&fixture.control, &mut fixture.roster, fixture.local).unwrap();
    let mut playout = Playout::new(SyntheticDecoder::default());
    let source = Source::new(&room, 200, 1, 10);
    playout.sync(Some(&room), source.route, 0).unwrap();
    assert_eq!(
        source.input(&mut playout, &room, 10, Some(20), 0),
        Ok(PacketAdmission::Queued)
    );
    mix(&mut playout, &room, 40, 20);
    assert_eq!(
        source.input(&mut playout, &room, 11, None, 61),
        Ok(PacketAdmission::Late)
    );
    mix(&mut playout, &room, 61, 0);
    assert_eq!(
        source.input(&mut playout, &room, 12, Some(40), 62),
        Err(Error::AmbiguousBurst)
    );
    mix(&mut playout, &room, 80, 0);
    assert_eq!(playout.decoder.calls, [(MemberId(id(200)), 20)]);
    assert_eq!(playout.decoder.resets, [MemberId(id(200))]);
}

#[test]
fn stalls_drop_encoded_backlog_and_decode_failure_has_no_pcm() {
    let mut fixture = Fixture::new();
    let room = Room::current(&fixture.control, &mut fixture.roster, fixture.local).unwrap();
    let mut playout = Playout::new(SyntheticDecoder::default());
    let source = Source::new(&room, 200, 1, 40);
    playout.sync(Some(&room), source.route, 0).unwrap();
    for (seq, value, now) in [(40, 25, 0), (41, 30, 10), (42, 35, 20), (43, 255, 30)] {
        assert_eq!(
            source.input(&mut playout, &room, seq, Some(value), now),
            Ok(PacketAdmission::Queued)
        );
    }
    mix(&mut playout, &room, 40, 25);
    mix(&mut playout, &room, 105, 0);
    assert_eq!(
        source.input(&mut playout, &room, 44, Some(45), 111),
        Ok(PacketAdmission::Queued)
    );
    mix(&mut playout, &room, 120, 45);
    assert_eq!(
        playout.decoder.calls,
        [
            (MemberId(id(200)), 25),
            (MemberId(id(200)), 255),
            (MemberId(id(200)), 45)
        ]
    );
    assert_eq!(playout.decoder.resets, [MemberId(id(200)); 2]);
}

#[test]
fn encoded_playout_applies_gain_to_one_speaker_across_frames_and_concealment() {
    let mut fixture = Fixture::new();
    fixture.replace(2, &[member(100, 10), member(200, 10), member(300, 10)]);
    let room = Room::current(&fixture.control, &mut fixture.roster, fixture.local).unwrap();
    let mut playout = Playout::new(SyntheticDecoder::default());
    let first = Source::new(&room, 200, 1, 10);
    let second = Source {
        member: 300,
        slot: 0x1235,
        ..first
    };
    playout.sync(Some(&room), first.route, 0).unwrap();
    let half = SpeakerGain::from_percent(50).unwrap();
    assert!(!playout.set_gain(first.mapped(), first.route, half));
    for sequence in [10, 11, 13] {
        assert_eq!(
            first.input(&mut playout, &room, sequence, Some(80), 0),
            Ok(PacketAdmission::Queued)
        );
    }
    assert!(playout.set_gain(first.mapped(), first.route, half));
    assert!(!playout.set_gain(second.mapped(), second.route, SpeakerGain::MUTED));
    for sequence in 10..=13 {
        assert_eq!(
            second.input(&mut playout, &room, sequence, Some(30), 0),
            Ok(PacketAdmission::Queued)
        );
    }
    let wrong_slot = Source {
        slot: second.slot,
        ..first
    };
    assert!(!playout.set_gain(wrong_slot.mapped(), first.route, SpeakerGain::MUTED));
    mix(&mut playout, &room, 40, 70);
    mix(&mut playout, &room, 60, 70);

    assert!(playout.set_gain(first.mapped(), first.route, SpeakerGain::MUTED));
    mix(&mut playout, &room, 80, 30);
    let boosted = SpeakerGain::from_percent(150).unwrap();
    assert!(playout.set_gain(first.mapped(), first.route, boosted));
    mix(&mut playout, &room, 100, 150);

    let next_burst = Source {
        burst: Burst {
            generation: id(2),
            first_sequence: 50,
        },
        ..first
    };
    assert_eq!(
        next_burst.input(&mut playout, &room, 50, Some(80), 101),
        Ok(PacketAdmission::Queued)
    );
    mix(&mut playout, &room, 160, 120);
}

#[test]
fn scope_route_and_deafen_revoke_queued_audio_and_slot_reuse() {
    let mut fixture = Fixture::new();
    let mut playout = Playout::new(SyntheticDecoder::default());
    let old = {
        let room = Room::current(&fixture.control, &mut fixture.roster, fixture.local).unwrap();
        let source = Source::new(&room, 200, 1, 10);
        playout.sync(Some(&room), source.route, 0).unwrap();
        assert_eq!(
            source.input(&mut playout, &room, 10, Some(20), 0),
            Ok(PacketAdmission::Queued)
        );
        assert_eq!(
            source.input(&mut playout, &room, 11, Some(99), 1),
            Ok(PacketAdmission::Queued)
        );
        let half = SpeakerGain::from_percent(50).unwrap();
        assert!(playout.set_gain(source.mapped(), source.route, half));
        mix(&mut playout, &room, 40, 10);
        source
    };
    fixture.replace(2, &[member(100, 10), member(300, 10)]);
    let replacement = {
        let room = Room::current(&fixture.control, &mut fixture.roster, fixture.local).unwrap();
        playout.sync(Some(&room), old.route, 41).unwrap();
        assert_eq!(
            old.input(&mut playout, &room, 11, Some(99), 42),
            Err(Error::Wire(super::super::Error::StaleScope))
        );
        assert_eq!(
            Source {
                scope: room.scope(),
                ..old
            }
            .input(&mut playout, &room, 11, Some(99), 42),
            Err(Error::Wire(super::super::Error::UnmappedSpeaker))
        );
        mix(&mut playout, &room, 61, 0);
        let replacement = Source::new(&room, 300, 1, 10);
        assert_eq!(
            replacement.input(&mut playout, &room, 10, Some(30), 62),
            Ok(PacketAdmission::Queued)
        );
        assert!(!playout.set_gain(old.mapped(), old.route, SpeakerGain::MUTED));
        let stale_scope = Source {
            scope: old.scope,
            ..replacement
        };
        assert!(!playout.set_gain(stale_scope.mapped(), replacement.route, SpeakerGain::MUTED));
        mix(&mut playout, &room, 121, 30);
        assert!(playout.set_gain(replacement.mapped(), replacement.route, SpeakerGain::MUTED));
        assert_eq!(
            replacement.input(&mut playout, &room, 11, Some(99), 122),
            Ok(PacketAdmission::Queued)
        );
        let new_route = Source {
            route: id(2),
            ..replacement
        };
        playout.sync(Some(&room), new_route.route, 123).unwrap();
        assert_eq!(
            replacement.input(&mut playout, &room, 11, Some(99), 124),
            Err(Error::StaleRoute)
        );
        mix(&mut playout, &room, 143, 0);
        assert_eq!(
            new_route.input(&mut playout, &room, 10, Some(99), 144),
            Ok(PacketAdmission::Late)
        );
        assert!(!playout.set_gain(new_route.mapped(), new_route.route, SpeakerGain::MUTED));
        assert_eq!(
            new_route.input(&mut playout, &room, 12, Some(40), 144),
            Ok(PacketAdmission::Queued)
        );
        assert!(!playout.set_gain(replacement.mapped(), replacement.route, SpeakerGain::MUTED));
        mix(&mut playout, &room, 203, 40);
        assert_eq!(
            new_route.input(&mut playout, &room, 13, Some(99), 204),
            Ok(PacketAdmission::Queued)
        );
        new_route
    };

    let (mut writer, mut callback) = playback();
    assert!(writer.queue(&[40; FRAME_SAMPLES]));
    let mut output = [0; 3];
    assert_eq!(callback.render(&mut output), 3);
    fixture.command(1, Intent::Deafen(true));
    assert!(matches!(
        Room::current(&fixture.control, &mut fixture.roster, fixture.local),
        Err(super::super::Error::Deafened)
    ));
    writer.stop();
    playout.sync(None, replacement.route, 205).unwrap();
    assert!(!playout.set_gain(replacement.mapped(), replacement.route, SpeakerGain::MUTED));
    assert_eq!(callback.render(&mut output), 0);
    assert_eq!(output, [0; 3]);
    fixture.command(2, Intent::Deafen(false));
    let room = Room::current(&fixture.control, &mut fixture.roster, fixture.local).unwrap();
    assert_eq!(
        playout.sync(Some(&room), replacement.route, 210),
        Err(Error::StaleRoute)
    );
    playout.sync(Some(&room), id(3), 210).unwrap();
    assert_eq!(
        replacement.input(&mut playout, &room, 13, Some(99), 211),
        Err(Error::StaleRoute)
    );
    mix(&mut playout, &room, 250, 0);
    assert_eq!(
        playout.decoder.calls,
        [
            (MemberId(id(200)), 20),
            (MemberId(id(300)), 30),
            (MemberId(id(300)), 40)
        ]
    );
    assert_eq!(
        playout.decoder.resets,
        [MemberId(id(200)), MemberId(id(300)), MemberId(id(300))]
    );
}

#[test]
fn simultaneous_speakers_mix_and_conflicting_slot_evidence_retires_the_binding() {
    let mut fixture = Fixture::new();
    fixture.replace(2, &[member(100, 10), member(200, 10), member(300, 10)]);
    let room = Room::current(&fixture.control, &mut fixture.roster, fixture.local).unwrap();
    let mut playout = Playout::new(SyntheticDecoder::default());
    let first = Source::new(&room, 200, 1, 10);
    let second = Source {
        member: 300,
        slot: 0x1235,
        ..first
    };
    playout.sync(Some(&room), first.route, 0).unwrap();
    for (source, value) in [(first, 20), (second, 60)] {
        assert_eq!(
            source.input(&mut playout, &room, 10, Some(value), 0),
            Ok(PacketAdmission::Queued)
        );
        assert_eq!(
            source.input(&mut playout, &room, 11, Some(value), 0),
            Ok(PacketAdmission::Queued)
        );
    }
    mix(&mut playout, &room, 40, 80);
    let conflict = Source {
        slot: first.slot,
        ..second
    };
    assert_eq!(
        conflict.input(&mut playout, &room, 12, Some(55), 41),
        Err(Error::SlotConflict)
    );
    playout.sync(Some(&room), first.route, 41).unwrap();
    assert_eq!(
        first.input(&mut playout, &room, 12, Some(20), 42),
        Err(Error::SlotConflict)
    );
    assert!(!playout.set_gain(first.mapped(), first.route, SpeakerGain::MUTED));
    mix(&mut playout, &room, 60, 0);
    assert_eq!(
        playout.decoder.calls,
        [(MemberId(id(200)), 20), (MemberId(id(300)), 60)]
    );
    assert_eq!(
        playout.decoder.resets,
        [MemberId(id(200)), MemberId(id(300))]
    );
}
