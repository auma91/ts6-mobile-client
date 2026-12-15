use super::*;

const fn pos(generation: u32, packet_id: u16) -> Position {
    Position {
        generation,
        packet_id,
    }
}

const IN: Position = pos(0x1020_3040, 0x1234);
const OUT: Position = pos(0x0102_0304, 65535);
const END: &[u8] = &[0xab, 0xce, 0x43, 0x21, 4];

fn iv() -> Zeroizing<[u8; 64]> {
    Zeroizing::new(std::array::from_fn(|i| i as u8))
}

fn frames(first: Position) -> VoiceFrames {
    VoiceFrames::new(iv(), NonZeroU16::new(0x5678).unwrap(), first, OUT)
}

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

// Independent offline JavaScript SHA-256, AES-CMAC and CTR calculation using
// the README construction, cross-checked against both first Command vectors.
// IV 00..3f, audio 80..93, client 5678, speaker 4321. All data synthetic.
const CLIENT: &str = "5151811c19d623abffff5678007e26ed031bd17eb0ec97aceef40644d2da6a172be9c03f";
const CLIENT_END: &str = "634bb3a634f10bce0000567800a06c0d";
const SERVER: &str = "d21834570d1023f7123400d9dc27c71c112a0a217d93f51f681537c1b5ba763c45b06ecb";
const SERVER_END: &str = "760d65aacdc63bb71235008a8560646d";
const WHISPER: &str = "e10d693db3d954c5123401cecc44fe47e6a7d3683a3a2ce631357da63140e4eb7645988d";

#[test]
fn matches_directional_vectors_and_preserves_remote_sequence() {
    let mut voice = frames(IN);
    let audio: Vec<_> = (0x80..=0x93).collect();
    let client = [&[0xff, 0xff, 4][..], &audio].concat();
    assert_eq!(voice.next_packet_id(), Ok(65535));
    assert!(voice.seal(&client).unwrap().as_bytes() == bytes(CLIENT));

    let server = voice.open(&bytes(SERVER)).unwrap();
    assert_eq!(server.position().generation, IN.generation);
    assert_eq!(server.position().packet_id, IN.packet_id);
    assert!(server.as_bytes() == [&[0xab, 0xcd, 0x43, 0x21, 4][..], &audio].concat());

    assert_eq!(voice.next_packet_id(), Ok(0));
    assert!(voice.seal(&[0, 0, 4]).unwrap().as_bytes() == bytes(CLIENT_END));
    assert!(voice.open(&bytes(SERVER_END)).unwrap().as_bytes() == END);
    assert_eq!(voice.next_packet_id(), Ok(1));
}

// Vary positions and malformed payloads beyond the fixed vectors above.
fn server(position: Position, payload: &[u8]) -> Vec<u8> {
    let [hi, lo] = position.packet_id.to_be_bytes();
    let header = [hi, lo, 0];
    let (cipher, nonce) = derive_packet(&iv(), Direction::FromServer, position, PacketKind::Voice);
    let mut body = Zeroizing::new(payload.to_vec());
    let tag = cipher
        .encrypt_in_place_detached((&*nonce).into(), &header, &mut body)
        .unwrap();
    [tag.as_slice(), &header, &body].concat()
}

#[test]
fn checks_client_length_codec_and_sequence_before_spending_a_position() {
    let mut voice = frames(OUT);
    for payload in [&[][..], &[255, 255], &[0; 488]] {
        assert_eq!(voice.seal(payload).err(), Some(FrameError::InvalidLength));
    }
    assert_eq!(
        voice.seal(&[255, 255, 5]).err(),
        Some(FrameError::UnsupportedHeader)
    );
    assert_eq!(
        voice.seal(&[255, 254, 4]).err(),
        Some(FrameError::UnexpectedPacketId)
    );
    let mut max = [0; 487];
    max[..3].copy_from_slice(&[255, 255, 4]);
    assert_eq!(voice.seal(&max).unwrap().as_bytes().len(), 500);
    assert_eq!(voice.next_packet_id(), Ok(0));
}

#[test]
fn enforces_server_bounds_codec_and_remote_slot() {
    let mut voice = frames(IN);
    for len in (0..16).chain([501]) {
        assert_eq!(
            voice.open(&vec![0; len]).err(),
            Some(FrameError::InvalidLength)
        );
    }
    let mut position = IN;
    for body in [[0, 0, 0, 0, 4], [0, 0, 0x56, 0x78, 4], [0, 0, 0, 1, 5]] {
        let packet = server(position, &body);
        assert_eq!(
            voice.open(&packet).err(),
            Some(FrameError::UnsupportedHeader)
        );
        assert_eq!(
            voice.open(&packet).err(),
            Some(FrameError::UnexpectedPacketId)
        );
        position = position.successor().unwrap();
    }
    let mut max = [0; 489];
    max[..5].copy_from_slice(END);
    assert!(voice.open(&server(position, &max)).unwrap().as_bytes() == max);
}

#[test]
fn authenticated_unsupported_payload_advances_a_sparse_window() {
    let first = pos(0, 0);
    let mut voice = frames(first);
    assert!(voice.open(&server(first, END)).is_ok());

    let unsupported = server(pos(0, 32767), &[0, 0, 0, 1, 5]);
    assert_eq!(
        voice.open(&unsupported).err(),
        Some(FrameError::UnsupportedHeader)
    );

    // A single lost packet puts the next valid ID past the old half-range limit.
    let opened = voice.open(&server(pos(0, 32769), END)).unwrap();
    assert_eq!(opened.position().packet_id, 32769);
    assert_eq!(opened.as_bytes(), END);
}

#[test]
fn rejects_flags_whisper_relabeling_and_plaintext() {
    let mut voice = frames(IN);
    let mut packet = bytes(SERVER);
    for flag in 1..=u8::MAX {
        packet[10] = flag;
        assert_eq!(
            voice.open(&packet).err(),
            Some(FrameError::UnsupportedHeader)
        );
    }
    let mut whisper = bytes(WHISPER);
    assert_eq!(
        voice.open(&whisper).err(),
        Some(FrameError::UnsupportedHeader)
    );
    whisper[10] = 0;
    assert_eq!(
        voice.open(&whisper).err(),
        Some(FrameError::AuthenticationFailed)
    );
    let mut fake = [&[0; 8][..], &[0x12, 0x34, 0x80], END].concat();
    assert_eq!(voice.open(&fake).err(), Some(FrameError::UnsupportedHeader));
    fake[10] = 0;
    assert_eq!(
        voice.open(&fake).err(),
        Some(FrameError::AuthenticationFailed)
    );
    assert!(voice.open(&bytes(SERVER)).is_ok());
}

#[test]
fn rejects_wrong_iv_generation_and_reflected_client_header() {
    let mut wrong = frames(IN);
    wrong.iv[63] ^= 1;
    for mut voice in [wrong, frames(pos(IN.generation + 1, IN.packet_id))] {
        assert_eq!(
            voice.open(&bytes(SERVER)).err(),
            Some(FrameError::AuthenticationFailed)
        );
    }
    // The high byte of this assigned ID looks like a legal server Voice type.
    let mut voice = VoiceFrames::new(iv(), NonZeroU16::new(1).unwrap(), OUT, OUT);
    let reflected = voice.seal(&[255, 255, 4]).unwrap();
    assert_eq!(
        voice.open(reflected.as_bytes()).err(),
        Some(FrameError::AuthenticationFailed)
    );
    assert!(voice.open(&server(OUT, END)).is_ok());
}

#[test]
fn tampering_cannot_advance_or_evict_across_wrap() {
    let mut voice = frames(OUT);
    let future = server(pos(OUT.generation + 1, 100), END);
    for i in 0..future.len() {
        let mut changed = future.clone();
        changed[i] ^= 1;
        assert!(voice.open(&changed).is_err());
    }
    assert_eq!(
        voice.open(&server(pos(OUT.generation, 100), END)).err(),
        Some(FrameError::AuthenticationFailed)
    );
    assert!(voice.open(&server(OUT, END)).is_ok());
    assert!(voice.open(&future).is_ok());
}

#[test]
fn reorders_across_zero_once_and_never_opens_before_the_initial_floor() {
    let first = pos(7, 65533);
    let mut voice = frames(first);
    for p in [pos(8, 1), pos(7, 65535), first, pos(8, 0)] {
        let packet = server(p, END);
        let mut forged = packet.clone();
        forged[0] ^= 1;
        assert_eq!(
            voice.open(&forged).err(),
            Some(FrameError::AuthenticationFailed)
        );
        let opened = voice.open(&packet).unwrap();
        assert_eq!(opened.position().generation, p.generation);
        assert_eq!(opened.position().packet_id, p.packet_id);
        assert_eq!(
            voice.open(&packet).err(),
            Some(FrameError::UnexpectedPacketId)
        );
    }
    for p in [pos(7, 65532), first, pos(8, 1)] {
        assert_eq!(
            voice.open(&server(p, END)).err(),
            Some(FrameError::UnexpectedPacketId)
        );
    }
}

#[test]
fn bounds_loss_and_late_arrivals_without_reopening_old_ids() {
    let mut voice = frames(pos(0, 0));
    let packet = |id| server(pos(0, id), END);
    assert!(voice.open(&packet(0)).is_ok());
    assert_eq!(
        voice.open(&packet(32768)).err(),
        Some(FrameError::UnexpectedPacketId)
    );
    assert!(voice.open(&packet(32767)).is_ok());
    assert!(voice.open(&packet(32767 - 63)).is_ok());
    for id in [32767 - 63, 32767 - 64, 0] {
        assert_eq!(
            voice.open(&packet(id)).err(),
            Some(FrameError::UnexpectedPacketId)
        );
    }
    assert!(voice.open(&packet(65534)).is_ok());
    assert_eq!(
        voice.open(&packet(0)).err(),
        Some(FrameError::AuthenticationFailed)
    );
    assert!(voice.open(&server(pos(1, 0), END)).is_ok());
}

#[test]
fn never_wraps_generation_or_reuses_the_last_send() {
    let last = pos(u32::MAX, 65535);
    let previous = pos(u32::MAX, 65534);
    let mut voice = VoiceFrames::new(iv(), NonZeroU16::new(7).unwrap(), previous, last);
    assert!(voice.open(&server(last, END)).is_ok());
    assert_eq!(
        voice.open(&server(pos(0, 0), END)).err(),
        Some(FrameError::Exhausted)
    );
    assert!(voice.open(&server(previous, END)).is_ok());
    assert!(voice.open(&server(last, END)).is_err());
    assert!(voice.seal(&[255, 255, 4]).is_ok());
    assert_eq!(voice.next_packet_id(), Err(FrameError::Exhausted));
    assert_eq!(voice.seal(&[0, 0, 4]).err(), Some(FrameError::Exhausted));
}
