//! Read-only checks for the two already admitted synthetic speech peers.

use std::num::NonZeroU64;
use tsclient_rs::{ChannelInfo, Client, ClientInfo, ClientStatus, ClientType, Codec, ViewStatus};
use zeroize::Zeroizing;

/// The caller binds authenticated app identities, SDK revisions and consent.
pub fn approve(clients: [&Client; 2], server: &str, room: NonZeroU64) -> Result<(), &'static str> {
    for client in clients {
        if client.status() != ClientStatus::Connected || client.view_status() != ViewStatus::Live {
            return Err("lab_voice_view");
        }
        if server.is_empty()
            || client.channel_id() != room.get()
            || !client
                .server_info()
                .is_some_and(|info| info.unique_identifier == server)
        {
            return Err("lab_voice_destination");
        }
    }

    let slots = clients.map(Client::client_id);
    let uids = clients.map(|client| Zeroizing::new(client.uid()));
    let members = [(slots[0], uids[0].as_str()), (slots[1], uids[1].as_str())];
    for client in clients {
        let rows = client.clients_in(room.get());
        if !matches_roster(&rows, room.get(), members) {
            return Err("lab_voice_audience");
        }
        let current = client.server_info().ok_or("lab_voice_server")?;
        let channel = client.channel(room.get()).ok_or("lab_voice_channel")?;
        if channel.id != room.get()
            || !allows_speech(
                current.get_raw("virtualserver_codec_encryption_mode"),
                &channel,
                &rows,
            )
        {
            return Err("lab_voice_policy");
        }
    }
    Ok(())
}

// This SDK emits plaintext voice only. Never request a channel policy change.
// SDK 0.4.0 CodecEncryptionMode values are PerChannel=0 and ForcedOff=1.
fn allows_speech(mode: Option<&str>, channel: &ChannelInfo, rows: &[ClientInfo]) -> bool {
    let Some(needed) = channel.needed_talk_power else {
        return false;
    };
    let plaintext = match mode {
        Some("0") => channel.is_unencrypted == Some(true),
        Some("1") => true,
        _ => false,
    };
    plaintext
        && channel.codec == Some(Codec::OpusVoice as i32)
        && channel.is_forced_silence == Some(false)
        && rows.len() == 2
        && rows
            .iter()
            .all(|row| row.talk_power.is_some_and(|power| power >= needed))
}

fn matches_roster(rows: &[ClientInfo], room: u64, members: [(i32, &str); 2]) -> bool {
    let [(first_slot, first_uid), (second_slot, second_uid)] = members;
    rows.len() == 2
        && first_slot != second_slot
        && first_uid != second_uid
        && members.into_iter().all(|(slot, uid)| {
            (1..=i32::from(u16::MAX)).contains(&slot)
                && !uid.is_empty()
                && rows.iter().any(|row| {
                    row.id == slot
                        && row.channel_id == room
                        && row.r#type == i32::from(ClientType::Voice)
                        && row.uid.as_deref() == Some(uid)
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: u64 = 3;
    const PAIR: [(i32, &str); 2] = [(7, "left"), (9, "right")];

    fn row((id, uid): (i32, &str)) -> ClientInfo {
        ClientInfo {
            id,
            uid: Some(uid.into()),
            channel_id: ROOM,
            r#type: i32::from(ClientType::Voice),
            ..Default::default()
        }
    }

    #[test]
    fn only_explicit_plaintext_voice_with_both_talk_grants() {
        let mut channel = ChannelInfo {
            codec: Some(Codec::OpusVoice as i32),
            is_unencrypted: Some(true),
            is_forced_silence: Some(false),
            needed_talk_power: Some(5),
            ..Default::default()
        };
        let mut clients = PAIR.map(row);
        for r in &mut clients {
            r.talk_power = Some(5);
        }
        assert!(allows_speech(Some("0"), &channel, &clients));
        for denied in [None, Some("2"), Some(""), Some("01")] {
            assert!(!allows_speech(denied, &channel, &clients));
        }
        for flag in [None, Some(false)] {
            channel.is_unencrypted = flag;
            assert!(!allows_speech(Some("0"), &channel, &clients));
        }
        assert!(allows_speech(Some("1"), &channel, &clients));
        for power in [None, Some(4)] {
            clients[1].talk_power = power;
            assert!(!allows_speech(Some("1"), &channel, &clients));
        }
        clients[1].talk_power = Some(6);
        for silence in [None, Some(true)] {
            channel.is_forced_silence = silence;
            assert!(!allows_speech(Some("1"), &channel, &clients));
        }
        channel.is_forced_silence = Some(false);
        channel.codec = Some(0);
        assert!(!allows_speech(Some("1"), &channel, &clients));
    }

    #[test]
    fn roster_requires_the_exact_pair_in_either_order() {
        let rows = [row(PAIR[1]), row(PAIR[0])];
        assert!(matches_roster(&rows, ROOM, PAIR));
        assert!(!matches_roster(&rows[..1], ROOM, PAIR));
        assert!(!matches_roster(
            &[row(PAIR[0]), row(PAIR[1]), row((11, "other"))],
            ROOM,
            PAIR,
        ));
        assert!(!matches_roster(&[row(PAIR[0]), row(PAIR[0])], ROOM, PAIR));
        let same_slot = [PAIR[0], (PAIR[0].0, PAIR[1].1)];
        assert!(!matches_roster(&same_slot.map(row), ROOM, same_slot));
        let same_uid = [PAIR[0], (PAIR[1].0, PAIR[0].1)];
        assert!(!matches_roster(&same_uid.map(row), ROOM, same_uid));
    }

    #[test]
    fn roster_requires_each_rows_uid_slot_room_and_voice_type() {
        let mut changed = row(PAIR[1]);
        changed.uid = None;
        assert!(!matches_roster(&[row(PAIR[0]), changed], ROOM, PAIR));
        let mut changed = row(PAIR[1]);
        changed.id = 11;
        assert!(!matches_roster(&[row(PAIR[0]), changed], ROOM, PAIR));
        let mut changed = row(PAIR[1]);
        changed.channel_id = ROOM + 1;
        assert!(!matches_roster(&[row(PAIR[0]), changed], ROOM, PAIR));
        let mut changed = row(PAIR[1]);
        changed.r#type += 1;
        assert!(!matches_roster(&[row(PAIR[0]), changed], ROOM, PAIR));
    }
}
