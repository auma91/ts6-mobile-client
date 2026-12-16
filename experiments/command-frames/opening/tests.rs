use super::*;

const KEY: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
const NONCE: [u8; 16] = [
    16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31,
];
const COMMAND: &[u8] = b"initivexpand2 l=AQ==";

fn receiver(first_id: u16) -> OpeningReceiver {
    OpeningReceiver::new(first_id, KEY, NONCE)
}

fn with_acks(first_id: u16, first_ack_id: u16) -> OpeningWithAcks {
    OpeningWithAcks::new(first_id, first_ack_id, 0x5678, KEY, NONCE)
}

fn assert_positions(rx: &OpeningWithAcks, command: (u32, u16), ack: (u32, u16)) {
    let next = rx.completed_positions().expect("completed opening");
    let position = |p: Position| (p.generation, p.packet_id);
    assert_eq!(position(next.inbound_command), command);
    assert_eq!(position(next.outbound_ack), ack);
}

fn packet(id: u16, flags: u8, payload: &[u8]) -> Vec<u8> {
    let [hi, lo] = id.to_be_bytes();
    let header = [hi, lo, flags];
    let mut body = payload.to_vec();
    let tag = CommandCipher::new((&KEY).into())
        .encrypt_in_place_detached((&NONCE).into(), &header, &mut body)
        .unwrap();
    [tag.as_slice(), &header, &body].concat()
}

fn pending(rx: &mut OpeningReceiver, wire: &[u8]) {
    assert!(matches!(rx.receive(wire), Ok(OpeningEvent::Pending)));
}

fn replay(rx: &mut OpeningReceiver, wire: &[u8]) {
    assert!(matches!(rx.receive(wire), Ok(OpeningEvent::Retransmission)));
}

fn delivered(rx: &mut OpeningReceiver, wire: &[u8], expected: &[u8]) {
    let OpeningEvent::Complete(command) = rx.receive(wire).unwrap() else {
        panic!("missing opening command");
    };
    assert!(command.as_bytes() == expected);
}

fn terminal(mut rx: OpeningReceiver, wire: &[u8], expected: OpeningError) {
    assert_eq!(rx.receive(wire).err(), Some(expected));
    assert!(rx.accepted.is_empty());
    assert_eq!(
        rx.receive(&packet(0, 0x22, COMMAND)).err(),
        Some(OpeningError::Failed)
    );
    assert_eq!(rx.finish(), Err(OpeningError::Failed));
}

#[test]
fn independent_vectors_use_fixed_placeholders_even_across_rollover() {
    let single = b"\x65\x0a\xaa\x19\xef\xe2\x09\x65\x12\x34\x22\xe7\x7d\x0d\x68\xf0\x7f\x51\x80\xb0\xfd\xf4\x10\xd7\xfb\xd1\xa4\x25\xb8\xe4\x87";
    let first = b"\xd4\x16\xa8\x7f\xf5\x4e\xac\x52\xff\xff\x32\xe7\x7d\x0d\x68\xf0\x7f\x51\x80\xb0";
    let end =
        b"\xdd\x05\xc7\x70\x43\x79\xc3\x4f\x00\x00\x32\xef\x7d\x00\x2e\xb9\x65\x09\xb9\x91\xa1\xa7";
    let mut rx = receiver(0x1234);
    delivered(&mut rx, single, COMMAND);
    replay(&mut rx, single);
    assert_eq!(
        rx.receive(&packet(0x1235, 0x22, COMMAND)).err(),
        Some(OpeningError::Delivered)
    );
    rx.finish().unwrap();

    let mut rx = receiver(u16::MAX);
    pending(&mut rx, first);
    delivered(&mut rx, end, COMMAND);
    replay(&mut rx, first);
    replay(&mut rx, end);
    rx.finish().unwrap();
}

#[test]
fn wrong_placeholders_and_protected_frames_never_trigger_fallback() {
    let wire = packet(7, 0x22, COMMAND);
    for mut rx in [
        OpeningReceiver::new(7, NONCE, NONCE),
        OpeningReceiver::new(7, KEY, KEY),
    ] {
        assert_eq!(rx.receive(&wire).err(), Some(OpeningError::InvalidTag));
    }
    let pos = crate::Position {
        generation: 0,
        packet_id: 7,
    };
    let mut established = crate::CommandFrames::new(Zeroizing::new([3; 64]), 1, pos, pos);
    assert_eq!(
        established.receive(&wire).err(),
        Some(crate::FrameError::AuthenticationFailed)
    );
    let (cipher, nonce) = established.derive(crate::Direction::FromServer, pos);
    let header = [0, 7, 0x22];
    let mut body = COMMAND.to_vec();
    let tag = cipher
        .encrypt_in_place_detached((&*nonce).into(), &header, &mut body)
        .unwrap();
    let protected = [tag.as_slice(), &header, &body].concat();
    let mut rx = receiver(7);
    assert_eq!(rx.receive(&protected).err(), Some(OpeningError::InvalidTag));
    let mut ack_rx = with_acks(7, 9);
    assert_eq!(
        ack_rx.receive(&protected).err(),
        Some(OpeningError::InvalidTag)
    );
    assert!(ack_rx.acks.is_empty());
    delivered(&mut rx, &wire, COMMAND);
    assert!(established.receive(&protected).unwrap().unwrap().as_bytes() == COMMAND);
}

#[test]
fn gaps_tampering_and_exact_retries_never_skip_or_repeat_bytes() {
    let first = packet(30, 0x32, b"initivexpand2 l=");
    let middle = packet(31, 0x22, b"AQ");
    let end = packet(32, 0x32, b"==");
    let mut rx = receiver(30);
    assert_eq!(
        rx.receive(&middle).err(),
        Some(OpeningError::UnexpectedPacketId)
    );
    pending(&mut rx, &first);
    assert_eq!(
        rx.receive(&end).err(),
        Some(OpeningError::UnexpectedPacketId)
    );
    replay(&mut rx, &first);
    for i in 0..middle.len() {
        let mut changed = middle.clone();
        changed[i] ^= 0x10;
        let error = if (8..10).contains(&i) {
            OpeningError::UnexpectedPacketId
        } else {
            OpeningError::InvalidTag
        };
        assert_eq!(rx.receive(&changed).err(), Some(error));
    }
    // Correct ID now, but the tag was made for another ID.
    let mut relabeled = packet(32, 0x22, b"AQ");
    relabeled[9] = 31;
    assert_eq!(rx.receive(&relabeled).err(), Some(OpeningError::InvalidTag));
    pending(&mut rx, &middle);
    replay(&mut rx, &first);
    replay(&mut rx, &middle);
    delivered(&mut rx, &end, COMMAND);
    for wire in [&end, &first, &middle] {
        replay(&mut rx, wire);
    }
    rx.finish().unwrap();
}

#[test]
fn altered_retries_cannot_replace_a_prefix_even_with_a_valid_tag() {
    let first = packet(0, 0x32, COMMAND);
    let mut changed_tag = first.clone();
    changed_tag[0] ^= 1;
    for conflict in [
        changed_tag,
        packet(0, 0x22, COMMAND),
        packet(0, 0x32, b"init"),
    ] {
        let mut rx = receiver(0);
        pending(&mut rx, &first);
        terminal(rx, &conflict, OpeningError::ConflictingReplay);
    }
    let mut rx = receiver(0);
    delivered(&mut rx, &packet(0, 0x22, COMMAND), COMMAND);
    terminal(rx, &first, OpeningError::ConflictingReplay);
}

#[test]
fn only_pre_key_command_flags_are_supported_at_every_position() {
    for flag in 0..=u8::MAX {
        if !matches!(flag, 0x02 | 0x12 | 0x22 | 0x32) {
            terminal(
                receiver(0),
                &packet(0, flag, COMMAND),
                OpeningError::UnsupportedHeader,
            );
            let mut rx = receiver(0);
            pending(&mut rx, &packet(0, 0x32, b"init"));
            terminal(
                rx,
                &packet(1, flag, b"ivexpand2 l=AQ=="),
                OpeningError::UnsupportedHeader,
            );
        }
    }
}

#[test]
fn complete_datagram_must_have_payload_and_fit_500_bytes() {
    for len in (0..=11).chain([501, 1024]) {
        terminal(receiver(0), &vec![0; len], OpeningError::InvalidLength);
    }
    let mut rx = receiver(0);
    pending(&mut rx, &packet(0, 0x32, COMMAND));
    terminal(rx, &packet(1, 0x32, b""), OpeningError::InvalidLength);
    let mut command = COMMAND.to_vec();
    command.resize(489, b'A');
    delivered(&mut receiver(0), &packet(0, 0x22, &command), &command);
    command.push(b'A');
    terminal(
        receiver(0),
        &packet(0, 0x22, &command),
        OpeningError::InvalidLength,
    );
}

#[test]
fn byte_and_packet_limits_include_the_required_end_marker() {
    let mut command = COMMAND.to_vec();
    command.resize(16385, b'A');
    for (size, flag, tail) in [
        (489, 0x32, 247),
        (489, 0x32, 248),
        (1, 0x22, 1),
        (1, 0x32, 1),
    ] {
        let mut rx = receiver(0);
        for (i, body) in command[..33 * size].chunks(size).enumerate() {
            let wire = packet(i as u16, if i == 0 { 0x32 } else { 0x22 }, body);
            pending(&mut rx, &wire);
            replay(&mut rx, &wire);
        }
        let total = 33 * size + tail;
        let end = packet(33, flag, &command[33 * size..total]);
        if flag == 0x32 && total <= 16384 {
            delivered(&mut rx, &end, &command[..total]);
            rx.finish().unwrap();
        } else {
            terminal(rx, &end, OpeningError::LimitExceeded);
        }
    }
}

#[test]
fn only_a_complete_single_envelope_can_leave_the_receiver() {
    for bad in [
        &b"initivexpand2"[..],
        b"initivexpand2 ",
        b"initivexpand20 l=x",
        b" initivexpand2 l=x",
        b"Initivexpand2 l=x",
        b"initivexpand2  l=x",
        b"initivexpand2 l=x ",
        b"initivexpand2 flag",
        b"initivexpand2 =x",
        b"initivexpand2 l=x|a=b",
        b"initivexpand2 l=x\nnext a=b",
        b"initivexpand2 l=\0",
        b"initivexpand2 l=\xff",
        b"error id=0",
    ] {
        terminal(
            receiver(0),
            &packet(0, 0x22, bad),
            OpeningError::InvalidEnvelope,
        );
    }
    terminal(
        receiver(0),
        &packet(0, 0x32, b"wrong"),
        OpeningError::InvalidEnvelope,
    );
}

#[test]
fn ambiguous_continuations_never_complete_a_prefix() {
    for other in [COMMAND, b"error id=0", b"notifyclientleftview clid=1"] {
        let mut rx = receiver(0);
        pending(&mut rx, &packet(0, 0x32, COMMAND));
        terminal(rx, &packet(1, 0x32, other), OpeningError::InvalidEnvelope);
    }
    let mut rx = receiver(0);
    pending(&mut rx, &packet(0, 0x32, COMMAND));
    pending(&mut rx, &packet(1, 0x22, b"initiv"));
    terminal(
        rx,
        &packet(2, 0x32, b"expand2 l=x"),
        OpeningError::InvalidEnvelope,
    );
}

#[test]
fn lowercase_suffix_can_complete_only_a_fixed_width_beta() {
    for head in ["A".repeat(68), r"\/".repeat(68)] {
        let prefix = format!("initivexpand2 beta={head}");
        let rest = b"aaaa l=AQ== omega=Ag== proof=Aw==";
        let command = [prefix.as_bytes(), rest].concat();
        let mut rx = receiver(0);
        pending(&mut rx, &packet(0, 0x32, prefix.as_bytes()));
        delivered(&mut rx, &packet(1, 0x32, rest), &command);
        let mut rx = receiver(0);
        pending(&mut rx, &packet(0, 0x32, prefix.as_bytes()));
        pending(&mut rx, &packet(1, 0x22, &rest[..2]));
        delivered(&mut rx, &packet(2, 0x32, &rest[2..]), &command);
    }
    for (field, len) in [("beta", 67), ("beta", 72), ("omega", 68)] {
        let prefix = format!("initivexpand2 {field}={}", "A".repeat(len));
        let mut rx = receiver(0);
        pending(&mut rx, &packet(0, 0x32, prefix.as_bytes()));
        terminal(
            rx,
            &packet(1, 0x32, b"aaaa l=AQ=="),
            OpeningError::InvalidEnvelope,
        );
    }
}

#[test]
fn every_split_of_a_synthetic_handoff_preserves_the_exact_envelope() {
    let command = concat!(
        r"initivexpand2 proof=AQ== l=\/wA= omega=+/8= ",
        "beta=AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJygpKissLS4vMDEyMzQ1",
        " ext_1=a\\sb\\p☀"
    )
    .as_bytes();
    for i in 1..command.len() {
        let mut rx = receiver(0);
        pending(&mut rx, &packet(0, 0x32, &command[..i]));
        delivered(&mut rx, &packet(1, 0x32, &command[i..]), command);
    }
}

#[test]
fn end_of_input_requires_delivery_even_if_the_prefix_looks_complete() {
    assert_eq!(receiver(0).finish(), Err(OpeningError::Incomplete));
    let mut rx = receiver(0);
    pending(&mut rx, &packet(0, 0x32, COMMAND));
    pending(&mut rx, &packet(1, 0x22, b" beta=x"));
    assert_eq!(rx.finish(), Err(OpeningError::Incomplete));
}

#[test]
fn single_ack_matches_independent_vector_and_survives_loss() {
    let mut rx = with_acks(0x1234, 0xabcd);
    let wire = packet(0x1234, 0x22, COMMAND);
    let expected = b"\x3e\x5d\xb1\x20\xa8\x53\x5c\x79\xab\xcd\x56\x78\x06\x9c\x27";
    let (OpeningEvent::Complete(command), ack) = rx.receive(&wire).unwrap() else {
        panic!("missing opening command");
    };
    assert!(command.as_bytes() == COMMAND);
    assert_eq!(ack.as_bytes(), expected);
    assert_eq!(
        rx.receive(&packet(0x1235, 0x22, COMMAND)).err(),
        Some(OpeningError::Delivered)
    );
    let (event, ack) = rx.receive(&wire).unwrap();
    assert!(matches!(event, OpeningEvent::Retransmission));
    assert_eq!(ack.as_bytes(), expected);
    assert_eq!(rx.acks.len(), 1);
    assert_positions(&rx, (0, 0x1235), (0, 0xabce));
    rx.finish().unwrap();

    // Changing only the client ID changes the associated data and tag.
    let mut other = OpeningWithAcks::new(0x1234, 0xabcd, 0, KEY, NONCE);
    let (_, other_ack) = other.receive(&wire).unwrap();
    assert_eq!(&other_ack.as_bytes()[10..12], &[0, 0]);
    assert_ne!(&other_ack.as_bytes()[..TAG_LEN], &expected[..TAG_LEN]);
}

#[test]
fn final_fragment_can_roll_either_stream_into_the_next_generation() {
    for (first, ack, command_next, ack_next) in
        [(65534, 7, (1, 0), (0, 9)), (7, 65534, (0, 9), (1, 0))]
    {
        let mut rx = with_acks(first, ack);
        assert!(rx.completed_positions().is_none());
        let prefix = packet(first, 0x32, b"initivexpand2 l=");
        rx.receive(&prefix).unwrap();
        rx.receive(&prefix).unwrap();
        assert!(rx.completed_positions().is_none());
        rx.receive(&packet(first + 1, 0x32, b"AQ==")).unwrap();
        assert_positions(&rx, command_next, ack_next);
    }
}

#[test]
fn ack_and_command_ids_wrap_independently_without_advancing_on_errors_or_retries() {
    let mut rx = with_acks(65534, 65535);
    let first = packet(65534, 0x32, b"initivexpand2 l=");
    let middle = packet(65535, 0x22, b"AQ");
    let last = packet(0, 0x32, b"==");
    let first_ack = b"\x3b\x85\xc5\xdc\x23\xb8\x1e\xd8\xff\xff\x56\x78\x06\x71\xed";
    let middle_ack = b"\xc3\x91\x97\xcf\xe2\x28\xb9\x3f\x00\x00\x56\x78\x06\x71\xec";
    let last_ack = b"\x83\x68\x66\x51\xe2\x51\x20\x20\x00\x01\x56\x78\x06\x8e\x13";

    let (event, ack) = rx.receive(&first).unwrap();
    assert!(matches!(event, OpeningEvent::Pending));
    assert_eq!(ack.as_bytes(), first_ack);
    assert_eq!(
        rx.receive(&last).err(),
        Some(OpeningError::UnexpectedPacketId)
    );
    for index in [0, 11] {
        let mut changed = middle.clone();
        changed[index] ^= 1;
        assert_eq!(rx.receive(&changed).err(), Some(OpeningError::InvalidTag));
    }
    let (event, ack) = rx.receive(&first).unwrap();
    assert!(matches!(event, OpeningEvent::Retransmission));
    assert_eq!(ack.as_bytes(), first_ack);
    assert!(rx.completed_positions().is_none());
    let (event, ack) = rx.receive(&middle).unwrap();
    assert!(matches!(event, OpeningEvent::Pending));
    assert_eq!(ack.as_bytes(), middle_ack);
    let (OpeningEvent::Complete(command), ack) = rx.receive(&last).unwrap() else {
        panic!("missing opening command");
    };
    assert!(command.as_bytes() == COMMAND);
    assert_eq!(ack.as_bytes(), last_ack);
    assert_positions(&rx, (1, 1), (1, 2));
    for (wire, expected) in [
        (&last, last_ack),
        (&first, first_ack),
        (&middle, middle_ack),
    ] {
        let (event, ack) = rx.receive(wire).unwrap();
        assert!(matches!(event, OpeningEvent::Retransmission));
        assert_eq!(ack.as_bytes(), expected);
    }
    assert_eq!(rx.acks.len(), 3);
    assert_positions(&rx, (1, 1), (1, 2));
    rx.finish().unwrap();
}

#[test]
fn ack_cache_holds_one_entry_per_packet_through_the_limit() {
    for final_flag in [0x22, 0x32] {
        let mut rx = with_acks(0, 7);
        rx.receive(&packet(0, 0x32, COMMAND)).unwrap();
        for i in 1..MAX_PACKETS - 1 {
            let wire = packet(i as u16, 0x22, b"A");
            let (_, ack) = rx.receive(&wire).unwrap();
            let original = ack.as_bytes().to_vec();
            let (event, retry) = rx.receive(&wire).unwrap();
            assert!(matches!(event, OpeningEvent::Retransmission));
            assert_eq!(retry.as_bytes(), original);
            assert_eq!(rx.acks.len(), i + 1);
        }
        let last = packet((MAX_PACKETS - 1) as u16, final_flag, b"A");
        if final_flag == 0x22 {
            assert_eq!(rx.receive(&last).err(), Some(OpeningError::LimitExceeded));
            assert!(rx.acks.is_empty());
        } else {
            assert!(matches!(
                rx.receive(&last),
                Ok((OpeningEvent::Complete(_), _))
            ));
            assert_eq!(rx.acks.len(), MAX_PACKETS);
            rx.finish().unwrap();
        }
    }
}

#[test]
fn malformed_or_conflicting_input_closes_the_ack_path() {
    let first = packet(7, 0x32, b"initivexpand2 l=");
    for (wire, error) in [
        (packet(8, 0x32, b""), OpeningError::InvalidLength),
        (packet(8, 6, b"AQ=="), OpeningError::UnsupportedHeader),
        (packet(8, 0x32, b"AQ== flag"), OpeningError::InvalidEnvelope),
        (packet(8, 0x22, b"a|b"), OpeningError::InvalidEnvelope),
        (packet(8, 0x22, b"\xff"), OpeningError::InvalidEnvelope),
        (packet(8, 0x22, b"a  b="), OpeningError::InvalidEnvelope),
        (packet(8, 0x22, b"a B"), OpeningError::InvalidEnvelope),
        (packet(7, 0x32, COMMAND), OpeningError::ConflictingReplay),
    ] {
        let mut rx = with_acks(7, 20);
        rx.receive(&first).unwrap();
        assert_eq!(rx.receive(&wire).err(), Some(error));
        assert!(rx.acks.is_empty());
        assert!(rx.completed_positions().is_none());
        assert_eq!(rx.receive(&first).err(), Some(OpeningError::Failed));
        assert_eq!(rx.finish(), Err(OpeningError::Failed));
    }

    let mut rx = with_acks(7, 20);
    let single = packet(7, 0x22, COMMAND);
    rx.receive(&single).unwrap();
    let mut changed = single.clone();
    changed[0] ^= 1;
    assert_eq!(
        rx.receive(&changed).err(),
        Some(OpeningError::ConflictingReplay)
    );
    assert_eq!(rx.receive(&single).err(), Some(OpeningError::Failed));
    assert!(rx.completed_positions().is_none());
}

#[test]
fn only_a_partial_value_may_split_a_utf8_scalar() {
    let command = b"initivexpand2 l=\xe8\x88\xb9";
    for split in command.len() - 2..command.len() {
        let mut rx = with_acks(7, 20);
        let first = packet(7, 0x32, &command[..split]);
        let last = packet(8, 0x32, &command[split..]);
        assert!(matches!(rx.receive(&first), Ok((OpeningEvent::Pending, _))));
        assert!(matches!(
            rx.receive(&last),
            Ok((OpeningEvent::Complete(_), _))
        ));
    }
    for prefix in [&b"initivexpand2 \xe8"[..], b"initivexpand2 l=\n\xe8"] {
        let mut rx = with_acks(7, 20);
        assert_eq!(
            rx.receive(&packet(7, 0x32, prefix)).err(),
            Some(OpeningError::InvalidEnvelope)
        );
    }
}

#[test]
fn pre_key_base_commands_preserve_header_authentication_and_fragment_mode() {
    delivered(&mut receiver(0), &packet(0, 2, COMMAND), COMMAND);
    let mut rx = receiver(0);
    pending(&mut rx, &packet(0, 0x12, b"init"));
    delivered(&mut rx, &packet(1, 0x12, &COMMAND[4..]), COMMAND);
    let mut rx = receiver(0);
    pending(&mut rx, &packet(0, 0x12, b"init"));
    terminal(
        rx,
        &packet(1, 0x32, &COMMAND[4..]),
        OpeningError::UnsupportedHeader,
    );
    let mut changed = packet(0, 0x22, COMMAND);
    changed[10] = 2;
    let mut rx = receiver(0);
    assert_eq!(rx.receive(&changed).err(), Some(OpeningError::InvalidTag));
    delivered(&mut rx, &packet(0, 2, COMMAND), COMMAND);
}

#[test]
fn a_single_interior_empty_extension_survives_reassembly() {
    let input = b"initivexpand2 l=AQ== optional beta=x";
    let mut rx = receiver(0);
    pending(&mut rx, &packet(0, 0x12, &input[..18]));
    delivered(&mut rx, &packet(1, 0x12, &input[18..]), input);
    for bad in ["beta", "initivexpand2", "some other", "a|b"] {
        let text = format!("initivexpand2 l=AQ== {bad} omega=x");
        terminal(
            receiver(0),
            &packet(0, 2, text.as_bytes()),
            OpeningError::InvalidEnvelope,
        );
    }
}
