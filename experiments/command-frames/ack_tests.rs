use super::*;
use crate::acks::{AckEvent, BatchError, CommandEvent, CommandsWithAcks};

const LAST: Position = position(u32::MAX, u16::MAX);

const fn position(generation: u32, packet_id: u16) -> Position {
    Position {
        generation,
        packet_id,
    }
}

fn owner(in_ack: Position, out_ack: Position) -> CommandsWithAcks {
    CommandsWithAcks::new(iv(), CLIENT_ID, START, START, in_ack, out_ack)
}

// Build synthetic wire images without the lab's packet derivation or header encoder.
fn ack(pos: Position, command_id: u16, from_client: bool) -> Vec<u8> {
    let mut input = [0; 70];
    input[0] = if from_client { 0x31 } else { 0x30 };
    input[1] = 6;
    input[2..6].copy_from_slice(&pos.generation.to_be_bytes());
    input[6..].copy_from_slice(iv().as_slice());
    let mut digest = Sha256::digest(input);
    let [hi, lo] = pos.packet_id.to_be_bytes();
    digest[0] ^= hi;
    digest[1] ^= lo;
    let cipher = CommandCipher::new_from_slice(&digest[..16]).unwrap();
    let header = if from_client {
        vec![hi, lo, 0x56, 0x78, 6]
    } else {
        vec![hi, lo, 6]
    };
    let mut body = command_id.to_be_bytes();
    let tag = cipher
        .encrypt_in_place_detached(digest[16..].into(), &header, &mut body)
        .unwrap();
    [tag.as_slice(), &header, &body].concat()
}

fn server_ack(pos: Position, command_id: u16) -> Vec<u8> {
    ack(pos, command_id, false)
}

#[test]
fn each_fragment_gets_one_exact_ack_across_independent_rollovers() {
    let commands = [position(7, 65534), position(7, 65535), position(8, 0)];
    let acks = [position(19, 65535), position(20, 0), position(20, 1)];
    let mut frames = CommandsWithAcks::new(iv(), CLIENT_ID, commands[0], START, START, acks[0]);
    let packets = [
        server_packet(commands[0], 0x32, b"one"),
        server_packet(commands[1], 0x22, b"two"),
        server_packet(commands[2], 0x32, b"three"),
    ];
    for i in 0..3 {
        if i == 1 {
            assert_eq!(
                frames.receive(&packets[2]).err(),
                Some(FrameError::UnexpectedPacketId)
            );
        }
        if i == 2 {
            let stale = server_packet(position(7, 0), 0x32, b"three");
            assert_eq!(
                frames.receive(&stale).err(),
                Some(FrameError::AuthenticationFailed)
            );
        }
        for offset in [0, 8, 10, 11] {
            let mut changed = packets[i].clone();
            changed[offset] ^= 1;
            assert!(frames.receive(&changed).is_err());
        }
        let (event, response) = frames.receive(&packets[i]).unwrap();
        assert!(response.as_bytes() == ack(acks[i], commands[i].packet_id, true));
        match event {
            CommandEvent::Pending if i < 2 => {}
            CommandEvent::Complete(body) if i == 2 => assert!(body.as_bytes() == b"onetwothree"),
            _ => panic!("unexpected delivery"),
        }
        for j in 0..=i {
            let mut changed = packets[j].clone();
            changed[0] ^= 1;
            assert!(frames.receive(&changed).is_err());
            let (event, response) = frames.receive(&packets[j]).unwrap();
            assert!(matches!(event, CommandEvent::Retransmission));
            assert!(response.as_bytes() == ack(acks[j], commands[j].packet_id, true));
        }
    }
    let next = server_packet(position(8, 1), 0x22, b"next");
    let (event, response) = frames.receive(&next).unwrap();
    assert!(matches!(event, CommandEvent::Complete(_)));
    assert!(response.as_bytes() == ack(position(20, 2), 1, true));
    frames.finish().unwrap();
}

#[test]
fn cache_evicts_oldest_even_if_retried() {
    let mut frames = owner(START, START);
    let first = bytes(FIRST_IN);
    let original = frames.receive(&first).unwrap().1.as_bytes().to_vec();
    let mut pos = START;
    for _ in 1..135 {
        pos = pos.successor().unwrap();
        frames.receive(&server_packet(pos, 0x22, b"x")).unwrap();
    }
    assert!(frames.receive(&first).unwrap().1.as_bytes() == original);
    let next = server_packet(pos.successor().unwrap(), 0x22, b"last");
    frames.receive(&next).unwrap();
    assert_eq!(
        frames.receive(&first).err(),
        Some(FrameError::UnexpectedPacketId)
    );
    assert!(matches!(
        frames.receive(&next).unwrap().0,
        CommandEvent::Retransmission
    ));
}

#[test]
fn only_matching_fragments_retire_and_retries_stay_in_wire_order() {
    let start = position(41, 65534);
    let first_ack = position(9, 65535);
    let mut frames = CommandsWithAcks::new(iv(), CLIENT_ID, START, start, first_ack, START);
    let sent = frames.seal_command(&[7; 975]).unwrap();
    assert_eq!(sent.len(), 3);
    check_client_packet(&sent[0], start, 0x32, &[7; 487]);
    check_client_packet(&sent[1], position(41, 65535), 0x22, &[7; 487]);
    check_client_packet(&sent[2], position(42, 0), 0x32, &[7]);
    let original: Vec<_> = sent.iter().map(|p| p.as_bytes().to_vec()).collect();
    let middle = server_ack(first_ack, 65535);
    let last = server_ack(position(10, 0), 0);
    assert_eq!(
        frames.receive_ack(&last),
        Err(FrameError::UnexpectedPacketId)
    );
    assert_eq!(frames.pending().len(), 3);
    assert_eq!(frames.receive_ack(&middle), Ok(AckEvent::Matched(65535)));
    assert_eq!(
        frames.receive_ack(&middle),
        Err(FrameError::UnexpectedPacketId)
    );
    // Header and target both look current, but this ACK belongs to the old generation.
    let stale = server_ack(position(9, 0), 0);
    assert_eq!(
        frames.receive_ack(&stale),
        Err(FrameError::AuthenticationFailed)
    );
    assert_eq!(
        frames.seal_command(b"blocked").err(),
        Some(BatchError::AcksPending)
    );
    assert_eq!(frames.pending().len(), 2);
    assert!(frames.pending()[0].as_bytes() == original[0]);
    assert!(frames.pending()[1].as_bytes() == original[2]);
    assert_eq!(frames.receive_ack(&last), Ok(AckEvent::Matched(0)));
    let repeat = server_ack(position(10, 1), 0);
    assert_eq!(frames.receive_ack(&repeat), Ok(AckEvent::Unmatched));
    assert_eq!(frames.pending().len(), 1);
    assert!(frames.pending()[0].as_bytes() == original[0]);
    let first = server_ack(position(10, 2), 65534);
    assert_eq!(frames.receive_ack(&first), Ok(AckEvent::Matched(65534)));
    assert!(frames.pending().is_empty());
    let next = frames.seal_command(b"next").unwrap();
    check_client_packet(&next[0], position(42, 1), 0x22, b"next");
    assert_eq!(frames.finish(), Err(BatchError::AcksPending));
}

#[test]
fn maximum_batch_blocks_replacement_until_the_final_match() {
    let mut frames = owner(START, START);
    assert_eq!(
        frames.seal_command(&[0; 65537]).err(),
        Some(BatchError::Frame(FrameError::InvalidLength))
    );
    let packets = frames.seal_command(&[7; 65536]).unwrap();
    assert_eq!(packets.len(), 135);
    let first = packets[0].as_bytes().to_vec();
    let mut pos = START;
    for i in (0..135).rev() {
        assert_eq!(
            frames.seal_command(b"x").err(),
            Some(BatchError::AcksPending)
        );
        assert!(frames.pending()[0].as_bytes() == first);
        let target = START.packet_id + i;
        let packet = server_ack(pos, target);
        assert_eq!(frames.receive_ack(&packet), Ok(AckEvent::Matched(target)));
        pos = pos.successor().unwrap();
    }
    assert!(frames.pending().is_empty());
    frames.finish().unwrap();
}

#[test]
fn public_opening_material_cannot_ack_or_deliver_established_packets() {
    let mut frames = owner(START, START);
    frames.seal_command(b"synthetic command").unwrap();
    // Same synthetic opening vector, key and nonce as opening/tests.rs.
    let opening = bytes("650aaa19efe20965123422e77d0d68f07f5180b0fdf410d7fbd1a425b8e487");
    assert_eq!(
        frames.receive(&opening).err(),
        Some(FrameError::AuthenticationFailed)
    );
    let key: [u8; 16] = std::array::from_fn(|i| i as u8);
    let nonce: [u8; 16] = std::array::from_fn(|i| i as u8 + 16);
    let header = [0x12, 0x34, 6];
    let mut body = START.packet_id.to_be_bytes();
    let tag = CommandCipher::new((&key).into())
        .encrypt_in_place_detached((&nonce).into(), &header, &mut body)
        .unwrap();
    let dummy = [tag.as_slice(), &header, &body].concat();
    assert_eq!(
        frames.receive_ack(&dummy),
        Err(FrameError::AuthenticationFailed)
    );
    assert!(frames.pending()[0].as_bytes() == bytes(FIRST_OUT));
    let (_, response) = frames.receive(&bytes(FIRST_IN)).unwrap();
    assert!(response.as_bytes() == ack(START, START.packet_id, true));
    let valid = server_ack(START, START.packet_id);
    assert_eq!(
        frames.receive_ack(&valid),
        Ok(AckEvent::Matched(START.packet_id))
    );
    frames.finish().unwrap();
}

#[test]
fn unmatched_ack_cannot_be_saved_for_a_future_send() {
    let mut frames = owner(START, START);
    let early = server_ack(START, START.packet_id);
    assert_eq!(frames.receive_ack(&early), Ok(AckEvent::Unmatched));
    frames.seal_command(b"synthetic command").unwrap();
    assert_eq!(
        frames.receive_ack(&early),
        Err(FrameError::UnexpectedPacketId)
    );
    assert!(frames.pending()[0].as_bytes() == bytes(FIRST_OUT));
    let fresh = server_ack(START.successor().unwrap(), START.packet_id);
    assert_eq!(
        frames.receive_ack(&fresh),
        Ok(AckEvent::Matched(START.packet_id))
    );
    frames.finish().unwrap();
}

#[test]
fn invalid_ack_never_moves_any_cursor_or_changes_a_retry() {
    let mut frames = owner(START, START);
    frames.seal_command(b"synthetic command").unwrap();
    let valid = server_ack(START, START.packet_id);
    assert_eq!(valid.len(), 13);
    for i in 0..valid.len() {
        for bit in 0..8 {
            let mut forged = valid.clone();
            forged[i] ^= 1 << bit;
            assert!(frames.receive_ack(&forged).is_err());
        }
    }
    for len in 0..valid.len() {
        assert_eq!(
            frames.receive_ack(&valid[..len]),
            Err(FrameError::InvalidLength)
        );
    }
    let mut padded = valid.clone();
    padded.push(0);
    assert_eq!(frames.receive_ack(&padded), Err(FrameError::InvalidLength));
    let wrong_type_key = server_packet(START, 6, &START.packet_id.to_be_bytes());
    assert_eq!(
        frames.receive_ack(&wrong_type_key),
        Err(FrameError::AuthenticationFailed)
    );
    let mut other_iv = iv();
    other_iv[63] ^= 1;
    let mut other = CommandsWithAcks::new(other_iv, CLIENT_ID, START, START, START, START);
    other.seal_command(b"x").unwrap();
    assert_eq!(
        other.receive_ack(&valid),
        Err(FrameError::AuthenticationFailed)
    );
    assert!(frames.receive(&valid).is_err());
    let (_, response) = frames.receive(&bytes(FIRST_IN)).unwrap();
    assert!(response.as_bytes() == ack(START, START.packet_id, true));
    let reflected = response.as_bytes().to_vec();
    assert!(frames.receive_ack(&reflected).is_err());
    assert!(frames.pending()[0].as_bytes() == bytes(FIRST_OUT));
    assert_eq!(
        frames.receive_ack(&valid),
        Ok(AckEvent::Matched(START.packet_id))
    );
    frames.finish().unwrap();
}

#[test]
fn last_ack_positions_work_once_and_keep_exact_replies_available() {
    let mut frames = owner(LAST, LAST);
    assert_eq!(
        frames.seal_command(&[1; 488]).err(),
        Some(BatchError::Frame(FrameError::Exhausted))
    );
    let sent = frames.seal_command(b"synthetic command").unwrap();
    assert!(sent[0].as_bytes() == bytes(FIRST_OUT));
    let first = bytes(FIRST_IN);
    let (event, response) = frames.receive(&first).unwrap();
    assert!(matches!(event, CommandEvent::Complete(_)));
    assert!(response.as_bytes() == ack(LAST, START.packet_id, true));
    let final_ack = server_ack(LAST, START.packet_id);
    assert_eq!(
        frames.receive_ack(&final_ack),
        Ok(AckEvent::Matched(START.packet_id))
    );
    assert_eq!(frames.receive_ack(&final_ack), Err(FrameError::Exhausted));
    assert_eq!(
        frames.seal_command(b"x").err(),
        Some(BatchError::Frame(FrameError::Exhausted))
    );
    assert_eq!(
        frames.receive(&bytes(SECOND_IN)).err(),
        Some(FrameError::Exhausted)
    );
    let (event, response) = frames.receive(&first).unwrap();
    assert!(matches!(event, CommandEvent::Retransmission));
    assert!(response.as_bytes() == ack(LAST, START.packet_id, true));
    frames.finish().unwrap();
}

fn assert_closed(mut frames: CommandsWithAcks, previous: &[u8]) {
    assert!(frames.pending().is_empty());
    assert_eq!(
        frames.receive(previous).err(),
        Some(FrameError::SessionFailed)
    );
    assert_eq!(
        frames.receive_ack(&server_ack(START, START.packet_id)),
        Err(FrameError::SessionFailed)
    );
    assert_eq!(
        frames.seal_command(b"x").err(),
        Some(BatchError::Frame(FrameError::SessionFailed))
    );
    assert_eq!(
        frames.finish(),
        Err(BatchError::Frame(FrameError::SessionFailed))
    );
}

#[test]
fn impossible_ack_budgets_close_both_windows() {
    let mut frames = owner(START, position(u32::MAX, 65534));
    frames.seal_command(b"x").unwrap();
    let first = server_packet(START, 0x32, b"prefix");
    frames.receive(&first).unwrap();
    let middle = server_packet(START.successor().unwrap(), 0x22, b"middle");
    assert_eq!(
        frames.receive(&middle).err(),
        Some(FrameError::SessionFailed)
    );
    assert_closed(frames, &first);

    let mut frames = owner(LAST, START);
    frames.seal_command(b"x").unwrap();
    frames.receive(&first).unwrap();
    assert_eq!(
        frames.receive_ack(&server_ack(LAST, 0)),
        Err(FrameError::SessionFailed)
    );
    assert_closed(frames, &first);
}

#[test]
fn authenticated_command_failure_cannot_return_an_ack_or_revive_a_cache() {
    let first = server_packet(START, 0x32, b"prefix");
    for (flag, payload) in [(0x72, &b"compressed"[..]), (0x32, b"")] {
        let mut frames = owner(START, START);
        frames.seal_command(b"x").unwrap();
        frames.receive(&first).unwrap();
        let invalid = server_packet(START.successor().unwrap(), flag, payload);
        assert_eq!(
            frames.receive(&invalid).err(),
            Some(FrameError::SessionFailed)
        );
        assert_closed(frames, &first);
    }
    let mut frames = owner(START, START);
    frames.receive(&first).unwrap();
    assert_eq!(
        frames.finish(),
        Err(BatchError::Frame(FrameError::IncompleteCommand))
    );
}

#[test]
fn clientek_sent_seals_command_two_before_the_first_server_ack() {
    let opening = crate::opening::OpeningPositions {
        inbound_command: position(3, 12),
        outbound_ack: position(1, 4),
    };
    let mut owner = CommandsWithAcks::clientek_sent(iv(), opening);
    let command = owner.seal_command(b"synthetic").unwrap();
    assert_eq!(command.len(), 1);
    assert_eq!(&command[0].as_bytes()[8..13], &[0, 2, 0, 0, 0x22]);

    let first = server_ack(position(0, 0), 2);
    let mut tampered = first.clone();
    *tampered.last_mut().unwrap() ^= 1;
    assert_eq!(
        owner.receive_ack(&tampered),
        Err(FrameError::AuthenticationFailed)
    );
    assert_eq!(owner.pending().len(), 1);
    assert_eq!(owner.receive_ack(&first), Ok(AckEvent::Matched(2)));
    owner.finish().unwrap();
}

#[test]
fn clientek_sent_keeps_command_two_pending_after_a_late_command_one_ack() {
    let opening = crate::opening::OpeningPositions {
        inbound_command: START,
        outbound_ack: START,
    };
    let mut owner = CommandsWithAcks::clientek_sent(iv(), opening);
    let command = owner.seal_command(b"synthetic").unwrap()[0]
        .as_bytes()
        .to_vec();

    let late = server_ack(position(0, 0), 1);
    assert_eq!(owner.receive_ack(&late), Ok(AckEvent::Unmatched));
    assert_eq!(owner.pending().len(), 1);
    assert_eq!(owner.pending()[0].as_bytes(), command);
    let next = server_ack(position(0, 1), 2);
    assert_eq!(owner.receive_ack(&next), Ok(AckEvent::Matched(2)));
    owner.finish().unwrap();
}

#[test]
fn proof_receipt_preserves_all_four_sequences() {
    let opening = crate::opening::OpeningPositions {
        inbound_command: position(3, 12),
        outbound_ack: position(1, 4),
    };
    let first = position(0, 0);
    let receipt = server_ack(first, 1);
    let mut owner = CommandsWithAcks::after_clientek(iv(), opening, &receipt).unwrap();
    assert_eq!(
        owner.receive_ack(&receipt),
        Err(FrameError::UnexpectedPacketId)
    );
    let command = owner.seal_command(b"synthetic").unwrap();
    assert_eq!(&command[0].as_bytes()[8..13], &[0, 2, 0, 0, 0x22]);
    assert_eq!(
        owner.receive_ack(&server_ack(position(0, 1), 2)),
        Ok(AckEvent::Matched(2))
    );
    let packet = server_packet(opening.inbound_command, 0x22, b"reply");
    let (_, reply) = owner.receive(&packet).unwrap();
    let mut expected = CommandsWithAcks::new(
        iv(),
        0,
        opening.inbound_command,
        START,
        START,
        opening.outbound_ack,
    );
    assert!(reply.as_bytes() == expected.receive(&packet).unwrap().1.as_bytes());
    owner.finish().unwrap();
}

#[test]
fn proof_receipt_rejects_public_opening_ack_wrong_target_and_stale_key() {
    let opening = crate::opening::OpeningPositions {
        inbound_command: START,
        outbound_ack: START,
    };
    let first = position(0, 0);
    let header = [0, 0, 6];
    let mut body = 1u16.to_be_bytes();
    let tag = CommandCipher::new((&[7; 16]).into())
        .encrypt_in_place_detached((&[9; 16]).into(), &header, &mut body)
        .unwrap();
    let public = [tag.as_slice(), &header, &body].concat();
    for packet in [
        public,
        server_ack(first, 2),
        server_ack(position(0, 1), 1),
        server_ack(position(1, 0), 1),
        ack(first, 1, true),
        vec![0; 14],
    ] {
        assert!(CommandsWithAcks::after_clientek(iv(), opening, &packet).is_err());
    }
    let mut changed = iv();
    changed[63] ^= 1;
    assert!(CommandsWithAcks::after_clientek(changed, opening, &server_ack(first, 1)).is_err());
}
