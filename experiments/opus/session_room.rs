//! Exercise the native Session room API with in-process voice fixtures.
use super::{
    room_codec::{decode_frame, DecoderBank, LocalEncoder},
    signal, Channels, Decoder, PcmFrame, FRAME_MS, FRAME_SAMPLES, RATE,
};
use std::num::{NonZeroU16, NonZeroU64};
use ts6_audio::{
    capture_source,
    wire::{
        playout::{self, Burst},
        LocalSlot, PacketKind, PacketOrigin, Scope, MAX_SERVER_PAYLOAD_BYTES,
    },
    CaptureRegistrations, CaptureSource, PacketAdmission, JITTER_DELAY_MS,
};
use ts6_bindings::{
    roster::{EnterViewBatch, EnterViewCommand, MemberId, Stamp},
    Command, Context, Room, Session, Update, SCHEMA,
};
use ts6_session::{
    control::{Capability, Control, Evidence, Intent, Outcome, Permissions},
    ports::{
        mock::{FakeClock, MockKey, MockTransport},
        Clock,
    },
};

const ROOM: u64 = 10;
const LOBBY: u64 = 20;
const TALKER: u16 = 7;
const LISTENER: u16 = 8;

type NativeSession = Session<MockTransport, CaptureSource, FakeClock>;

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn member(slot: u16) -> MemberId {
    MemberId(id(u64::from(slot)))
}

fn session(identity: u16, initial_room: u64) -> (NativeSession, CaptureRegistrations) {
    let context = Context::new(id(1), id(u64::from(identity)), id(1));
    let keys = MockKey {
        server: context.server,
        identity: context.identity,
        locked: false,
    };
    let (audio, registrations) = capture_source();
    let session = Session::open(
        Control::ready(
            context,
            id(initial_room),
            &keys,
            MockTransport::default(),
            audio,
            FakeClock::default(),
        )
        .unwrap(),
    );
    session
        .replace_tree(
            session.snapshot().context,
            1,
            &[ROOM, LOBBY].map(|channel| Room {
                id: id(channel),
                parent: None,
                locked: false,
                visible: None,
            }),
        )
        .unwrap();
    (session, registrations)
}

fn submit(session: &NativeSession, intent: Intent) {
    session
        .submit(Command {
            context: session.snapshot().context,
            schema: SCHEMA,
            id: id(1),
            intent,
        })
        .unwrap();
}

fn bind_roster(session: &NativeSession, slot: u16, sequence: u64) -> (LocalSlot, Stamp, Scope) {
    let state = session.snapshot();
    let local = LocalSlot {
        context: state.context,
        slot: NonZeroU16::new(slot).unwrap(),
        member: member(slot),
    };
    let stamp = Stamp {
        cursor: state.cursor(),
        sequence: id(sequence),
    };
    let payload = concat!(
        "notifycliententerview clid=7 ctid=10 client_nickname=Talker client_type=0 client_unique_identifier=talker=",
        "|clid=8 ctid=10 client_nickname=Listener client_type=0 client_unique_identifier=listener="
    );
    session
        .replace_roster_from_enter_view(
            EnterViewBatch {
                stamp,
                local_slot: local.slot,
                local_member: local.member,
            },
            [EnterViewCommand {
                stamp,
                payload: payload.as_bytes(),
            }],
            |uid| match uid {
                "talker=" => Some(member(TALKER)),
                "listener=" => Some(member(LISTENER)),
                _ => None,
            },
        )
        .unwrap();
    (local, stamp, session.room_scope(local).unwrap())
}

#[derive(Clone, Copy)]
struct FixtureIngress {
    origin: PacketOrigin,
    stamp: Stamp,
    route: NonZeroU64,
    burst: Burst,
}

struct FixtureVoice {
    ingress: FixtureIngress,
    bytes: [u8; MAX_SERVER_PAYLOAD_BYTES],
    len: usize,
}

impl FixtureVoice {
    fn from_client(client: &[u8], ingress: FixtureIngress, sequence: u16) -> Self {
        // Model only the deframed server payload. The fixture supplies the
        // original parent labels independently of these bytes.
        let (header, opus) = client.split_first_chunk::<3>().unwrap();
        let [seq_hi, seq_lo] = sequence.to_be_bytes();
        assert_eq!(*header, [seq_hi, seq_lo, 4]);
        let mut bytes = [0; MAX_SERVER_PAYLOAD_BYTES];
        let len = 5 + opus.len();
        bytes[..2].copy_from_slice(&header[..2]);
        bytes[2..4].copy_from_slice(&ingress.origin.slot.get().to_be_bytes());
        bytes[4] = header[2];
        bytes[5..len].copy_from_slice(opus);
        Self {
            ingress,
            bytes,
            len,
        }
    }

    fn reference_pcm(&self) -> PcmFrame {
        let mut decoder = Decoder::new(RATE, Channels::Mono).unwrap();
        let mut pcm = [0; FRAME_SAMPLES];
        assert!(decode_frame(
            &mut decoder,
            &self.bytes[5..self.len],
            &mut pcm
        ));
        pcm
    }
}

#[test]
fn muted_join_plays_local_opus_and_roster_refresh_retires_stale_audio() {
    assert_eq!(audiopus::version(), "libopus 1.6.1");
    let (talker, mut capture) = session(TALKER, ROOM);
    let (listener, mut muted_capture) = session(LISTENER, LOBBY);
    let context = listener.snapshot().context;
    submit(&listener, Intent::Move(id(ROOM)));
    listener
        .update(context, 2, Update::Placement(id(ROOM)))
        .unwrap();
    listener
        .update(context, 3, Update::Ack(id(1), true))
        .unwrap();
    let joined = listener.snapshot().view;
    assert_eq!(joined.channel, Some(id(ROOM)));
    assert_eq!(joined.movement.unwrap().outcome, Outcome::Accepted);
    assert!(!joined.microphone_open);
    assert!(muted_capture.take().is_none());

    let context = talker.snapshot().context;
    talker
        .update(
            context,
            2,
            Update::Permissions(
                id(ROOM),
                Permissions {
                    talk: Capability::Available(Evidence::Synthetic),
                    ..Permissions::default()
                },
            ),
        )
        .unwrap();
    talker
        .update(context, 3, Update::MicPermission(true))
        .unwrap();
    submit(
        &talker,
        Intent::Press(talker.snapshot().view.capture_generation),
    );
    let (mut input, mut sender) = capture.take().unwrap();
    let (talker_local, _, talker_scope) = bind_roster(&talker, TALKER, 1);
    let (listener_local, stamp, listener_scope) = bind_roster(&listener, LISTENER, 1);
    assert_ne!(talker_local.context, listener_local.context);
    assert_ne!(talker_scope, listener_scope);

    let mut worker = listener.room_playout(DecoderBank::new().unwrap());
    let mut old_output = listener
        .start_room_playback(&mut worker, listener_local, stamp, id(1), 0)
        .unwrap();
    let ingress = FixtureIngress {
        origin: PacketOrigin {
            scope: listener_scope,
            room: id(ROOM),
            sender: talker_local.member,
            slot: talker_local.slot,
        },
        stamp,
        route: id(1),
        burst: Burst {
            generation: id(1),
            first_sequence: u16::MAX,
        },
    };

    let mut clock = FakeClock::default();
    let mut transmit = |encoder: &mut LocalEncoder, ingress, sequence, pcm: &PcmFrame, now_ms| {
        clock.advance(now_ms - clock.now_ms());
        assert_eq!(input.capture(pcm, now_ms - FRAME_MS), 1);
        talker
            .transmit_room_next(
                (talker_local, talker_scope),
                &mut sender,
                &clock,
                sequence,
                |pcm, output| encoder.encode(pcm, output),
                |client| FixtureVoice::from_client(client, ingress, sequence),
            )
            .unwrap()
            .unwrap()
    };
    let receive = |worker: &mut _, voice: &FixtureVoice, now_ms| {
        let FixtureIngress {
            origin,
            stamp,
            route,
            burst,
        } = voice.ingress;
        listener.receive_room_packet(
            worker,
            stamp,
            (PacketKind::Voice, &voice.bytes[..voice.len], Some(origin)),
            (route, burst),
            now_ms,
        )
    };

    let mut encoder = LocalEncoder::new().unwrap();
    let first = transmit(&mut encoder, ingress, u16::MAX, &signal(1), FRAME_MS);
    assert_eq!(
        receive(&mut worker, &first, FRAME_MS),
        Ok(PacketAdmission::Queued)
    );
    let queued = transmit(&mut encoder, ingress, 0, &signal(2), 2 * FRAME_MS);
    assert_eq!(
        receive(&mut worker, &queued, 2 * FRAME_MS),
        Ok(PacketAdmission::Queued)
    );
    let first_due = FRAME_MS + JITTER_DELAY_MS;
    assert!(listener.play_room_due(&mut worker, first_due).unwrap());
    let expected = first.reference_pcm();
    let mut partial = [0; FRAME_SAMPLES / 2];
    assert_eq!(old_output.render(&mut partial), partial.len());
    assert_eq!(partial[..], expected[..partial.len()]);
    assert!(expected[partial.len()..]
        .iter()
        .any(|sample| sample.unsigned_abs() > 100));

    // Retire the old route before replacing its authority. A callback may
    // run immediately after roster publication, before the next worker turn.
    worker.stop(first_due);
    let (listener_local, fresh_stamp, fresh_scope) = bind_roster(&listener, LISTENER, 2);
    partial.fill(1);
    assert_eq!(old_output.render(&mut partial), 0);
    assert_eq!(partial, [0; FRAME_SAMPLES / 2]);
    assert_ne!(fresh_scope, listener_scope);
    assert!(listener.sync_room_playback(&mut worker, first_due).is_err());

    let fresh_ingress = FixtureIngress {
        origin: PacketOrigin {
            scope: fresh_scope,
            ..ingress.origin
        },
        stamp: fresh_stamp,
        route: id(2),
        burst: Burst {
            generation: id(2),
            first_sequence: 1,
        },
    };
    let mut output = listener
        .start_room_playback(
            &mut worker,
            listener_local,
            fresh_stamp,
            fresh_ingress.route,
            first_due,
        )
        .unwrap();
    let next_tick = first_due + FRAME_MS;
    assert_eq!(
        receive(&mut worker, &queued, next_tick),
        Err(playout::Error::StaleRoute)
    );
    assert!(listener.play_room_due(&mut worker, next_tick).unwrap());
    let mut pcm = [1; FRAME_SAMPLES];
    assert_eq!(output.render(&mut pcm), FRAME_SAMPLES);
    assert_eq!(pcm, [0; FRAME_SAMPLES]);

    let mut encoder = LocalEncoder::new().unwrap();
    let fresh = transmit(&mut encoder, fresh_ingress, 1, &signal(77), next_tick);
    assert_eq!(
        receive(&mut worker, &fresh, next_tick),
        Ok(PacketAdmission::Queued)
    );
    assert!(listener
        .play_room_due(&mut worker, next_tick + JITTER_DELAY_MS)
        .unwrap());
    assert_eq!(output.render(&mut pcm), FRAME_SAMPLES);
    assert_eq!(pcm, fresh.reference_pcm());
    assert!(pcm.iter().any(|sample| sample.unsigned_abs() > 100));
    pcm.fill(1);
    assert_eq!(old_output.render(&mut pcm), 0);
    assert_eq!(pcm, [0; FRAME_SAMPLES]);
    assert!(!listener.snapshot().view.microphone_open);
}
