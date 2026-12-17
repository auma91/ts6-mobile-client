#![forbid(unsafe_code)]
#[cfg(all(feature = "local-ffi", any(windows, target_os = "android")))]
uniffi::setup_scaffolding!();
#[cfg(any(windows, target_os = "android"))]
pub mod admitted;
#[cfg(any(windows, target_os = "android"))]
pub mod connection;
#[cfg(any(windows, target_os = "android"))]
pub mod lab_policy;
#[cfg(windows)]
pub mod lab_text;
#[cfg(any(windows, target_os = "android"))]
pub mod local;
#[cfg(any(windows, target_os = "android"))]
pub mod native;
#[cfg(any(windows, target_os = "android"))]
pub mod text;
#[cfg(any(windows, target_os = "android"))]
pub mod voice;

#[cfg(any(windows, target_os = "android"))]
#[doc(hidden)]
pub mod projection {
    use std::{
        collections::{BTreeMap, HashSet},
        num::NonZeroU64 as Id,
    };
    use ts6_session::{
        control::{AudioCapture, Context, Error as Denied, Room},
        ports::AudioSource,
        roster::{DisplayName, Member, MemberId, TalkPower},
    };
    use tsclient_rs::{Client, ClientStatus, ViewStatus};
    use zeroize::Zeroizing;

    pub struct CaptureOff;
    impl AudioSource for CaptureOff {
        fn start(&mut self, _: AudioCapture) -> Result<(), Denied> {
            Err(Denied::MicDenied)
        }
        fn stop_and_purge(&mut self) {}
        fn capture_is_live(&self) -> bool {
            false
        }
    }

    /// The SDK view used for projection. This observation grants no admission.
    #[non_exhaustive]
    pub struct Active<'a> {
        pub client: &'a Client,
        pub scope: Context,
        pub room: Id,
        pub revision: u64,
        pub own: i32,
    }
    impl Active<'_> {
        pub fn current(&self) -> bool {
            self.client.session() == self.scope.epoch.get()
                && self.client.status() == ClientStatus::Connected
                && self.client.view_status() == ViewStatus::Live
                && self.client.client_id() == self.own
                && self.client.channel_id() == self.room.get()
                && self.client.view_revision() == self.revision
        }
    }
    pub struct Projection<'a> {
        pub active: Active<'a>,
        pub rooms: Vec<Room>,
        pub names: BTreeMap<Id, DisplayName>,
        pub members: Vec<Member>,
        pub uids: BTreeMap<String, MemberId>,
        pub local: MemberId,
        pub unavailable: usize,
        pub incomplete_room: bool,
    }

    pub fn project(client: &Client, handle: Id) -> Result<Projection<'_>, &'static str> {
        let rev = client.view_revision();
        let room = Id::new(client.channel_id()).ok_or("missing_room")?;
        let own = client.client_id();
        let epoch = Id::new(client.session()).ok_or("missing_session")?;
        let scope = Context::new(Id::MIN, handle, epoch);
        let active = Active {
            client,
            scope,
            room,
            revision: rev,
            own,
        };
        let channels = client.channels(); // server preorder
        let rows = client.clients();
        if channels.is_empty() || channels.len() > 4096 || own <= 0 || !active.current() {
            return Err("unstable_view");
        }
        let mut names = BTreeMap::new();
        let mut rooms = Vec::with_capacity(channels.len());
        for c in channels {
            let id = Id::new(c.id).ok_or("channel_id")?;
            let name = DisplayName::new(&c.name).map_err(|_| "channel_name")?;
            if names.insert(id, name).is_some() {
                return Err("duplicate_room");
            }
            rooms.push(Room {
                id,
                parent: Id::new(c.parent_id),
                locked: c.password_protected.unwrap_or(true),
                visible: None,
            });
        }
        let self_uid = Zeroizing::new(client.uid());
        if self_uid.is_empty()
            || !client
                .self_client()
                .is_some_and(|c| c.id == own && c.channel_id == room.get())
        {
            return Err("sdk_self");
        }
        let mut slots = HashSet::new();
        let mut members = Vec::new();
        let mut uids = BTreeMap::new();
        let mut local = None;
        let mut unavailable = 0usize;
        let mut incomplete_room = false;
        for c in rows.into_iter().filter(|c| c.r#type == 0) {
            if c.id <= 0 || !slots.insert(c.id) {
                return Err("client_slot");
            }
            let uid = match c.uid.filter(|s| !s.is_empty()) {
                Some(uid) => uid,
                None if c.id == own => self_uid.to_string(),
                None => {
                    unavailable += 1;
                    incomplete_room |= c.channel_id == room.get();
                    continue;
                }
            };
            if (c.id == own) != (uid == self_uid.as_str()) {
                return Err("self_uid");
            }
            let id = MemberId(Id::new(uids.len() as u64 + 1).ok_or("member_limit")?);
            if uids.insert(uid, id).is_some() {
                return Err("duplicate_uid");
            }
            if c.id == own {
                local = Some(id)
            }
            members.push(Member {
                id,
                channel: Id::new(c.channel_id).ok_or("member_room")?,
                name: DisplayName::new(&c.nickname).map_err(|_| "member_name")?,
                talk_power: TalkPower::Unknown,
            });
        }
        let local = local.ok_or("self_absent")?;
        if !active.current() {
            return Err("unstable_view");
        }
        Ok(Projection {
            active,
            rooms,
            names,
            members,
            uids,
            local,
            unavailable,
            incomplete_room,
        })
    }
}
