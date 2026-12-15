use super::*;

const KEY: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
const NONCE: [u8; 16] = [
    16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31,
];
const COMMAND: &[u8] = b"initivexpand2 l=AQ==";

fn receiver(first_id: u16) -> OpeningReceiver {
    OpeningReceiver::new(first_id, KEY, NONCE)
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
fn only_two_flag_bytes_are_supported_at_every_position() {
    for flag in 0..=u8::MAX {
        if !matches!(flag, 0x22 | 0x32) {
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
