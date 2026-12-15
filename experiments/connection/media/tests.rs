use super::*;
use std::num::NonZeroU64;
use ts6_audio::{capture_source, CaptureRegistrations, FRAME_SAMPLES};
use ts6_session::{
    control::{Capability, Command, Context, Evidence, Intent, Permissions, Update, SCHEMA},
    ports::mock::{FakeClock, MockKey, MockTransport},
    roster::{DisplayName, Member, Stamp, TalkPower},
};

type Session = Control<MockTransport, CaptureSource, FakeClock>;

const IN: Position = Position {
    generation: 0x1020_3040,
    packet_id: 0x1234,
};
const OUT: Position = Position {
    generation: 0x0102_0304,
    packet_id: u16::MAX,
};
const ROOM: NonZeroU64 = id(10);
const LOCAL: NonZeroU16 = NonZeroU16::new(0x5678).unwrap();
const REMOTE: NonZeroU16 = NonZeroU16::new(0x4321).unwrap();
const SPEAKER: MemberId = MemberId(id(200));
const PCM: PcmFrame = [30; FRAME_SAMPLES];
const BURST: Burst = Burst {
    generation: id(42),
    first_sequence: 0xabcc,
};

// Existing synthetic directional vectors from the command framing lab.
const CLIENT: &str = "5151811c19d623abffff5678007e26ed031bd17eb0ec97aceef40644d2da6a172be9c03f";
const CLIENT_END: &str = "634bb3a634f10bce0000567800a06c0d";
const SERVER: &str = "d21834570d1023f7123400d9dc27c71c112a0a217d93f51f681537c1b5ba763c45b06ecb";
const SERVER_END: &str = "760d65aacdc63bb71235008a8560646d";

const fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn frames() -> VoiceFrames {
    VoiceFrames::new(std::array::from_fn(|i| i as u8).into(), LOCAL, IN, OUT)
}

fn member(id: MemberId) -> Member {
    Member {
        id,
        channel: ROOM,
        name: DisplayName::new("Synthetic member").unwrap(),
        talk_power: TalkPower::Unknown,
    }
}

struct Fixture {
    control: Session,
    roster: Roster,
    registrations: CaptureRegistrations,
}

impl Fixture {
    fn new() -> Self {
        let context = Context::new(id(1), id(2), id(3));
        let (source, registrations) = capture_source();
        let control = Control::ready(
            context,
            ROOM,
            &Self::key(context),
            MockTransport::default(),
            source,
            FakeClock::default(),
        )
        .unwrap();
        let mut fixture = Self {
            roster: Roster::new(&control),
            control,
            registrations,
        };
        fixture.observe();
        fixture
    }

    fn key(context: Context) -> MockKey {
        MockKey {
            server: context.server,
            identity: context.identity,
            locked: false,
        }
    }

    fn observe(&mut self) {
        let context = self.local().context;
        self.control
            .replace_tree(
                context,
                1,
                &[ts6_session::control::Room {
                    id: ROOM,
                    parent: None,
                    locked: false,
                    visible: None,
                }],
            )
            .unwrap();
        self.control
            .update(
                context,
                2,
                Update::Permissions(
                    ROOM,
                    Permissions {
                        talk: Capability::Available(Evidence::Synthetic),
                        ..Permissions::default()
                    },
                ),
            )
            .unwrap();
        self.control
            .update(context, 3, Update::MicPermission(true))
            .unwrap();
        self.replace_members(1);
    }

    fn replace_members(&mut self, sequence: u64) {
        let local = self.local().member;
        self.roster
            .replace(
                &self.control,
                Stamp {
                    cursor: self.control.snapshot().cursor(),
                    sequence: id(sequence),
                },
                local,
                &[member(local), member(SPEAKER), member(MemberId(id(300)))],
            )
            .unwrap();
    }

    fn local(&self) -> LocalSlot {
        LocalSlot {
            context: self.control.snapshot().context,
            slot: LOCAL,
            member: MemberId(id(100)),
        }
    }

    fn binding(&self) -> Binding {
        let epoch = self.local().context.epoch.get();
        Binding {
            session: 100 + epoch,
            epoch,
            peer: ([192, 0, 2, 1], 9987).into(),
        }
    }

    fn scope(&mut self) -> wire::Scope {
        let local = self.local();
        Room::current(&self.control, &mut self.roster, local)
            .unwrap()
            .scope()
    }

    fn press(&mut self) -> (ts6_audio::CaptureCallback, CaptureSender) {
        let state = self.control.snapshot();
        self.control
            .submit(Command {
                schema: SCHEMA,
                context: state.context,
                id: id(1),
                intent: Intent::Press(state.view.capture_generation),
            })
            .unwrap();
        self.registrations.take().unwrap()
    }

    fn reconnect(&mut self) {
        let old = self.local().context;
        self.control.update(old, 4, Update::Lost).unwrap();
        let candidate = Context::new(old.server, old.identity, id(old.epoch.get() + 1));
        self.control
            .reconnect(candidate, ROOM, &Self::key(candidate))
            .unwrap();
        self.roster = Roster::new(&self.control);
        self.observe();
    }
}

fn record<'a>(
    binding: Binding,
    datagram: &'a [u8],
    position: Position,
    scope: wire::Scope,
) -> PacketEvidence<'a> {
    PacketEvidence {
        binding,
        datagram,
        position,
        origin: PacketOrigin {
            scope,
            room: ROOM,
            sender: SPEAKER,
            slot: REMOTE,
        },
        burst: BURST,
    }
}

fn incoming<'a>(
    binding: Binding,
    datagram: &'a [u8],
    evidence: Option<PacketEvidence<'a>>,
) -> ReceivedVoice<'a> {
    ReceivedVoice {
        binding,
        source: binding.peer,
        datagram,
        evidence,
    }
}

fn mapping(scope: wire::Scope, slot: NonZeroU16) -> Option<MappedSpeaker> {
    assert_eq!(slot, REMOTE);
    Some(MappedSpeaker {
        scope,
        slot,
        member: SPEAKER,
    })
}

#[test]
fn construction_rejects_framing_assigned_to_a_different_local_slot() {
    let f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let crossed = VoiceFrames::new([0x5a; 64].into(), REMOTE, IN, OUT);
    assert_eq!(
        Media::new(binding, f.local(), &live, crossed).err(),
        Some(Error::LocalSlotMismatch)
    );
}

#[test]
fn real_capture_seals_audio_and_end_with_the_same_inner_and_parent_ids_at_wrap() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let mut media = Media::new(binding, f.local(), &live, frames()).unwrap();
    let (mut input, mut sender) = f.press();
    assert_eq!(input.capture(&PCM, 0), 1);
    let audio: Vec<_> = (0x80..=0x93).collect();
    assert_eq!(
        media.transmit_next(
            &f.control,
            &mut f.roster,
            &mut sender,
            &FakeClock::default(),
            |pcm, output| {
                assert_eq!(pcm, &PCM);
                output[..audio.len()].copy_from_slice(&audio);
                Some(audio.len())
            },
            |target, datagram| {
                assert!(target == binding);
                assert_eq!(datagram, bytes(CLIENT));
                Err::<(), _>("synthetic write failure")
            },
        ),
        Ok(Some(Err("synthetic write failure")))
    );
    assert_eq!(
        media.transmit_capture_end(&f.control, &mut f.roster, &sender, |target, datagram| {
            assert!(target == binding);
            assert_eq!(datagram, bytes(CLIENT_END));
        }),
        Ok(Some(()))
    );
}

#[test]
fn binding_withdrawn_by_the_encoder_cannot_reach_the_write() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let mut media = Media::new(binding, f.local(), &live, frames()).unwrap();
    let (mut input, mut sender) = f.press();
    assert_eq!(input.capture(&PCM, 0), 1);
    assert_eq!(
        media.transmit_next(
            &f.control,
            &mut f.roster,
            &mut sender,
            &FakeClock::default(),
            |_, output| {
                live.set(None);
                output[0] = 1;
                Some(1)
            },
            |_, _| panic!("withdrawn binding"),
        ),
        Err(Error::Inactive)
    );
    live.set(Some(binding));
    assert_eq!(
        media.transmit_capture_end(&f.control, &mut f.roster, &sender, |_, _| {
            panic!("retired binding")
        }),
        Err(Error::Inactive)
    );
}

#[test]
fn final_write_checks_ring_liveness_after_sealing() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let local = f.local();
    let mut media = Media::new(binding, local, &live, frames()).unwrap();
    let (input, sender) = f.press();
    let frames = media.live_frames(f.control.snapshot()).unwrap();
    let room = Room::current(&f.control, &mut f.roster, local).unwrap();
    let sealed = room.transmit_capture_end(&f.control, &sender, OUT.packet_id, |payload| {
        frames.seal(payload)
    });
    assert!(matches!(sealed, Ok(Some(Ok(_)))));
    drop(input);
    assert!(f.control.snapshot().view.microphone_open);
    assert_eq!(
        media.send_sealed(f.control.snapshot(), &sender, sealed, |_, _| {
            panic!("capture closed after sealing")
        }),
        Ok(None::<()>)
    );
}

#[test]
fn reconnect_retires_the_old_media_and_old_capture_even_after_a_fresh_press() {
    let mut f = Fixture::new();
    let live = Cell::new(Some(f.binding()));
    let mut old_media = Media::new(f.binding(), f.local(), &live, frames()).unwrap();
    let (mut old_input, mut old_sender) = f.press();
    assert_eq!(old_input.capture(&PCM, 0), 1);
    f.reconnect();
    let (_new_input, _new_sender) = f.press();
    // Even an outdated live sample cannot cover a retired Control context.
    assert_eq!(
        old_media.transmit_capture_end(&f.control, &mut f.roster, &old_sender, |_, _| {
            panic!("old connection")
        }),
        Err(Error::Inactive)
    );

    let binding = f.binding();
    live.set(Some(binding));
    let fresh_frames = VoiceFrames::new([0x5a; 64].into(), LOCAL, IN, OUT);
    let mut media = Media::new(binding, f.local(), &live, fresh_frames).unwrap();
    assert_eq!(
        media.transmit_next(
            &f.control,
            &mut f.roster,
            &mut old_sender,
            &FakeClock::default(),
            |_, _| panic!("old capture"),
            |_, _| panic!("old frame"),
        ),
        Ok(None::<()>)
    );
    assert_eq!(
        media.transmit_capture_end(&f.control, &mut f.roster, &old_sender, |_, _| {
            panic!("old marker")
        }),
        Ok(None::<()>)
    );
}

#[test]
fn receive_preserves_remote_sequence_speaker_and_original_burst() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let mut media = Media::new(binding, f.local(), &live, frames()).unwrap();
    let scope = f.scope();
    let server = bytes(SERVER);
    let end = bytes(SERVER_END);
    for (datagram, position, sequence) in [
        (&server, IN, 0xabcd),
        (
            &end,
            Position {
                packet_id: 0x1235,
                ..IN
            },
            0xabce,
        ),
    ] {
        let ingress = incoming(
            binding,
            datagram,
            Some(record(binding, datagram, position, scope)),
        );
        assert_eq!(
            media.receive(
                &f.control,
                &mut f.roster,
                ingress,
                |slot| mapping(scope, slot),
                |member, remote_sequence, speech, burst| {
                    assert_eq!(member, SPEAKER);
                    assert_eq!(remote_sequence, sequence);
                    assert_eq!(burst, BURST);
                    if sequence == 0xabcd {
                        let audio: Vec<_> = (0x80..=0x93).collect();
                        assert_eq!(speech, Speech::Audio(wire::OpusFrame::new(&audio).unwrap()));
                    } else {
                        assert_eq!(speech, Speech::End);
                    }
                },
            ),
            Ok(())
        );
    }
    assert_eq!(
        media.receive(
            &f.control,
            &mut f.roster,
            incoming(binding, &server, Some(record(binding, &server, IN, scope))),
            |_| panic!("replayed packet"),
            |_, _, _, _| panic!("replayed speech"),
        ),
        Err(Error::Framing(FrameError::UnexpectedPacketId))
    );
}

#[test]
fn receive_rejects_wrong_binding_wrong_source_and_plaintext_before_valid_voice() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let mut media = Media::new(binding, f.local(), &live, frames()).unwrap();
    let scope = f.scope();
    let server = bytes(SERVER);
    let mut plaintext = [0; 16];
    plaintext[8..].copy_from_slice(&[0x12, 0x34, 0, 0xab, 0xcd, 0x43, 0x21, 4]);
    let other = Binding {
        session: binding.session + 1,
        ..binding
    };
    for (ingress, error) in [
        (incoming(other, &server, None), Error::WrongSource),
        (
            ReceivedVoice {
                source: ([192, 0, 2, 2], 9987).into(),
                ..incoming(binding, &server, None)
            },
            Error::WrongSource,
        ),
        (
            incoming(
                binding,
                &plaintext,
                Some(record(binding, &plaintext, IN, scope)),
            ),
            Error::Framing(FrameError::AuthenticationFailed),
        ),
    ] {
        assert_eq!(
            media.receive(
                &f.control,
                &mut f.roster,
                ingress,
                |_| panic!("unverified input"),
                |_, _, _, _| panic!("unverified speech"),
            ),
            Err(error)
        );
    }
    assert_eq!(
        media.receive(
            &f.control,
            &mut f.roster,
            incoming(binding, &server, Some(record(binding, &server, IN, scope))),
            |slot| mapping(scope, slot),
            |_, _, _, _| (),
        ),
        Ok(())
    );
}

#[test]
fn receive_requires_exact_packet_evidence_and_a_matching_current_speaker() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let old_scope = f.scope();
    f.replace_members(2);
    let scope = f.scope();
    let server = bytes(SERVER);
    let end = bytes(SERVER_END);
    let record = || record(binding, &server, IN, scope);
    for (evidence, error) in [
        (None, Error::MissingEvidence),
        (
            Some(PacketEvidence {
                datagram: &end,
                ..record()
            }),
            Error::EvidenceMismatch,
        ),
        (
            Some(PacketEvidence {
                position: Position {
                    generation: IN.generation + 1,
                    ..IN
                },
                ..record()
            }),
            Error::EvidenceMismatch,
        ),
        (
            Some(PacketEvidence {
                origin: PacketOrigin {
                    scope: old_scope,
                    ..record().origin
                },
                ..record()
            }),
            Error::Room(wire::Error::StaleScope),
        ),
        (
            Some(PacketEvidence {
                origin: PacketOrigin {
                    room: id(99),
                    ..record().origin
                },
                ..record()
            }),
            Error::Room(wire::Error::PacketOriginMismatch),
        ),
        (
            Some(PacketEvidence {
                origin: PacketOrigin {
                    sender: MemberId(id(300)),
                    ..record().origin
                },
                ..record()
            }),
            Error::Room(wire::Error::UnmappedSpeaker),
        ),
    ] {
        let mut media = Media::new(binding, f.local(), &live, frames()).unwrap();
        assert_eq!(
            media.receive(
                &f.control,
                &mut f.roster,
                incoming(binding, &server, evidence),
                |slot| mapping(scope, slot),
                |_, _, _, _| panic!("unverified origin"),
            ),
            Err(error)
        );
    }
}

#[test]
fn withdrawal_during_slot_lookup_prevents_receive_handoff() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let mut media = Media::new(binding, f.local(), &live, frames()).unwrap();
    let scope = f.scope();
    let server = bytes(SERVER);
    assert_eq!(
        media.receive(
            &f.control,
            &mut f.roster,
            incoming(binding, &server, Some(record(binding, &server, IN, scope))),
            |slot| {
                live.set(None);
                mapping(scope, slot)
            },
            |_, _, _, _| panic!("withdrawn connection"),
        ),
        Err(Error::Inactive)
    );
}
