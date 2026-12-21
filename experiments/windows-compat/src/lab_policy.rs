//! SDK placement validation and read-only speech policy for the lab.

use crate::connection::LocalRoute;
#[cfg(feature = "lab-speech")]
use std::num::NonZeroU16;
use std::{net::SocketAddr, num::NonZeroU64};
use tsclient_rs::{ChannelInfo, Client, ClientInfo, ClientStatus, ClientType, Codec, ViewStatus};
use zeroize::Zeroizing;

const SERVER_UID: &str = "virtualserver_unique_identifier";

/// Placement belongs to the borrowed SDK client. Local placement additionally
/// pins the peer, session and live self row across checks.
pub struct Placement<'a> {
    client: &'a Client,
    server: &'a str,
    room: NonZeroU64,
    local: Option<LocalBinding>,
    inbox: Option<std::sync::OnceLock<()>>,
    sender: Option<std::sync::OnceLock<()>>,
    #[cfg(feature = "lab-speech")]
    speech_owner: Option<SpeechOwner>,
}

// SDK 0.4.0 processes inbound view mutations on the runtime that connected
// the client. Only the private local worker owns that runtime and client.
#[cfg(feature = "lab-speech")]
#[derive(PartialEq, Eq)]
struct SpeechOwner(tokio::runtime::Id, std::thread::ThreadId);

#[cfg(feature = "lab-speech")]
impl SpeechOwner {
    fn current() -> Option<Self> {
        use tokio::runtime::{Handle, RuntimeFlavor};
        let handle = Handle::try_current().ok()?;
        (handle.runtime_flavor() == RuntimeFlavor::CurrentThread)
            .then(|| Self(handle.id(), std::thread::current().id()))
    }

    fn owns_dispatch(&self) -> bool {
        Self::current().as_ref() == Some(self)
    }
}

#[derive(PartialEq, Eq)]
struct LocalBinding {
    peer: SocketAddr,
    session: u64,
    slot: i32,
    room: u64,
    uid: Zeroizing<String>,
    cached_uid: bool,
    welcome_uid: bool,
}

#[derive(Clone, Copy)]
struct Report<'a> {
    server: &'a str,
    port: u16,
    status: &'a str,
    slot: i32,
    room: u64,
    uid: &'a str,
}

// An explicitly empty field or an inconsistent cache cannot be filled in.
fn cached_uid(expected: &str, field: Option<&str>, cached: &str) -> Option<bool> {
    match field {
        None if cached.is_empty() => Some(false),
        Some(uid) if !expected.is_empty() && uid == expected && uid == cached => Some(true),
        _ => None,
    }
}

fn in_room(client: &Client, room: NonZeroU64) -> bool {
    client.status() == ClientStatus::Connected
        && client.view_status() == ViewStatus::Live
        && client.channel_id() == room.get()
}

impl LocalBinding {
    fn read(
        client: &Client,
        server: &str,
        room: NonZeroU64,
        peer: SocketAddr,
        require_muted: bool,
    ) -> Option<Self> {
        let revision = client.view_revision();
        let session = client.session();
        let slot = client.client_id();
        let uid = Zeroizing::new(client.uid());
        if client.host() != peer.ip().to_string()
            || !in_room(client, room)
            || session == 0
            || slot <= 0
            || uid.is_empty()
        {
            return None;
        }
        let me = client.self_client()?;
        if !confirms_self(&me, slot, room.get(), &uid, require_muted) {
            return None;
        }
        let info = client.server_info()?;
        let cached_uid = cached_uid(server, info.get_raw(SERVER_UID), &info.unique_identifier)?;
        let welcome = Zeroizing::new(client.server_capabilities().server_uid);
        if (!welcome.is_empty() && welcome.as_str() != server)
            || !in_room(client, room)
            || client.session() != session
            || client.client_id() != slot
            || client.view_revision() != revision
        {
            return None;
        }
        Some(Self {
            peer,
            session,
            slot,
            room: room.get(),
            uid,
            cached_uid,
            welcome_uid: !welcome.is_empty(),
        })
    }

    fn confirms(&self, server: &str, report: Report<'_>) -> bool {
        !server.is_empty()
            && report.server == server
            && report.port == self.peer.port()
            && report.status == "online"
            && report.slot == self.slot
            && report.room == self.room
            && (report.uid.is_empty() || report.uid == self.uid.as_str())
    }
}

fn confirms_self(row: &ClientInfo, slot: i32, room: u64, uid: &str, require_muted: bool) -> bool {
    row.id == slot
        && row.channel_id == room
        && row.r#type == i32::from(ClientType::Voice)
        && row.uid.as_deref() == Some(uid)
        && (!require_muted || row.input_muted == Some(true))
}

impl<'a> Placement<'a> {
    pub fn direct(client: &'a Client, server: &'a str, room: NonZeroU64) -> Self {
        Self {
            client,
            server,
            room,
            local: None,
            inbox: None,
            sender: None,
            #[cfg(feature = "lab-speech")]
            speech_owner: None,
        }
    }

    /// Use after welcome on the exact numeric loopback peer, inside the
    /// caller's existing admission deadline.
    pub async fn loopback(
        client: &'a Client,
        server: &'a str,
        room: NonZeroU64,
        peer: SocketAddr,
    ) -> Result<Self, &'static str> {
        Self::validate_local(client, server, room, LocalRoute::Loopback, peer).await
    }

    pub(crate) async fn local(
        client: &'a Client,
        server: &'a str,
        room: NonZeroU64,
        route: LocalRoute,
        peer: SocketAddr,
    ) -> Result<Self, &'static str> {
        let placement = Self::validate_local(client, server, room, route, peer).await?;
        Ok(Self {
            inbox: Some(std::sync::OnceLock::new()),
            sender: Some(std::sync::OnceLock::new()),
            #[cfg(feature = "lab-speech")]
            speech_owner: SpeechOwner::current(),
            ..placement
        })
    }

    // Only the private connection owner creates this placement, once per SDK client.
    pub(crate) fn claim_inbox(&self) -> bool {
        self.inbox.as_ref().is_some_and(|slot| slot.set(()).is_ok())
    }

    pub(crate) fn claim_sender(&self) -> bool {
        self.sender
            .as_ref()
            .is_some_and(|slot| slot.set(()).is_ok())
    }

    #[cfg(feature = "lab-speech")]
    pub(crate) fn owns_speech_dispatch(&self) -> bool {
        self.speech_owner
            .as_ref()
            .is_some_and(SpeechOwner::owns_dispatch)
    }

    async fn validate_local(
        client: &'a Client,
        server: &'a str,
        room: NonZeroU64,
        route: LocalRoute,
        peer: SocketAddr,
    ) -> Result<Self, &'static str> {
        if !route.allows(peer) || server.is_empty() {
            return Err("lab_destination");
        }
        let revision = client.view_revision();
        let local =
            LocalBinding::read(client, server, room, peer, false).ok_or("lab_destination")?;
        let reply = client.who_am_i().await.map_err(|_| "lab_whoami")?;
        let server_uid = Zeroizing::new(reply.server_uid);
        let own_uid = Zeroizing::new(reply.uid);
        let report = Report {
            server: &server_uid,
            port: reply.server_port,
            status: &reply.server_status,
            slot: reply.client_id,
            room: reply.channel_id,
            uid: &own_uid,
        };
        if !local.confirms(server, report) {
            return Err("lab_whoami");
        }
        let proof = Self {
            local: Some(local),
            ..Self::direct(client, server, room)
        };
        if !proof.current()
            || (route == LocalRoute::EmulatorHost && client.view_revision() != revision)
        {
            return Err("lab_destination");
        }
        Ok(proof)
    }

    pub fn client(&self) -> &'a Client {
        self.client
    }

    fn accepts_cache(&self, field: Option<&str>, cached: &str) -> bool {
        match &self.local {
            Some(bound) => cached_uid(self.server, field, cached) == Some(bound.cached_uid),
            None => !self.server.is_empty() && cached == self.server,
        }
    }

    pub fn current(&self) -> bool {
        match &self.local {
            Some(bound) => {
                LocalBinding::read(self.client, self.server, self.room, bound.peer, false).as_ref()
                    == Some(bound)
            }
            None => {
                in_room(self.client, self.room)
                    && self
                        .client
                        .server_info()
                        .is_some_and(|info| self.accepts_cache(None, &info.unique_identifier))
            }
        }
    }

    pub(crate) fn current_local_slot(&self) -> Option<i32> {
        let bound = self.local.as_ref()?;
        self.current().then_some(bound.slot)
    }

    pub(crate) fn current_muted_loopback(&self) -> bool {
        self.local.as_ref().is_some_and(|bound| {
            LocalBinding::read(self.client, self.server, self.room, bound.peer, true).as_ref()
                == Some(bound)
        })
    }

    /// Read one endpoint's policy for the independently approved pair. The
    /// parent supplies the local effective permission from the admitted SDK
    /// session and compares both endpoints' results before granting consent.
    #[cfg(feature = "lab-speech")]
    pub fn speech_policy(
        &self,
        room: NonZeroU64,
        members: [(NonZeroU16, &str); 2],
        effective_talk: (&str, i32),
    ) -> Result<SpeechPolicy, &'static str> {
        self.speech_policy_view(room, members, effective_talk)
            .map(|(policy, _)| policy)
    }

    #[cfg(feature = "lab-speech")]
    pub(crate) fn speech_policy_view(
        &self,
        room: NonZeroU64,
        [local, peer]: [(NonZeroU16, &str); 2],
        effective_talk: (&str, i32),
    ) -> Result<(SpeechPolicy, Vec<ClientInfo>), &'static str> {
        let client = self.client;
        let revision = client.view_revision();
        let bound = self.local.as_ref().ok_or("lab_voice_destination")?;
        let local_slot = i32::from(local.0.get());
        if self.room != room
            || bound.slot != local_slot
            || bound.uid.as_str() != local.1
            || !self.current()
        {
            return Err("lab_voice_destination");
        }
        let rows = client.clients_in(room.get());
        let members = [(local_slot, local.1), (i32::from(peer.0.get()), peer.1)];
        if !matches_roster(&rows, room.get(), members) {
            return Err("lab_voice_audience");
        }
        let policy = self.read_speech_policy(room, &rows)?;
        if !policy.matches_effective_talk(local_slot, effective_talk)
            || !in_room(client, room)
            || client.session() != bound.session
            || client.client_id() != bound.slot
            || client.view_revision() != revision
        {
            return Err("lab_voice_policy");
        }
        Ok((policy, rows))
    }

    fn read_speech_policy(
        &self,
        room: NonZeroU64,
        rows: &[ClientInfo],
    ) -> Result<SpeechPolicy, &'static str> {
        let current = self.client.server_info().ok_or("lab_voice_server")?;
        let channel = self.client.channel(room.get()).ok_or("lab_voice_channel")?;
        if channel.id != room.get()
            || !self.accepts_cache(current.get_raw(SERVER_UID), &current.unique_identifier)
        {
            return Err("lab_voice_destination");
        }
        SpeechPolicy::read(
            current.get_raw("virtualserver_codec_encryption_mode"),
            &channel,
            rows,
        )
        .ok_or("lab_voice_policy")
    }
}

/// The caller binds authenticated app identities, SDK revisions and consent.
pub fn approve(clients: [&Client; 2], server: &str, room: NonZeroU64) -> Result<(), &'static str> {
    let placements = clients.map(|client| Placement::direct(client, server, room));
    approve_placed(placements.each_ref(), room)
}

pub fn approve_placed(
    placements: [&Placement<'_>; 2],
    room: NonZeroU64,
) -> Result<(), &'static str> {
    let clients = placements.map(Placement::client);
    for (placement, client) in placements.into_iter().zip(clients) {
        if client.status() != ClientStatus::Connected || client.view_status() != ViewStatus::Live {
            return Err("lab_voice_view");
        }
        if placement.room != room
            || placement.server != placements[0].server
            || !placement.current()
        {
            return Err("lab_voice_destination");
        }
    }

    let slots = clients.map(Client::client_id);
    let uids = clients.map(|client| Zeroizing::new(client.uid()));
    let members = [(slots[0], uids[0].as_str()), (slots[1], uids[1].as_str())];
    let mut first = None;
    for (placement, client) in placements.into_iter().zip(clients) {
        let rows = client.clients_in(room.get());
        if !matches_roster(&rows, room.get(), members) {
            return Err("lab_voice_audience");
        }
        let policy = placement.read_speech_policy(room, &rows)?;
        if first
            .replace(policy)
            .is_some_and(|previous| previous != policy)
        {
            return Err("lab_voice_disagreement");
        }
    }
    Ok(())
}

/// Opaque policy observed by one endpoint. Compare observations for agreement
/// because two different configurations can independently allow both speakers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpeechPolicy {
    server_forced_off: bool,
    channel_plaintext: Option<bool>,
    needed: i32,
    grants: [(i32, i32); 2],
}

impl SpeechPolicy {
    /// Compare the independently observed policies without exporting slots
    /// or permission values to the private test harness.
    #[cfg(feature = "lab-speech")]
    pub fn fingerprint(self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(b"paired-speech-policy-v1\0");
        hash.update([
            self.server_forced_off as u8,
            self.channel_plaintext.map_or(2, u8::from),
        ]);
        hash.update(self.needed.to_be_bytes());
        for (slot, power) in self.grants {
            hash.update(slot.to_be_bytes());
            hash.update(power.to_be_bytes());
        }
        hash.finalize().into()
    }

    #[cfg(feature = "lab-speech")]
    fn matches_effective_talk(&self, slot: i32, (name, power): (&str, i32)) -> bool {
        name == "i_client_talk_power"
            && power >= self.needed
            && self.grants.contains(&(slot, power))
    }

    fn read(mode: Option<&str>, channel: &ChannelInfo, rows: &[ClientInfo]) -> Option<Self> {
        // SDK 0.4.0 sends plaintext only. Never change the room settings.
        let server_forced_off = match mode {
            Some("0") if channel.is_unencrypted == Some(true) => false,
            Some("1") => true,
            _ => return None,
        };
        let needed = channel.needed_talk_power?;
        let [a, b] = rows else { return None };
        let mut grants = [(a.id, a.talk_power?), (b.id, b.talk_power?)];
        grants.sort_unstable();
        (channel.codec == Some(Codec::OpusVoice as i32)
            && channel.is_forced_silence == Some(false)
            && grants.iter().all(|&(_, power)| power >= needed))
        .then_some(Self {
            server_forced_off,
            channel_plaintext: channel.is_unencrypted,
            needed,
            grants,
        })
    }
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

    #[cfg(feature = "lab-speech")]
    #[test]
    fn speech_cannot_leave_the_local_sdk_worker() {
        use tokio::runtime::Builder;
        let runtime = Builder::new_current_thread().build().unwrap();
        let owner = runtime.block_on(async {
            let owner = SpeechOwner::current().unwrap();
            assert!(owner.owns_dispatch());
            owner
        });
        assert!(!owner.owns_dispatch());
        let other = Builder::new_current_thread().build().unwrap();
        other.block_on(async { assert!(!owner.owns_dispatch()) });
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let _entered = runtime.enter();
                assert!(!owner.owns_dispatch());
            });
        });
    }

    const ROOM: u64 = 3;
    const PAIR: [(i32, &str); 2] = [(7, "left"), (9, "right")];

    fn binding() -> LocalBinding {
        LocalBinding {
            peer: "127.0.0.1:9987".parse().unwrap(),
            session: 1,
            slot: 7,
            room: ROOM,
            uid: Zeroizing::new("left".into()),
            cached_uid: false,
            welcome_uid: false,
        }
    }

    #[test]
    fn whoami_confirms_exact_placement_with_optional_own_uid() {
        let report = Report {
            server: "expected",
            port: 9987,
            status: "online",
            slot: 7,
            room: ROOM,
            uid: "",
        };
        let bound = binding();
        assert!(bound.confirms("expected", report));
        let with_uid = Report {
            uid: "left",
            ..report
        };
        assert!(bound.confirms("expected", with_uid));
        for wrong in [
            Report {
                server: "",
                ..report
            },
            Report {
                server: "different",
                ..report
            },
            Report {
                port: 9988,
                ..report
            },
            Report {
                status: "offline",
                ..report
            },
            Report { slot: 0, ..report },
            Report { slot: 9, ..report },
            Report { room: 0, ..report },
            Report {
                room: ROOM + 1,
                ..report
            },
            Report {
                uid: "right",
                ..report
            },
        ] {
            assert!(!bound.confirms("expected", wrong));
        }
    }

    #[test]
    fn only_absent_cache_uid_can_use_whoami() {
        assert_eq!(cached_uid("expected", None, ""), Some(false));
        assert_eq!(
            cached_uid("expected", Some("expected"), "expected"),
            Some(true)
        );
        for (field, cached) in [
            (None, "expected"),
            (Some(""), ""),
            (Some("expected"), ""),
            (Some("other"), "expected"),
            (Some("other"), "other"),
        ] {
            assert_eq!(cached_uid("expected", field, cached), None);
        }
    }

    #[test]
    fn proof_cannot_follow_a_changed_local_binding() {
        let bound = binding();
        for changed in [
            LocalBinding {
                peer: "10.0.2.2:9987".parse().unwrap(),
                ..binding()
            },
            LocalBinding {
                peer: "127.0.0.1:9988".parse().unwrap(),
                ..binding()
            },
            LocalBinding {
                session: 2,
                ..binding()
            },
            LocalBinding {
                slot: 9,
                ..binding()
            },
            LocalBinding {
                room: ROOM + 1,
                ..binding()
            },
            LocalBinding {
                uid: Zeroizing::new("right".into()),
                ..binding()
            },
            LocalBinding {
                cached_uid: true,
                ..binding()
            },
            LocalBinding {
                welcome_uid: true,
                ..binding()
            },
        ] {
            assert!(changed != bound);
        }
    }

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
    fn muted_admission_requires_explicit_mute_on_the_expected_self_row() {
        let mut me = row(PAIR[0]);
        for mute in [None, Some(false), Some(true)] {
            me.input_muted = mute;
            assert_eq!(
                confirms_self(&me, PAIR[0].0, ROOM, PAIR[0].1, true),
                mute == Some(true)
            );
        }
        assert!(!confirms_self(&me, PAIR[1].0, ROOM, PAIR[0].1, true));
        assert!(!confirms_self(&me, PAIR[0].0, ROOM + 1, PAIR[0].1, true));
        assert!(!confirms_self(&me, PAIR[0].0, ROOM, PAIR[1].1, true));
        me.uid = None;
        assert!(!confirms_self(&me, PAIR[0].0, ROOM, PAIR[0].1, true));
    }

    fn allows_speech(mode: Option<&str>, channel: &ChannelInfo, rows: &[ClientInfo]) -> bool {
        SpeechPolicy::read(mode, channel, rows).is_some()
    }

    #[test]
    fn independently_allowed_views_must_agree_on_policy_and_each_slot() {
        let mut channel = ChannelInfo {
            codec: Some(Codec::OpusVoice as i32),
            is_unencrypted: Some(true),
            is_forced_silence: Some(false),
            needed_talk_power: Some(5),
            ..Default::default()
        };
        let mut rows = PAIR.map(row);
        rows[0].talk_power = Some(7);
        rows[1].talk_power = Some(9);
        let original = SpeechPolicy::read(Some("0"), &channel, &rows).unwrap();
        #[cfg(feature = "lab-speech")]
        {
            let local_slot = PAIR[0].0;
            let mut changed = original;
            changed.needed += 1;
            assert_ne!(changed.fingerprint(), original.fingerprint());
            let mut changed = original;
            changed.grants[1].1 += 1;
            assert_ne!(changed.fingerprint(), original.fingerprint());
            assert!(original.matches_effective_talk(local_slot, ("i_client_talk_power", 7)));
            assert!(!original.matches_effective_talk(local_slot, ("i_client_talk_power", 9)));
            assert!(!original.matches_effective_talk(local_slot, ("", 7)));
        }
        rows.reverse();
        assert_eq!(
            original,
            SpeechPolicy::read(Some("0"), &channel, &rows).unwrap()
        );
        assert_ne!(
            original,
            SpeechPolicy::read(Some("1"), &channel, &rows).unwrap()
        );
        channel.needed_talk_power = Some(6);
        assert_ne!(
            original,
            SpeechPolicy::read(Some("0"), &channel, &rows).unwrap()
        );
        channel.needed_talk_power = Some(5);
        rows[0].talk_power = Some(7);
        rows[1].talk_power = Some(9);
        assert_ne!(
            original,
            SpeechPolicy::read(Some("0"), &channel, &rows).unwrap()
        );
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
