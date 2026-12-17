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
        roster::{DisplayName, MAX_MEMBERS, Member, MemberId, TalkPower},
    };
    use tsclient_rs::{Client, ClientInfo, ClientStatus, ViewStatus};
    use zeroize::Zeroizing;

    mod retained;
    use retained::Refresh;
    pub use retained::{RosterProjection, RosterProjector};

    const MAX_UID_BYTES: usize = 128;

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
        project_view(client, handle, client.view_revision(), None)
    }

    fn project_view<'a>(
        client: &'a Client,
        handle: Id,
        revision: u64,
        refresh: Option<&mut Refresh<'_>>,
    ) -> Result<Projection<'a>, &'static str> {
        let retained = refresh.is_some();
        let room = Id::new(client.channel_id()).ok_or("missing_room")?;
        let own = client.client_id();
        let epoch = Id::new(client.session()).ok_or("missing_session")?;
        let scope = Context::new(Id::MIN, handle, epoch);
        let active = Active {
            client,
            scope,
            room,
            revision,
            own,
        };
        let channels = client.channels(); // server preorder
        if channels.is_empty() || channels.len() > 4096 || own <= 0 || !active.current() {
            return Err("unstable_view");
        }
        let rows = client.clients();
        let mut names = BTreeMap::new();
        let mut rooms = Vec::with_capacity(channels.len());
        for c in channels {
            let id = Id::new(c.id).ok_or("channel_id")?;
            let parent = Id::new(c.parent_id);
            if retained && parent.is_some_and(|id| !names.contains_key(&id)) {
                return Err("channel_parent");
            }
            let name = DisplayName::new(&c.name).map_err(|_| "channel_name")?;
            if names.insert(id, name).is_some() {
                return Err("duplicate_room");
            }
            rooms.push(Room {
                id,
                parent,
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
        let ProjectedMembers {
            members,
            uids,
            local,
            unavailable,
            incomplete_room,
        } = project_members(rows, own, room, &self_uid, &names, refresh)?;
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

    struct ProjectedMembers {
        members: Vec<Member>,
        uids: BTreeMap<String, MemberId>,
        local: MemberId,
        unavailable: usize,
        incomplete_room: bool,
    }

    fn project_members(
        rows: Vec<ClientInfo>,
        own: i32,
        room: Id,
        self_uid: &str,
        names: &BTreeMap<Id, DisplayName>,
        mut refresh: Option<&mut Refresh<'_>>,
    ) -> Result<ProjectedMembers, &'static str> {
        let retained = refresh.is_some();
        if retained && rows.len() > MAX_MEMBERS {
            return Err("member_limit");
        }
        let mut slots = HashSet::new();
        let mut members = Vec::new();
        let mut uids = BTreeMap::new();
        let mut local = None;
        let mut unavailable = 0usize;
        let mut incomplete_room = false;
        for c in rows.into_iter().filter(|c| retained || c.r#type == 0) {
            if c.id <= 0 || !slots.insert(c.id) {
                return Err("client_slot");
            }
            if c.r#type != 0 {
                continue;
            }
            if retained
                && c.id == own
                && (c.channel_id != room.get()
                    || c.uid.as_deref() != Some(self_uid)
                    || c.input_muted != Some(true))
            {
                return Err("sdk_self");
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
            if (c.id == own) != (uid == self_uid) {
                return Err("self_uid");
            }
            let id = if let Some(refresh) = refresh.as_deref_mut() {
                if uid.len() > MAX_UID_BYTES {
                    return Err("uid_limit");
                }
                refresh.member(c.id, &uid)?
            } else {
                MemberId(Id::new(uids.len() as u64 + 1).ok_or("member_limit")?)
            };
            if uids.insert(uid, id).is_some() {
                return Err("duplicate_uid");
            }
            let channel = Id::new(c.channel_id).ok_or("member_room")?;
            if retained && !names.contains_key(&channel) {
                return Err("member_room");
            }
            if c.id == own {
                local = Some(id)
            }
            members.push(Member {
                id,
                channel,
                name: DisplayName::new(&c.nickname).map_err(|_| "member_name")?,
                talk_power: TalkPower::Unknown,
            });
        }
        Ok(ProjectedMembers {
            members,
            uids,
            local: local.ok_or("self_absent")?,
            unavailable,
            incomplete_room,
        })
    }
}
