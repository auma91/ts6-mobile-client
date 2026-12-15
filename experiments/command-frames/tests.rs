use super::*;

#[path = "ack_tests.rs"]
mod ack_tests;

const START: Position = Position {
    generation: 0x0102_0304,
    packet_id: 0x1234,
};
const CLIENT_ID: u16 = 0x5678;
// Independent synthetic EAX vectors. See README for inputs and construction.
const FIRST_IN: &str = "562a5c66b1439252123422de9aba7976b197b3dd9b26f12556ca6a57";
const FIRST_OUT: &str = "86cc1251cf6a86441234567822f3a34889482f7f7a83ba1f92066adc39c4";
const SECOND_IN: &str = "c727b2338cae24ff123522feec6df99bd4";
const SECOND_OUT: &str = "fa97c336fc46213c1235567822726f56650b8a";

fn bytes(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0);
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn iv() -> Zeroizing<[u8; 64]> {
    Zeroizing::new(std::array::from_fn(|i| i as u8))
}

fn session(pos: Position) -> CommandFrames {
    CommandFrames::new(iv(), CLIENT_ID, pos, pos)
}

fn check_open(frames: &mut CommandFrames, hex: &str, expected: &[u8]) {
    let plaintext = frames.open(&bytes(hex)).unwrap();
    assert!(plaintext.as_bytes() == expected);
}

fn check_seal(frames: &mut CommandFrames, plaintext: &[u8], hex: &str) {
    let datagram = frames.seal(plaintext).unwrap();
    assert!(datagram.as_bytes() == bytes(hex));
}

#[test]
fn matches_independent_vectors_and_keeps_directions_separate() {
    let mut frames = session(START);
    check_seal(&mut frames, b"synthetic command", FIRST_OUT);
    check_open(&mut frames, FIRST_IN, b"synthetic command");
    check_open(&mut frames, SECOND_IN, b"second");
    check_seal(&mut frames, b"second", SECOND_OUT);
}

#[test]
fn honors_distinct_initial_generations_and_ids() {
    let outbound = Position {
        generation: START.generation + 1,
        packet_id: 0,
    };
    let mut frames = CommandFrames::new(iv(), CLIENT_ID, START, outbound);
    check_open(&mut frames, FIRST_IN, b"synthetic command");
    check_seal(&mut frames, b"b", "5086783902be37da0000567822ec");
}

#[test]
fn binds_client_id_as_associated_data() {
    let mut frames = CommandFrames::new(iv(), 0x5679, START, START);
    check_seal(
        &mut frames,
        b"synthetic command",
        "2dd5453898e377711234567922f3a34889482f7f7a83ba1f92066adc39c4",
    );
}

#[test]
fn rejects_every_other_type_and_flag_combination() {
    let mut frames = session(START);
    let mut input = bytes(FIRST_IN);
    for flagged in 0..=u8::MAX {
        if flagged != 0x22 {
            input[10] = flagged;
            assert_eq!(
                frames.open(&input).err(),
                Some(FrameError::UnsupportedHeader)
            );
        }
    }
    check_open(&mut frames, FIRST_IN, b"synthetic command");
}

#[test]
fn rejects_each_changed_tag_or_ciphertext_bit_without_consuming_position() {
    let mut frames = session(START);
    let original = bytes(FIRST_IN);
    for i in (0..8).chain(11..original.len()) {
        for bit in 0..8 {
            let mut input = original.clone();
            input[i] ^= 1 << bit;
            assert_eq!(
                frames.open(&input).err(),
                Some(FrameError::AuthenticationFailed)
            );
        }
    }
    check_open(&mut frames, FIRST_IN, b"synthetic command");
}

#[test]
fn rejects_wrong_iv_generation_and_reflected_client_frame() {
    let mut wrong_iv = iv();
    wrong_iv[63] ^= 1;
    let mut wrong_key = CommandFrames::new(wrong_iv, CLIENT_ID, START, START);
    let mut wrong_generation = session(Position {
        generation: START.generation + 1,
        ..START
    });
    for frames in [&mut wrong_key, &mut wrong_generation] {
        assert_eq!(
            frames.open(&bytes(FIRST_IN)).err(),
            Some(FrameError::AuthenticationFailed)
        );
    }

    // Even if the first byte of the client ID looks like a server type byte.
    let mut frames = CommandFrames::new(iv(), 0x2200, START, START);
    let reflected = frames.seal(b"synthetic command").unwrap();
    assert_eq!(
        frames.open(reflected.as_bytes()).err(),
        Some(FrameError::AuthenticationFailed)
    );
    check_open(&mut frames, FIRST_IN, b"synthetic command");
}

#[test]
fn rejects_gaps_replay_and_relabeling() {
    let mut frames = session(START);
    let mut first = bytes(FIRST_IN);
    assert_eq!(
        frames.open(&bytes(SECOND_IN)).err(),
        Some(FrameError::UnexpectedPacketId)
    );
    check_open(&mut frames, FIRST_IN, b"synthetic command");
    assert_eq!(
        frames.open(&first).err(),
        Some(FrameError::UnexpectedPacketId)
    );
    first[9] += 1;
    assert_eq!(
        frames.open(&first).err(),
        Some(FrameError::AuthenticationFailed)
    );
    check_open(&mut frames, SECOND_IN, b"second");
}

#[test]
fn wraps_each_id_only_with_the_next_generation() {
    let mut frames = session(Position {
        packet_id: u16::MAX,
        ..START
    });
    check_open(&mut frames, "eabc80662990996fffff2286", b"a");
    // Correct ID zero, but from the generation before rollover.
    assert_eq!(
        frames.open(&bytes("b8673d10f61b916300002201")).err(),
        Some(FrameError::AuthenticationFailed)
    );
    check_open(&mut frames, "70ad11b6399859ea000022a8", b"b");
    check_seal(&mut frames, b"a", "a0caab87e6b823b5ffff56782268");
    check_seal(&mut frames, b"b", "5086783902be37da0000567822ec");
}

#[test]
fn final_position_succeeds_once_per_direction_and_then_stays_closed() {
    let mut frames = session(Position {
        generation: u32::MAX,
        packet_id: u16::MAX,
    });
    let last = "a52764f713584247ffff22b5";
    let mut invalid = bytes(last);
    invalid[0] ^= 1;
    assert_eq!(
        frames.open(&invalid).err(),
        Some(FrameError::AuthenticationFailed)
    );
    check_open(&mut frames, last, b"z");
    check_seal(&mut frames, b"z", "fc91272daf63f4b3ffff56782257");
    for _ in 0..2 {
        assert_eq!(frames.open(&bytes(last)).err(), Some(FrameError::Exhausted));
        assert_eq!(frames.seal(b"z").err(), Some(FrameError::Exhausted));
    }
}

#[test]
fn enforces_nonempty_payloads_and_total_wire_limit_before_use() {
    let mut frames = session(START);
    for len in (0..=11).chain([501, 1024]) {
        assert_eq!(
            frames.open(&vec![0; len]).err(),
            Some(FrameError::InvalidLength)
        );
    }
    for len in [0, 488, 500, 1024] {
        assert_eq!(
            frames.seal(&vec![0; len]).err(),
            Some(FrameError::InvalidLength)
        );
    }

    let sent = frames.seal(&[42; 487]).unwrap();
    assert_eq!(sent.as_bytes().len(), 500);
    assert!(
        Sha256::digest(sent.as_bytes()).as_slice()
            == bytes("25b03879b14ad8693fc6695896b41fb6867a17c5f43e8c94842028ade75a575f")
    );

    let (cipher, nonce) = frames.derive(Direction::FromServer, START);
    let header = [0x12, 0x34, 0x22];
    let mut payload = [42; 489];
    let tag = cipher
        .encrypt_in_place_detached((&*nonce).into(), &header, &mut payload)
        .unwrap();
    let received = [tag.as_slice(), &header, &payload].concat();
    assert_eq!(received.len(), 500);
    assert!(frames.open(&received).unwrap().as_bytes() == [42; 489]);
}

fn server_packet(pos: Position, flagged: u8, plaintext: &[u8]) -> Vec<u8> {
    let (cipher, nonce) = session(pos).derive(Direction::FromServer, pos);
    let [hi, lo] = pos.packet_id.to_be_bytes();
    let header = [hi, lo, flagged];
    let mut body = Zeroizing::new(plaintext.to_vec());
    let tag = cipher
        .encrypt_in_place_detached((&*nonce).into(), &header, &mut body)
        .unwrap();
    [tag.as_slice(), &header, &body].concat()
}

fn check_client_packet(packet: &Datagram, pos: Position, flagged: u8, expected: &[u8]) {
    let (tag, rest) = packet.as_bytes().split_first_chunk::<8>().unwrap();
    let (header, encrypted) = rest.split_at(5);
    let [hi, lo] = pos.packet_id.to_be_bytes();
    assert!(header == [hi, lo, 0x56, 0x78, flagged]);
    assert!(packet.as_bytes().len() <= 500);
    let (cipher, nonce) = session(pos).derive(Direction::FromClient, pos);
    let mut body = Zeroizing::new(encrypted.to_vec());
    cipher
        .decrypt_in_place_detached((&*nonce).into(), header, &mut body, tag.into())
        .unwrap();
    assert!(body.as_slice() == expected);
}

#[test]
fn both_directions_cross_rollover_in_one_4096_byte_command() {
    let position = |i: u16| Position {
        generation: 7 + u32::from(i >= 3),
        packet_id: 65533_u16.wrapping_add(i),
    };
    let mut frames = session(position(0));
    let command: Vec<_> = (0..4096).map(|i| (i % 251) as u8).collect();
    let sent = frames.seal_command(&command).unwrap();
    assert_eq!(sent.len(), 9);
    let chunks = command.chunks(487).zip(command.chunks(489));
    for (i, (packet, (outbound, inbound))) in sent.iter().zip(chunks).enumerate() {
        let pos = position(i as u16);
        let flagged = if i == 0 || i == 8 { 0x32 } else { 0x22 };
        check_client_packet(packet, pos, flagged, outbound);
        if i == 3 {
            let stale = server_packet(
                Position {
                    generation: 7,
                    packet_id: 0,
                },
                flagged,
                inbound,
            );
            assert_eq!(
                frames.receive(&stale).err(),
                Some(FrameError::AuthenticationFailed)
            );
        }
        let server = server_packet(pos, flagged, inbound);
        let result = frames.receive(&server).unwrap();
        if i < 8 {
            assert!(result.is_none());
        } else {
            assert!(result.unwrap().as_bytes() == command);
            assert_eq!(
                frames.receive(&server).err(),
                Some(FrameError::UnexpectedPacketId)
            );
        }
    }
    check_client_packet(&frames.seal(b"next").unwrap(), position(9), 0x22, b"next");
    let next = server_packet(position(9), 0x22, b"next");
    assert!(frames.open(&next).unwrap().as_bytes() == b"next");
    frames.finish().unwrap();
}

#[test]
fn single_packet_and_exact_multiple_have_no_extra_boundary() {
    for (len, flags) in [
        (487, &[0x22][..]),
        (488, &[0x32, 0x32]),
        (974, &[0x32, 0x32]),
    ] {
        let mut frames = session(START);
        let command = vec![17; len];
        let packets = frames.seal_command(&command).unwrap();
        assert_eq!(packets.len(), flags.len());
        let mut pos = START;
        for ((packet, &flag), chunk) in packets.iter().zip(flags).zip(command.chunks(487)) {
            check_client_packet(packet, pos, flag, chunk);
            pos = pos.successor().unwrap();
        }
    }
    let mut frames = session(START);
    let received = frames.receive(&bytes(FIRST_IN)).unwrap().unwrap();
    assert!(received.as_bytes() == b"synthetic command");
    check_open(&mut frames, SECOND_IN, b"second");
}

#[test]
fn missing_middle_requires_exact_retry_and_cannot_escape_through_open() {
    let mut frames = session(START);
    let second = START.successor().unwrap();
    let first = server_packet(START, 0x32, b"one");
    let middle = server_packet(second, 0x22, b"two");
    let last = server_packet(second.successor().unwrap(), 0x32, b"three");
    assert_eq!(
        frames.open(&first).err(),
        Some(FrameError::UnsupportedHeader)
    );
    assert!(frames.receive(&first).unwrap().is_none());
    for unexpected in [&first, &last] {
        assert_eq!(
            frames.receive(unexpected).err(),
            Some(FrameError::UnexpectedPacketId)
        );
    }
    assert_eq!(
        frames.open(&middle).err(),
        Some(FrameError::AssemblyPending)
    );
    for i in [0, 10, 11] {
        let mut forged = middle.clone();
        forged[i] ^= 0x10;
        assert_eq!(
            frames.receive(&forged).err(),
            Some(FrameError::AuthenticationFailed)
        );
    }
    let mut forged = middle.clone();
    forged[10] |= 0x40;
    assert_eq!(
        frames.receive(&forged).err(),
        Some(FrameError::UnsupportedHeader)
    );
    assert!(frames.receive(&middle).unwrap().is_none());
    assert_eq!(frames.open(&last).err(), Some(FrameError::AssemblyPending));
    assert_eq!(
        frames.receive(&middle).err(),
        Some(FrameError::UnexpectedPacketId)
    );
    assert!(frames.receive(&last).unwrap().unwrap().as_bytes() == b"onetwothree");
    frames.finish().unwrap();
}

#[test]
fn end_of_input_discards_unfinished_command() {
    let mut frames = session(START);
    let first = server_packet(START, 0x32, b"prefix");
    assert!(frames.receive(&first).unwrap().is_none());
    let last = server_packet(START.successor().unwrap(), 0x32, b"suffix");
    assert_eq!(
        frames.receive(&last[..11]).err(),
        Some(FrameError::InvalidLength)
    );
    assert_eq!(frames.finish(), Err(FrameError::IncompleteCommand));
}

fn assert_failed(mut frames: CommandFrames) {
    assert!(frames.pending.is_none());
    assert_eq!(
        frames.open(&bytes(FIRST_IN)).err(),
        Some(FrameError::SessionFailed)
    );
    assert_eq!(
        frames.receive(&bytes(FIRST_IN)).err(),
        Some(FrameError::SessionFailed)
    );
    assert_eq!(frames.seal(b"x").err(), Some(FrameError::SessionFailed));
    assert_eq!(
        frames.seal_command(&[1; 488]).err(),
        Some(FrameError::SessionFailed)
    );
    assert_eq!(frames.finish(), Err(FrameError::SessionFailed));
}

#[test]
fn authenticated_unsupported_or_empty_packets_close_both_directions() {
    let mut frames = session(START);
    let compressed = server_packet(START, 0x72, b"unsupported");
    assert_eq!(
        frames.open(&compressed).err(),
        Some(FrameError::SessionFailed)
    );
    assert_failed(frames);

    for (flag, payload) in [
        (0x62, &b"z"[..]),
        (0x72, b"z"),
        (0xa2, b"z"),
        (0x02, b"z"),
        (0x32, b""),
    ] {
        let mut frames = session(START);
        let first = server_packet(START, 0x32, b"prefix");
        assert!(frames.receive(&first).unwrap().is_none());
        let invalid = server_packet(START.successor().unwrap(), flag, payload);
        assert_eq!(
            frames.receive(&invalid).err(),
            Some(FrameError::SessionFailed)
        );
        assert_failed(frames);
    }
}

#[test]
fn oversize_and_insufficient_positions_do_not_consume_a_nonce() {
    let mut frames = session(START);
    for invalid in [&[][..], &vec![0; 65537]] {
        assert_eq!(
            frames.seal_command(invalid).err(),
            Some(FrameError::InvalidLength)
        );
    }
    check_seal(&mut frames, b"synthetic command", FIRST_OUT);

    let penultimate = Position {
        generation: u32::MAX,
        packet_id: 65534,
    };
    let last = penultimate.successor().unwrap();
    let mut frames = session(penultimate);
    assert_eq!(
        frames.seal_command(&[1; 975]).err(),
        Some(FrameError::Exhausted)
    );
    let pair = frames.seal_command(&[1; 488]).unwrap();
    check_client_packet(&pair[0], penultimate, 0x32, &[1; 487]);
    check_client_packet(&pair[1], last, 0x32, &[1]);
    assert_eq!(frames.seal(b"x").err(), Some(FrameError::Exhausted));

    let first = server_packet(penultimate, 0x32, b"a");
    let end = server_packet(last, 0x32, b"b");
    assert!(frames.receive(&first).unwrap().is_none());
    assert!(frames.receive(&end).unwrap().unwrap().as_bytes() == b"ab");
    assert_eq!(frames.receive(&end).err(), Some(FrameError::Exhausted));
    frames.finish().unwrap();

    for start in [penultimate, last] {
        let mut frames = session(start);
        let flag = if start.packet_id == 65534 {
            assert!(frames.receive(&first).unwrap().is_none());
            0x22
        } else {
            0x32
        };
        let unfinished = server_packet(last, flag, b"x");
        assert_eq!(
            frames.receive(&unfinished).err(),
            Some(FrameError::SessionFailed)
        );
        assert_failed(frames);
    }
}

#[test]
fn accepts_64_kib_but_closes_on_byte_or_fragment_overflow() {
    let command = vec![3; 65536];
    let mut frames = session(START);
    let packets = frames.seal_command(&command).unwrap();
    assert_eq!(packets.len(), 135);
    let mut pos = START;
    for (i, (packet, chunk)) in packets.iter().zip(command.chunks(487)).enumerate() {
        let flag = if i == 0 || i == 134 { 0x32 } else { 0x22 };
        check_client_packet(packet, pos, flag, chunk);
        pos = pos.successor().unwrap();
    }

    // After 134 full server packets, ten bytes and one fragment slot remain.
    for (size, flag, tail) in [(489, 0x32, 10), (489, 0x32, 11), (1, 0x22, 1)] {
        let mut frames = session(START);
        let mut pos = START;
        for i in 0..134 {
            let header = if i == 0 { 0x32 } else { 0x22 };
            let packet = server_packet(pos, header, &command[..size]);
            assert!(frames.receive(&packet).unwrap().is_none());
            pos = pos.successor().unwrap();
        }
        let end = server_packet(pos, flag, &command[..tail]);
        let result = frames.receive(&end);
        if tail == 10 {
            assert!(result.unwrap().unwrap().as_bytes() == command);
            frames.finish().unwrap();
        } else {
            assert_eq!(result.err(), Some(FrameError::SessionFailed));
            assert_failed(frames);
        }
    }
}
