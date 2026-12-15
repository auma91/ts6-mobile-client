#![cfg(feature = "native-audio")]

use std::{
    cell::Cell,
    future::Future,
    num::{NonZeroU16, NonZeroU64},
    pin::pin,
    task::{Context as TaskContext, Poll, Waker},
};
use ts6_audio::wire::{
    self,
    playout::{self, Burst, Decoder},
    LocalSlot, PacketKind, PacketOrigin, Scope,
};
use ts6_audio::{capture_source, CaptureRegistrations, FRAME_SAMPLES};
use ts6_audio::{CaptureSource, PcmFrame};
use ts6_bindings::{
    roster::{EnterViewBatch, EnterViewCommand, MemberId, Stamp},
    Command, Context, Error, Room, Session, Update, SCHEMA,
};
use ts6_session::{
    control::{Capability, Control, Evidence, Intent, Outcome, Permissions},
    ports::{
        mock::{FakeClock, MockKey, MockTransport},
        AudioSource, Clock,
    },
};

const LOCAL: &str =
    "clid=7 ctid=10 client_nickname=Local client_type=0 client_unique_identifier=local=";
const PEER: &str =
    "clid=8 ctid=10 client_nickname=Peer client_type=0 client_unique_identifier=peer=";
const REPLACEMENT: &str = "clid=8 ctid=10 client_nickname=Replacement client_type=0 client_unique_identifier=replacement=";

type Endpoint = Session<MockTransport, CaptureSource, FakeClock>;

fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

fn local_slot(session: &Endpoint, slot: u16) -> LocalSlot {
    LocalSlot {
        context: session.snapshot().context,
        slot: NonZeroU16::new(slot).unwrap(),
        member: MemberId(id(u64::from(slot))),
    }
}

fn keys(context: Context) -> MockKey {
    MockKey {
        server: context.server,
        identity: context.identity,
        locked: false,
    }
}

fn init_tree(session: &Endpoint) {
    session
        .replace_tree(
            session.snapshot().context,
            1,
            &[Room {
                id: id(10),
                parent: None,
                locked: false,
                visible: Some(2),
            }],
        )
        .unwrap();
}

fn endpoint() -> (Endpoint, CaptureRegistrations) {
    let candidate = Context::new(id(1), id(2), id(3));
    let (source, registrations) = capture_source();
    let session = Session::open(
        Control::ready(
            candidate,
            id(10),
            &keys(candidate),
            MockTransport::default(),
            source,
            FakeClock::default(),
        )
        .unwrap(),
    );
    init_tree(&session);
    (session, registrations)
}

fn observe(session: &Endpoint, sequence: u64, local: LocalSlot, peer: &str) -> Stamp {
    let stamp = Stamp {
        cursor: session.snapshot().cursor(),
        sequence: id(sequence),
    };
    session
        .replace_roster_from_enter_view(
            EnterViewBatch {
                stamp,
                local_slot: local.slot,
                local_member: local.member,
            },
            [EnterViewCommand {
                stamp,
                payload: format!("notifycliententerview {LOCAL}|{peer}").as_bytes(),
            }],
            |uid| match uid {
                "local=" => Some(MemberId(id(7))),
                "peer=" => Some(MemberId(id(8))),
                "replacement=" => Some(MemberId(id(9))),
                _ => None,
            },
        )
        .unwrap();
    stamp
}

fn submit(session: &Endpoint, request: u64, intent: Intent) {
    session
        .submit(Command {
            schema: SCHEMA,
            context: session.snapshot().context,
            id: id(request),
            intent,
        })
        .unwrap();
}

fn press(session: &Endpoint) {
    let context = session.snapshot().context;
    session
        .update(
            context,
            2,
            Update::Permissions(
                id(10),
                Permissions {
                    talk: Capability::Available(Evidence::Synthetic),
                    ..Permissions::default()
                },
            ),
        )
        .unwrap();
    session
        .update(context, 3, Update::MicPermission(true))
        .unwrap();
    submit(
        session,
        1,
        Intent::Press(session.snapshot().view.capture_generation),
    );
}

#[derive(Default)]
struct TestClock(Cell<u64>);

impl Clock for TestClock {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

struct StubDecoder;

impl Decoder for StubDecoder {
    fn reset(&mut self, _: MemberId) {}

    fn decode(
        &mut self,
        _: MemberId,
        opus: wire::OpusFrame<'_>,
        output: &mut PcmFrame,
    ) -> Option<usize> {
        let [sample] = opus.as_bytes() else {
            return None;
        };
        output.fill(i16::from(*sample));
        Some(FRAME_SAMPLES)
    }
}

fn origin(scope: Scope, member: u64) -> PacketOrigin {
    PacketOrigin {
        scope,
        room: id(10),
        sender: MemberId(id(member)),
        slot: NonZeroU16::new(8).unwrap(),
    }
}

fn burst(first_sequence: u16) -> Burst {
    Burst {
        generation: id(1),
        first_sequence,
    }
}

#[test]
fn pending_move_revokes_partial_playback_and_denial_allows_fresh_room_audio() {
    let (session, mut registrations) = endpoint();
    let local = local_slot(&session, 7);
    press(&session);
    let prior = observe(&session, 1, local, PEER);
    let stamp = observe(&session, 2, local, PEER);
    let old_scope = session.room_scope(local).unwrap();
    let (mut old_input, mut old_sender) = registrations.take().unwrap();
    assert_eq!(old_input.capture(&[24; FRAME_SAMPLES], 0), 1);

    let mut playout = session.room_playout(StubDecoder);
    let mut old_output = session
        .start_room_playback(&mut playout, local, stamp, id(1), 0)
        .unwrap();
    let queue = |worker: &mut _, scope, route, now_ms, sample| {
        session
            .receive_room_packet(
                worker,
                stamp,
                (
                    PacketKind::Voice,
                    &[0, 4, 0, 8, 4, sample],
                    Some(origin(scope, 8)),
                ),
                (id(route), burst(4)),
                now_ms,
            )
            .unwrap();
    };
    queue(&mut playout, old_scope, 1, 0, 24);
    assert!(session.play_room_due(&mut playout, 40).unwrap());
    assert!(matches!(
        session.start_room_playback(&mut playout, local, prior, id(2), 40),
        Err(Error::Denied)
    ));
    assert!(matches!(
        session.start_room_playback(&mut playout, local, stamp, id(1), 40),
        Err(Error::Stale)
    ));
    let mut samples = [0; 8];
    assert_eq!(old_output.render(&mut samples), 8);
    assert_eq!(samples, [24; 8]);

    submit(&session, 2, Intent::Move(id(20)));
    assert_eq!(old_output.render(&mut samples), 0);
    assert_eq!(samples, [0; 8]);
    let pending = session.snapshot().view;
    assert_eq!(pending.movement.unwrap().outcome, Outcome::Pending);
    assert_eq!(pending.channel, Some(id(10)));
    assert!(!pending.microphone_open);
    assert!(old_sender.is_closed());
    assert_eq!(old_input.capture(&[24; FRAME_SAMPLES], 40), 0);
    assert_eq!(session.room_scope(local), Err(wire::Error::PendingMove));
    assert_eq!(
        session.transmit_room_end((local, old_scope), &old_sender, 1, |_| panic!()),
        Err(wire::Error::PendingMove)
    );

    session
        .update(local.context, 4, Update::Ack(id(2), false))
        .unwrap();
    let denied = session.snapshot().view;
    assert_eq!(denied.movement.unwrap().outcome, Outcome::Denied);
    assert_eq!(denied.channel, Some(id(10)));
    assert!(!denied.microphone_open);
    submit(&session, 3, Intent::Press(denied.capture_generation));
    let fresh_scope = session.room_scope(local).unwrap();
    assert_eq!(
        session.transmit_room_end((local, fresh_scope), &old_sender, 1, |_| panic!()),
        Ok(None::<()>)
    );
    let clock = TestClock(Cell::new(40));
    assert_eq!(
        session.transmit_room_next(
            (local, fresh_scope),
            &mut old_sender,
            &clock,
            0,
            |_, _| panic!(),
            |_| panic!()
        ),
        Ok(None::<()>)
    );
    let (mut input, mut sender) = registrations.take().unwrap();
    assert_eq!(input.capture(&[48; FRAME_SAMPLES], 40), 1);
    assert_eq!(
        session.transmit_room_next(
            (local, fresh_scope),
            &mut sender,
            &clock,
            0,
            |pcm, opus| {
                assert_eq!(pcm, &[48; FRAME_SAMPLES]);
                opus[0] = 48;
                Some(1)
            },
            |payload| payload[3]
        ),
        Ok(Some(48))
    );

    let mut output = session
        .start_room_playback(&mut playout, local, stamp, id(2), 40)
        .unwrap();
    queue(&mut playout, fresh_scope, 2, 40, 48);
    assert!(session.play_room_due(&mut playout, 80).unwrap());
    assert_eq!(output.render(&mut samples), 8);
    assert_eq!(samples, [48; 8]);
    assert_eq!(old_output.render(&mut samples), 0);
    assert_eq!(samples, [0; 8]);
}

#[test]
fn muted_join_listens_to_gated_room_speech_from_another_session() {
    let (talker, mut registrations) = endpoint();
    let (listener, mut listener_registrations) = endpoint();
    let talker_local = local_slot(&talker, 8);
    let listener_local = local_slot(&listener, 7);
    observe(&talker, 1, talker_local, PEER);
    let stamp = observe(&listener, 1, listener_local, PEER);
    let listener_scope = listener.room_scope(listener_local).unwrap();
    let mut playout = listener.room_playout(StubDecoder);
    let wrong_local = LocalSlot {
        slot: talker_local.slot,
        ..listener_local
    };
    assert!(matches!(
        listener.start_room_playback(&mut playout, wrong_local, stamp, id(1), 0),
        Err(Error::Denied)
    ));
    let mut output = listener
        .start_room_playback(&mut playout, listener_local, stamp, id(1), 0)
        .unwrap();
    assert!(!listener.snapshot().view.microphone_open);
    assert!(listener_registrations.take().is_none());

    let muted_scope = talker.room_scope(talker_local).unwrap();
    press(&talker);
    let (mut input, mut sender) = registrations.take().unwrap();
    assert_eq!(input.capture(&[34; FRAME_SAMPLES], 0), 1);
    let clock = TestClock::default();
    assert_eq!(
        talker.transmit_room_next(
            (talker_local, muted_scope),
            &mut sender,
            &clock,
            0,
            |_, _| panic!(),
            |_| panic!()
        ),
        Err(wire::Error::StaleScope)
    );
    assert_eq!(
        listener.transmit_room_next(
            (listener_local, listener_scope),
            &mut sender,
            &clock,
            0,
            |_, _| panic!(),
            |_| panic!()
        ),
        Ok(None::<()>)
    );

    let retired_scope = talker.room_scope(talker_local).unwrap();
    let unchanged_cursor = talker.snapshot().cursor();
    observe(&talker, 2, talker_local, PEER);
    assert_eq!(talker.snapshot().cursor(), unchanged_cursor);
    assert_eq!(
        talker.transmit_room_next(
            (talker_local, retired_scope),
            &mut sender,
            &clock,
            0,
            |_, _| panic!(),
            |_| panic!()
        ),
        Err(wire::Error::StaleScope)
    );
    let talker_scope = talker.room_scope(talker_local).unwrap();
    assert_eq!(
        talker.transmit_room_end((talker_local, retired_scope), &sender, 0, |_| panic!()),
        Err(wire::Error::StaleScope)
    );
    let wrong_slot = LocalSlot {
        slot: listener_local.slot,
        ..talker_local
    };
    assert_eq!(
        talker.transmit_room_end((wrong_slot, talker_scope), &sender, 0, |_| panic!()),
        Err(wire::Error::StaleScope)
    );
    let client = talker
        .transmit_room_next(
            (talker_local, talker_scope),
            &mut sender,
            &clock,
            u16::MAX,
            |pcm, opus| {
                assert_eq!(pcm, &[34; FRAME_SAMPLES]);
                assert_eq!(opus.len(), wire::MAX_OPUS_BYTES);
                opus[0] = pcm[0] as u8;
                Some(1)
            },
            <[u8]>::to_vec,
        )
        .unwrap()
        .unwrap();
    assert_eq!(client, [0xff, 0xff, 4, 34]);
    let server = [client[0], client[1], 0, 8, client[2], client[3]];
    let proof = origin(listener_scope, 8);
    listener
        .receive_room_packet(
            &mut playout,
            stamp,
            (PacketKind::Voice, &server, Some(proof)),
            (id(1), burst(u16::MAX)),
            0,
        )
        .unwrap();
    assert!(listener.play_room_due(&mut playout, 40).unwrap());
    let mut pcm = [0; FRAME_SAMPLES];
    assert_eq!(output.render(&mut pcm), FRAME_SAMPLES);
    assert_eq!(pcm, [34; FRAME_SAMPLES]);
    assert_eq!(
        talker.transmit_room_end(
            (talker_local, talker_scope),
            &sender,
            0x1234,
            <[u8]>::to_vec
        ),
        Ok(Some(vec![0x12, 0x34, 4]))
    );

    assert_eq!(input.capture(&[35; FRAME_SAMPLES], 40), 1);
    submit(&talker, 2, Intent::Mute);
    let muted_again = talker.room_scope(talker_local).unwrap();
    assert_eq!(
        talker.transmit_room_next(
            (talker_local, muted_again),
            &mut sender,
            &clock,
            0,
            |_, _| panic!(),
            |_| panic!()
        ),
        Ok(None::<()>)
    );
}

#[test]
fn burst_end_requires_the_current_capture_registration() {
    let (other, mut other_registrations) = endpoint();
    press(&other);
    let (_other_input, other_sender) = other_registrations.take().unwrap();
    assert!(!other_sender.is_closed());

    for intent in [Intent::Mute, Intent::Release, Intent::Deafen(true)] {
        let (session, mut registrations) = endpoint();
        let local = local_slot(&session, 7);
        observe(&session, 1, local, PEER);
        press(&session);
        let scope = session.room_scope(local).unwrap();
        let (_input, sender) = registrations.take().unwrap();
        assert!(session.snapshot().view.microphone_open);
        assert_eq!(
            session.transmit_room_end((local, scope), &other_sender, 1, |_| panic!()),
            Ok(None::<()>)
        );

        submit(&session, 2, intent);
        assert!(sender.is_closed());
        let (scope, expected) = if intent == Intent::Deafen(true) {
            (scope, Err(wire::Error::Deafened))
        } else {
            (session.room_scope(local).unwrap(), Ok(None::<()>))
        };
        assert_eq!(
            session.transmit_room_end((local, scope), &sender, 1, |_| panic!()),
            expected
        );
    }
}

#[test]
fn reusing_a_capture_token_on_another_ring_cannot_send() {
    let (session, mut registrations) = endpoint();
    let local = local_slot(&session, 7);
    observe(&session, 1, local, PEER);
    press(&session);
    let scope = session.room_scope(local).unwrap();
    let (input, original_sender) = registrations.take().unwrap();
    let token = input.registration();
    drop(input);
    assert!(original_sender.is_closed());
    assert!(session.snapshot().view.microphone_open);

    let (mut replacement_source, mut replacement_registrations) = capture_source();
    replacement_source.start(token).unwrap();
    let (mut replacement_input, mut replacement_sender) = replacement_registrations.take().unwrap();
    assert!(!replacement_sender.is_closed());
    assert_eq!(replacement_input.capture(&[17; FRAME_SAMPLES], 0), 1);
    assert_eq!(replacement_input.capture(&[18; FRAME_SAMPLES], 20), 1);

    let end =
        session.transmit_room_end((local, scope), &replacement_sender, 0x1234, <[u8]>::to_vec);
    let mut encoded = false;
    let speech = session.transmit_room_next(
        (local, scope),
        &mut replacement_sender,
        &TestClock(Cell::new(20)),
        0x1235,
        |pcm, opus| {
            encoded = true;
            opus[0] = pcm[0] as u8;
            Some(1)
        },
        <[u8]>::to_vec,
    );
    let sample = session.transmit_next(&mut replacement_sender, 20, |pcm, _| pcm[0]);
    assert_eq!(
        (end, encoded, speech, sample),
        (Ok(None), false, Ok(None), None)
    );
}

#[test]
fn transmit_drops_aged_and_cancelled_capture_and_rejects_closed_owner() {
    let (session, mut registrations) = endpoint();
    let local = local_slot(&session, 7);
    observe(&session, 1, local, PEER);
    press(&session);
    let scope = session.room_scope(local).unwrap();
    let (mut input, mut sender) = registrations.take().unwrap();
    let clock = TestClock(Cell::new(81));
    assert_eq!(input.capture(&[1; FRAME_SAMPLES], 0), 1);
    assert_eq!(
        session.transmit_room_next(
            (local, scope),
            &mut sender,
            &clock,
            0,
            |_, _| panic!(),
            |_| panic!()
        ),
        Ok(None::<()>)
    );

    assert_eq!(input.capture(&[2; FRAME_SAMPLES], 81), 1);
    assert_eq!(
        session.transmit_room_next(
            (local, scope),
            &mut sender,
            &clock,
            0,
            |_, opus| {
                clock.0.set(162);
                opus[0] = 2;
                Some(1)
            },
            |_| panic!()
        ),
        Ok(None::<()>)
    );

    assert_eq!(input.capture(&[3; FRAME_SAMPLES], 162), 1);
    assert_eq!(
        session.transmit_room_next(
            (local, scope),
            &mut sender,
            &clock,
            0,
            |_, opus| {
                drop(input);
                opus[0] = 3;
                Some(1)
            },
            |_| panic!()
        ),
        Ok(None::<()>)
    );

    assert!(session.snapshot().view.microphone_open);
    assert!(sender.is_closed());
    assert_eq!(
        session.transmit_room_end((local, scope), &sender, 1, |_| panic!()),
        Ok(None::<()>)
    );

    assert!(matches!(
        pin!(session.close()).poll(&mut TaskContext::from_waker(Waker::noop())),
        Poll::Ready(_)
    ));
    assert_eq!(
        session.transmit_room_next(
            (local, scope),
            &mut sender,
            &clock,
            0,
            |_, _| panic!(),
            |_| panic!()
        ),
        Err(wire::Error::Roster(ts6_bindings::roster::Error::Closed))
    );
    assert_eq!(
        session.transmit_room_end((local, scope), &sender, 1, |_| panic!()),
        Err(wire::Error::Roster(ts6_bindings::roster::Error::Closed))
    );
}

#[test]
fn slot_reuse_and_reconnect_require_new_origin_stamp_and_route() {
    let (session, _) = endpoint();
    let local = local_slot(&session, 7);
    let stamp = observe(&session, 1, local, PEER);
    let old_origin = origin(session.room_scope(local).unwrap(), 8);
    let mut playout = session.room_playout(StubDecoder);
    let mut old = session
        .start_room_playback(&mut playout, local, stamp, id(1), 0)
        .unwrap();
    let bytes = [0, 4, 0, 8, 4, 12];
    let receive = |worker: &mut _, stamp, proof, route, now| {
        session.receive_room_packet(
            worker,
            stamp,
            (PacketKind::Voice, &bytes, proof),
            (id(route), burst(4)),
            now,
        )
    };
    assert_eq!(
        receive(&mut playout, stamp, None, 1, 0),
        Err(playout::Error::Wire(wire::Error::MissingPacketOrigin))
    );
    let wrong_slot = PacketOrigin {
        slot: NonZeroU16::new(9).unwrap(),
        ..old_origin
    };
    assert_eq!(
        receive(&mut playout, stamp, Some(wrong_slot), 1, 0),
        Err(playout::Error::Wire(wire::Error::PacketOriginMismatch))
    );
    receive(&mut playout, stamp, Some(old_origin), 1, 0).unwrap();
    assert!(session.play_room_due(&mut playout, 40).unwrap());
    let mut partial = [0; 8];
    assert_eq!(old.render(&mut partial), 8);
    assert_eq!(partial, [12; 8]);

    let replacement = observe(&session, 2, local, REPLACEMENT);
    assert!(session.sync_room_playback(&mut playout, 40).is_err());
    assert_eq!(old.render(&mut partial), 0);
    assert_eq!(partial, [0; 8]);
    let mut before_reconnect = session
        .start_room_playback(&mut playout, local, replacement, id(2), 40)
        .unwrap();
    let new_origin = origin(session.room_scope(local).unwrap(), 9);
    assert_eq!(
        receive(&mut playout, replacement, Some(old_origin), 2, 40),
        Err(playout::Error::Wire(wire::Error::StaleScope))
    );
    assert_eq!(
        receive(&mut playout, stamp, Some(new_origin), 2, 40),
        Err(playout::Error::Wire(wire::Error::UnmappedSpeaker))
    );
    let spoofed = PacketOrigin {
        sender: old_origin.sender,
        ..new_origin
    };
    assert_eq!(
        receive(&mut playout, replacement, Some(spoofed), 2, 40),
        Err(playout::Error::Wire(wire::Error::UnmappedSpeaker))
    );
    assert_eq!(
        receive(&mut playout, replacement, Some(new_origin), 1, 40),
        Err(playout::Error::StaleRoute)
    );
    receive(&mut playout, replacement, Some(new_origin), 2, 40).unwrap();
    assert!(session.play_room_due(&mut playout, 80).unwrap());

    session.update(local.context, 2, Update::Lost).unwrap();
    partial.fill(12);
    assert_eq!(before_reconnect.render(&mut partial), 0);
    assert_eq!(partial, [0; 8]);
    assert!(session.play_room_due(&mut playout, 80).is_err());
    let retry = Context::new(local.context.server, local.context.identity, id(4));
    session.reconnect(retry, id(10), &keys(retry)).unwrap();
    let local = local_slot(&session, 7);
    assert!(matches!(
        session.start_room_playback(&mut playout, local, replacement, id(3), 80),
        Err(Error::NotReady)
    ));
    init_tree(&session);
    let stamp = observe(&session, 1, local, REPLACEMENT);
    let mut output = session
        .start_room_playback(&mut playout, local, stamp, id(3), 80)
        .unwrap();
    assert_eq!(
        receive(&mut playout, stamp, Some(new_origin), 3, 80),
        Err(playout::Error::Wire(wire::Error::StaleScope))
    );
    let fresh_origin = origin(session.room_scope(local).unwrap(), 9);
    receive(&mut playout, stamp, Some(fresh_origin), 3, 80).unwrap();
    assert!(session.play_room_due(&mut playout, 120).unwrap());
    assert_eq!(output.render(&mut partial), 8);
    assert_eq!(partial, [12; 8]);
    submit(&session, 1, Intent::Deafen(true));
    assert_eq!(output.render(&mut partial), 0);
    assert_eq!(partial, [0; 8]);
    assert!(session.play_room_due(&mut playout, 120).is_err());
}
