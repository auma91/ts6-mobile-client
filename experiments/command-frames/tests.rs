use super::*;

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
