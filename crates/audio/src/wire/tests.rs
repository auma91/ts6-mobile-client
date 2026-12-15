use super::*;
use crate::{capture_source, CaptureRegistrations};
use std::cell::Cell;
use ts6_session::{
    control::{Capability, Command, Evidence, Intent, Permissions, SCHEMA},
    ports::mock::{FakeClock, MockKey, MockTransport},
    roster::{DisplayName, Stamp, TalkPower},
};

type Session = Control<MockTransport, CaptureSource, FakeClock>;

const VOICE: [u8; 8] = [0xab, 0xcd, 0x12, 0x34, 4, 0x01, 0x02, 0x03];
const END: [u8; 5] = [0xff, 0xff, 0x12, 0x34, 4];

pub(super) fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

fn slot(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap()
}

pub(super) fn member(n: u64, room: u64) -> Member {
    Member {
        id: MemberId(id(n)),
        channel: id(room),
        name: DisplayName::new("Synthetic member").unwrap(),
        talk_power: TalkPower::Unknown,
    }
}

pub(super) struct Fixture {
    pub(super) control: Session,
    pub(super) roster: Roster,
    pub(super) local: LocalSlot,
    registrations: CaptureRegistrations,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let candidate = Context::new(id(1), id(2), id(3));
        let key = MockKey {
            server: candidate.server,
            identity: candidate.identity,
            locked: false,
        };
        let (source, registrations) = capture_source();
        let mut control = Control::ready(
            candidate,
            id(10),
            &key,
            MockTransport::default(),
            source,
            FakeClock::default(),
        )
        .unwrap();
        let context = control.snapshot().context;
        let rooms = [10, 20].map(|channel| ts6_session::control::Room {
            id: id(channel),
            parent: None,
            locked: false,
            visible: None,
        });
        control.replace_tree(context, 1, &rooms).unwrap();
        control
            .update(
                context,
                2,
                ts6_session::control::Update::Permissions(
                    id(10),
                    Permissions {
                        talk: Capability::Available(Evidence::Synthetic),
                        ..Permissions::default()
                    },
                ),
            )
            .unwrap();
        control
            .update(
                context,
                3,
                ts6_session::control::Update::MicPermission(true),
            )
            .unwrap();
        let local = LocalSlot {
            context,
            slot: slot(7),
            member: MemberId(id(100)),
        };
        let mut fixture = Self {
            roster: Roster::new(&control),
            control,
            local,
            registrations,
        };
        fixture.replace(1, &[member(100, 10), member(200, 10), member(300, 20)]);
        fixture
    }

    pub(super) fn replace(&mut self, sequence: u64, members: &[Member]) {
        self.roster
            .replace(
                &self.control,
                Stamp {
                    cursor: self.control.snapshot().cursor(),
                    sequence: id(sequence),
                },
                self.local.member,
                members,
            )
            .unwrap();
    }

    pub(super) fn command(&mut self, request: u64, intent: Intent) {
        self.control
            .submit(Command {
                schema: SCHEMA,
                context: self.control.snapshot().context,
                id: id(request),
                intent,
            })
            .unwrap();
    }

    fn press(&mut self, request: u64) {
        self.command(
            request,
            Intent::Press(self.control.snapshot().view.capture_generation),
        );
    }
}

pub(super) fn mapping(scope: Scope, slot: NonZeroU16, member: u64) -> MappedSpeaker {
    MappedSpeaker {
        scope,
        slot,
        member: MemberId(id(member)),
    }
}

fn origin(scope: Scope, sender: u64) -> PacketOrigin {
    PacketOrigin {
        scope,
        room: scope.channel,
        sender: MemberId(id(sender)),
        slot: slot(0x1234),
    }
}

fn packet(scope: Scope, sender: u64, bytes: &[u8]) -> IncomingPacket<'_> {
    IncomingPacket::from_authenticated_parent(PacketKind::Voice, bytes, Some(origin(scope, sender)))
        .unwrap()
}

struct CaptureClock(Cell<u64>);

impl CaptureClock {
    fn at(now_ms: u64) -> Self {
        Self(Cell::new(now_ms))
    }
}

impl Clock for CaptureClock {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

#[test]
fn client_bytes_use_parent_id_and_enforce_bounds() {
    let speech = Speech::Audio(OpusFrame::new(&[0x41, 0xb2]).unwrap());
    let mut output = [0xcc; MAX_CLIENT_PAYLOAD_BYTES + 1];
    let bytes = encode_client_payload(0xfedc, speech, &mut output).unwrap();
    assert_eq!(bytes, [0xfe, 0xdc, 4, 0x41, 0xb2]);
    assert!(output[5..].iter().all(|byte| *byte == 0xcc));

    let full = [0x5a; MAX_OPUS_BYTES];
    let speech = Speech::Audio(OpusFrame::new(&full).unwrap());
    let bytes = encode_client_payload(u16::MAX, speech, &mut output).unwrap();
    assert_eq!(&bytes[..3], &[0xff, 0xff, 4]);
    assert_eq!(&bytes[3..], &full);
    assert_eq!(output[MAX_CLIENT_PAYLOAD_BYTES], 0xcc);

    let mut short = [0xcc; MAX_CLIENT_PAYLOAD_BYTES - 1];
    assert_eq!(
        encode_client_payload(0, speech, &mut short),
        Err(Error::OutputTooSmall)
    );
    assert_eq!(short, [0xcc; MAX_CLIENT_PAYLOAD_BYTES - 1]);
    assert_eq!(
        encode_client_payload(0, Speech::End, &mut output).unwrap(),
        [0, 0, 4]
    );
    assert_eq!(OpusFrame::new(&[]), Err(Error::EmptyAudio));
    assert_eq!(
        OpusFrame::new(&[0; MAX_OPUS_BYTES + 1]),
        Err(Error::Oversized)
    );
}

#[test]
fn speech_debug_omits_the_encoded_audio() {
    let first = Speech::Audio(OpusFrame::new(&[17, 21, 32]).unwrap());
    let other = Speech::Audio(OpusFrame::new(&[99]).unwrap());
    assert_eq!(format!("{first:?}"), format!("{other:?}"));
    assert_eq!(format!("{first:#?}"), format!("{other:#?}"));
}

#[test]
fn receive_delivers_borrowed_opus_and_end_to_verified_member() {
    let mut f = Fixture::new();
    let room = Room::current(&f.control, &mut f.roster, f.local).unwrap();
    let scope = room.scope();
    let lookup = |slot: NonZeroU16| {
        assert_eq!(slot.get(), 0x1234);
        Some(mapping(scope, slot, 200))
    };
    let voice = &VOICE;
    room.receive(packet(scope, 200, voice), lookup, |member, seq, speech| {
        assert_eq!(member, MemberId(id(200)));
        assert_eq!(seq, 0xabcd);
        let Speech::Audio(frame) = speech else {
            panic!("expected speech")
        };
        assert_eq!(frame.as_bytes(), &voice[5..]);
        assert_eq!(frame.as_bytes().as_ptr(), voice[5..].as_ptr());
    })
    .unwrap();
    room.receive(packet(scope, 200, &END), lookup, |member, seq, speech| {
        assert_eq!(member, MemberId(id(200)));
        assert_eq!(seq, u16::MAX);
        assert_eq!(speech, Speech::End);
    })
    .unwrap();

    let mut full = [0x56; MAX_SERVER_PAYLOAD_BYTES];
    full[..5].copy_from_slice(&[0, 0, 0x12, 0x34, 4]);
    room.receive(packet(scope, 200, &full), lookup, |_, seq, speech| {
        assert_eq!(seq, 0);
        assert_eq!(speech, Speech::Audio(OpusFrame::new(&full[5..]).unwrap()));
    })
    .unwrap();
}

#[test]
fn malformed_and_whisper_packets_stop_at_ingress() {
    let mut f = Fixture::new();
    let room = Room::current(&f.control, &mut f.roster, f.local).unwrap();
    let scope = room.scope();
    let check = |kind, bytes: &[u8], expected| {
        assert_eq!(
            IncomingPacket::from_authenticated_parent(kind, bytes, Some(origin(scope, 200)),).err(),
            Some(expected)
        );
    };
    for len in 0..SERVER_HEADER_BYTES {
        check(PacketKind::Voice, &VOICE[..len], Error::Truncated);
    }
    let mut oversized = [0; MAX_SERVER_PAYLOAD_BYTES + 1];
    oversized[..VOICE.len()].copy_from_slice(&VOICE);
    check(PacketKind::Voice, &oversized, Error::Oversized);
    check(PacketKind::Whisper, &VOICE, Error::Whisper);
    check(PacketKind::Whisper, &END, Error::Whisper);
    for codec in [0, 3, 5, u8::MAX] {
        check(
            PacketKind::Voice,
            &[0, 1, 0x12, 0x34, codec],
            Error::UnsupportedCodec,
        );
    }
    for bad_slot in [0, f.local.slot.get()] {
        let [hi, lo] = bad_slot.to_be_bytes();
        check(PacketKind::Voice, &[0, 1, hi, lo, 4], Error::InvalidSpeaker);
    }
}

#[test]
fn slot_evidence_must_match_scope_slot_and_current_remote_membership() {
    let mut f = Fixture::new();
    let old = Room::current(&f.control, &mut f.roster, f.local)
        .unwrap()
        .scope();
    f.replace(2, &[member(100, 10), member(201, 10), member(300, 20)]);
    let room = Room::current(&f.control, &mut f.roster, f.local).unwrap();
    let current = room.scope();
    let raw_slot = slot(0x1234);
    let deliver = |_: MemberId, _: u16, _: Speech<'_>| panic!("unexpected handoff");
    assert_eq!(
        room.receive(
            packet(old, 200, &VOICE),
            |_| panic!("stale packet"),
            deliver
        ),
        Err(Error::StaleScope)
    );
    for bad in [
        None,
        Some(mapping(old, raw_slot, 201)),
        Some(mapping(current, slot(55), 201)),
        Some(mapping(current, raw_slot, 100)),
        Some(mapping(current, raw_slot, u64::from(raw_slot.get()))),
    ] {
        for bytes in [&VOICE[..], &END[..]] {
            assert_eq!(
                room.receive(packet(current, 201, bytes), |_| bad, deliver),
                Err(Error::UnmappedSpeaker)
            );
        }
    }
    for sender in [200, 300] {
        // Matching transport evidence cannot replace current room membership.
        assert_eq!(
            room.receive(
                packet(current, sender, &VOICE),
                |slot| Some(mapping(current, slot, sender)),
                deliver,
            ),
            Err(Error::UnmappedSpeaker)
        );
    }
    assert_eq!(
        room.receive(
            packet(current, 201, &VOICE),
            |slot| Some(mapping(current, slot, 201)),
            |speaker, _, _| speaker,
        ),
        Ok(MemberId(id(201)))
    );
}

#[test]
fn delayed_old_room_packets_cannot_inherit_the_reused_slot() {
    let mut f = Fixture::new();
    let old = Room::current(&f.control, &mut f.roster, f.local)
        .unwrap()
        .scope();
    let old_origin = origin(old, 200);
    let payloads = [&VOICE[..], &END[..]];
    let queued = payloads.map(|bytes| packet(old, 200, bytes));

    let context = f.control.snapshot().context;
    f.control
        .update(context, 4, ts6_session::control::Update::Placement(id(20)))
        .unwrap();
    f.replace(2, &[member(100, 20), member(200, 20), member(300, 20)]);
    let room = Room::current(&f.control, &mut f.roster, f.local).unwrap();
    let current = room.scope();
    let lookup = |slot| Some(mapping(current, slot, 300));
    let deliver = |_: MemberId, _: u16, _: Speech<'_>| panic!("unexpected handoff");

    for (bytes, queued) in payloads.into_iter().zip(queued) {
        assert_eq!(
            room.receive(queued, |_| panic!("stale packet reached lookup"), deliver),
            Err(Error::StaleScope)
        );
        let late =
            IncomingPacket::from_authenticated_parent(PacketKind::Voice, bytes, Some(old_origin))
                .unwrap();
        assert_eq!(
            room.receive(late, |_| panic!("stale packet reached lookup"), deliver),
            Err(Error::StaleScope)
        );
        assert_eq!(
            IncomingPacket::from_authenticated_parent(PacketKind::Voice, bytes, None).err(),
            Some(Error::MissingPacketOrigin)
        );
        let restamped = PacketOrigin {
            scope: current,
            ..old_origin
        };
        assert_eq!(
            IncomingPacket::from_authenticated_parent(PacketKind::Voice, bytes, Some(restamped))
                .err(),
            Some(Error::PacketOriginMismatch)
        );

        // Even if an adapter incorrectly restamps both scope and room, the
        // authenticated old sender does not match the reused slot's occupant.
        let restamped = PacketOrigin {
            room: id(20),
            ..restamped
        };
        let delayed =
            IncomingPacket::from_authenticated_parent(PacketKind::Voice, bytes, Some(restamped))
                .unwrap();
        assert_eq!(
            room.receive(delayed, lookup, deliver),
            Err(Error::UnmappedSpeaker)
        );
        assert_eq!(
            room.receive(packet(current, 300, bytes), lookup, |speaker, _, _| speaker),
            Ok(MemberId(id(300)))
        );
    }
}

#[test]
fn authenticated_slot_and_sender_are_checked_at_ingress() {
    let mut f = Fixture::new();
    let scope = Room::current(&f.control, &mut f.roster, f.local)
        .unwrap()
        .scope();
    for (evidence, expected) in [
        (
            PacketOrigin {
                slot: slot(0x4321),
                ..origin(scope, 200)
            },
            Error::PacketOriginMismatch,
        ),
        (origin(scope, 100), Error::InvalidSpeaker),
    ] {
        assert_eq!(
            IncomingPacket::from_authenticated_parent(PacketKind::Voice, &VOICE, Some(evidence))
                .err(),
            Some(expected)
        );
    }
}

#[test]
fn current_room_rejects_unknown_membership_and_bad_local_evidence() {
    let mut f = Fixture::new();
    let mut missing = Roster::new(&f.control);
    assert!(matches!(
        Room::current(&f.control, &mut missing, f.local),
        Err(Error::MembershipUnavailable)
    ));
    let wrong = LocalSlot {
        member: MemberId(id(200)),
        ..f.local
    };
    assert!(matches!(
        Room::current(&f.control, &mut f.roster, wrong),
        Err(Error::LocalIdentity)
    ));
    let unrelated = Fixture::new();
    assert!(matches!(
        Room::current(&f.control, &mut f.roster, unrelated.local),
        Err(Error::StaleScope)
    ));
    f.command(1, Intent::Move(id(20)));
    assert!(matches!(
        Room::current(&f.control, &mut f.roster, f.local),
        Err(Error::PendingMove)
    ));
    let context = f.control.snapshot().context;
    f.control
        .update(
            context,
            4,
            ts6_session::control::Update::MoveConfirmed(id(1), id(20)),
        )
        .unwrap();
    assert!(matches!(
        Room::current(&f.control, &mut f.roster, f.local),
        Err(Error::MembershipUnavailable)
    ));
}

#[test]
fn deafen_blocks_handoff_and_undeafen_does_not_revive_old_packets() {
    let mut f = Fixture::new();
    let old = Room::current(&f.control, &mut f.roster, f.local)
        .unwrap()
        .scope();
    f.command(1, Intent::Deafen(true));
    assert!(matches!(
        Room::current(&f.control, &mut f.roster, f.local),
        Err(Error::Deafened)
    ));
    f.command(2, Intent::Deafen(false));
    let room = Room::current(&f.control, &mut f.roster, f.local).unwrap();
    assert_eq!(
        room.receive(
            packet(old, 200, &VOICE),
            |_| panic!("stale packet"),
            |_, _, _| panic!("unexpected handoff"),
        ),
        Err(Error::StaleScope)
    );
}

#[test]
fn capture_to_wire_keeps_the_pcm_age_token_and_ring_gates() {
    let mut f = Fixture::new();
    f.press(1);
    let (mut callback, mut sender) = f.registrations.take().unwrap();
    let token = callback.registration();
    let pcm = [30; crate::FRAME_SAMPLES];
    assert_eq!(callback.capture(&pcm, 0), 1);

    let room = Room::current(&f.control, &mut f.roster, f.local).unwrap();
    assert_eq!(
        room.transmit_next(
            &f.control,
            &mut sender,
            &CaptureClock::at(81),
            0,
            |_, _| panic!("expired PCM"),
            |_| panic!("unexpected send"),
        ),
        Ok(None)
    );
    assert_eq!(callback.capture(&pcm, 100), 1);
    assert_eq!(
        room.transmit_next(
            &f.control,
            &mut sender,
            &CaptureClock::at(120),
            0xabcd,
            |frame, output| {
                assert_eq!(frame, &pcm);
                assert_eq!(output.len(), MAX_OPUS_BYTES);
                output[..3].copy_from_slice(&[0x11, 0x22, 0x33]);
                Some(3)
            },
            |packet| {
                assert_eq!(packet, [0xab, 0xcd, 4, 0x11, 0x22, 0x33]);
                packet.len()
            },
        ),
        Ok(Some(6))
    );
    assert_eq!(
        room.transmit_end(&f.control, token, 0, |packet| {
            assert_eq!(packet, [0, 0, 4]);
            packet.len()
        }),
        Ok(Some(3))
    );
    assert_eq!(callback.capture(&pcm, 120), 1);

    f.command(2, Intent::Mute);
    f.press(3);
    let room = Room::current(&f.control, &mut f.roster, f.local).unwrap();
    assert_eq!(
        room.transmit_next(
            &f.control,
            &mut sender,
            &CaptureClock::at(140),
            1,
            |_, _| panic!("retired PCM"),
            |_| panic!("unexpected send"),
        ),
        Ok(None)
    );
    assert_eq!(
        room.transmit_end(&f.control, token, 1, |_| panic!("retired marker")),
        Ok(None)
    );
}

#[test]
fn token_only_end_is_suppressed_after_callback_closes() {
    let mut f = Fixture::new();
    f.press(1);
    let (input, sender) = f.registrations.take().unwrap();
    let token = input.registration();
    let room = Room::current(&f.control, &mut f.roster, f.local).unwrap();

    drop(input);
    assert!(sender.is_closed());
    assert!(f.control.snapshot().view.microphone_open);
    assert_eq!(
        room.transmit_end(&f.control, token, 0x1234, |_| {
            panic!("end marker after capture callback closure")
        }),
        Ok(None::<()>)
    );
}

#[test]
fn encoding_rechecks_capture_deadline_and_clock_regression_before_send() {
    for (start, finish, expected) in [(80, 81, None), (79, 80, Some(())), (80, 79, None)] {
        let mut f = Fixture::new();
        f.press(1);
        let (mut callback, mut sender) = f.registrations.take().unwrap();
        assert_eq!(callback.capture(&[30; crate::FRAME_SAMPLES], 0), 1);
        let room = Room::current(&f.control, &mut f.roster, f.local).unwrap();
        let clock = CaptureClock::at(start);
        let encoded = Cell::new(false);
        assert_eq!(
            room.transmit_next(
                &f.control,
                &mut sender,
                &clock,
                42,
                |_, output| {
                    encoded.set(true);
                    clock.0.set(finish);
                    output[0] = 0x11;
                    Some(1)
                },
                |packet| assert_eq!(packet, [0, 42, 4, 0x11]),
            ),
            Ok(expected)
        );
        assert!(encoded.get());
    }
}

#[test]
fn invalid_encoder_results_and_ring_closure_never_send() {
    let mut f = Fixture::new();
    f.press(1);
    let (mut callback, mut sender) = f.registrations.take().unwrap();
    let room = Room::current(&f.control, &mut f.roster, f.local).unwrap();
    let pcm = [30; crate::FRAME_SAMPLES];
    for (index, (result, error)) in [
        (None, Error::EncodeFailed),
        (Some(0), Error::EmptyAudio),
        (Some(MAX_OPUS_BYTES + 1), Error::Oversized),
        (Some(usize::MAX), Error::Oversized),
    ]
    .into_iter()
    .enumerate()
    {
        let at = index as u64 * crate::FRAME_MS;
        assert_eq!(callback.capture(&pcm, at), 1);
        assert_eq!(
            room.transmit_next(
                &f.control,
                &mut sender,
                &CaptureClock::at(at + crate::FRAME_MS),
                42,
                |_, _| result,
                |_| panic!("unexpected send"),
            ),
            Err(error)
        );
    }
    assert_eq!(callback.capture(&pcm, 80), 1);
    assert_eq!(
        room.transmit_next(
            &f.control,
            &mut sender,
            &CaptureClock::at(100),
            42,
            |_, output| {
                drop(callback);
                output[0] = 0x11;
                Some(1)
            },
            |_| panic!("closed ring"),
        ),
        Ok(None)
    );
}

#[test]
fn synthetic_decoder_hands_pcm_to_existing_mixer_by_stable_id() {
    use crate::{Mixer, PacketAdmission, SpeakerGain};
    let mut f = Fixture::new();
    let room = Room::current(&f.control, &mut f.roster, f.local).unwrap();
    let scope = room.scope();
    let mut mixer = Mixer::new(40);
    assert!(mixer.set_gain(id(200), SpeakerGain::UNITY));
    let pcm = [30; crate::FRAME_SAMPLES];
    room.receive(
        packet(scope, 200, &VOICE),
        |slot| Some(mapping(scope, slot, 200)),
        |member, _, speech| {
            assert!(matches!(speech, Speech::Audio(_)));
            // A stub decoder and the first local playout index.
            assert_eq!(
                mixer.push(member.0, 0, pcm, 0),
                Some(PacketAdmission::Queued)
            );
        },
    )
    .unwrap();
    let mut rendered = [0; crate::FRAME_SAMPLES];
    assert!(mixer.mix_due(40, &mut rendered));
    assert_eq!(rendered, pcm);
}
