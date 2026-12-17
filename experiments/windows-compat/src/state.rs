//! The SDK owns only this disposable connection. Project state cannot reopen capture.
use super::*;
use std::{
    cell::Cell,
    collections::{BTreeMap, HashSet},
};
use ts6_session::{
    control::{AudioCapture, Command, Context, Control, Error as Denied, Phase, Room},
    ports::{Admission, AudioSource, KeyPort, Transport},
    roster::{DisplayName, Member, MemberId, Roster, Stamp, TalkPower},
    transport::KeyRequest,
};
type Id = NonZeroU64;
struct CaptureOff;
impl AudioSource for CaptureOff {
    fn start(&mut self, _: AudioCapture) -> Result<(), Denied> {
        Err(Denied::MicDenied)
    }
    fn stop_and_purge(&mut self) {}
    fn capture_is_live(&self) -> bool {
        false
    }
}

struct Active<'a> {
    client: &'a Client,
    scope: Context,
    room: Id,
    revision: u64,
    own: i32,
}
impl Active<'_> {
    fn current(&self) -> bool {
        self.client.session() == self.scope.epoch.get()
            && self.client.status() == ClientStatus::Connected
            && self.client.view_status() == ViewStatus::Live
            && self.client.client_id() == self.own
            && self.client.channel_id() == self.room.get()
            && self.client.view_revision() == self.revision
    }
}
// No store lookup. This handle belongs only to the SDK's current in-memory identity.
impl KeyPort for Active<'_> {
    fn unlock(&self, _: Id, _: Id) -> Result<Id, Denied> {
        Err(Denied::Unverified)
    }
    fn unlock_for_attempt(&self, c: Context) -> Result<Id, Denied> {
        (c == self.scope && self.current())
            .then_some(c.identity)
            .ok_or(Denied::Stale)
    }
}
struct Port<'a> {
    active: &'a Active<'a>,
    bound: Option<Context>,
    quit: &'a Cell<bool>,
    outbox: &'a channel::Outbox,
}
impl Transport for Port<'_> {
    fn check_attempt(
        &mut self,
        old: Option<Context>,
        key: &mut KeyRequest,
        room: Id,
    ) -> Result<(), Denied> {
        (old.is_none()
            && self.bound.is_none()
            && key.context() == self.active.scope
            && room == self.active.room
            && self.active.current())
        .then_some(())
        .ok_or(Denied::Stale)
    }
    fn bind_scope(&mut self, a: Admission<'_>) -> Result<(), Denied> {
        let ctx = a.context();
        if self.bound.is_some()
            || !self.active.current()
            || Context::new(ctx.server, ctx.identity, ctx.epoch) != self.active.scope
        {
            return Err(Denied::Stale);
        }
        self.bound = Some(ctx);
        Ok(())
    }
    fn enqueue(&mut self, cmd: Command) -> Result<(), Denied> {
        if self.bound != Some(cmd.context)
            || self.active.client.channel_id() != self.active.room.get()
            || self.active.client.client_id() != self.active.own
        {
            return Err(Denied::Stale);
        }
        self.outbox.accept(cmd)
    }
    fn complete(&mut self, _: Context, _: Id) {}
    fn cancel(&mut self, _: Context, _: Id) {}
    fn disconnect(&mut self, c: Context) {
        if self.bound == Some(c) {
            self.bound = None;
            self.quit.set(true);
        }
    }
}

struct Projection<'a> {
    active: Active<'a>,
    rooms: Vec<Room>,
    names: BTreeMap<Id, DisplayName>,
    members: Vec<Member>,
    uids: BTreeMap<String, MemberId>,
    local: MemberId,
    unavailable: usize,
    incomplete_room: bool,
}

fn project(client: &Client, handle: Id) -> Result<Projection<'_>, &'static str> {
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

pub(crate) mod native;
#[cfg(feature = "lab-speech")]
pub(crate) mod speech;
#[cfg(any(test, feature = "lab-speech"))]
mod synthetic;

pub(super) async fn admit(
    client: &Client,
    handle: Id,
    clock: Elapsed,
    mute: &Mute,
    deadline: tokio::time::Instant,
    plan: Option<channel::Plan<'_>>,
) -> Run {
    let Projection {
        active,
        rooms,
        names,
        members,
        uids,
        local,
        unavailable,
        incomplete_room,
    } = project(client, handle)?;
    let Active {
        scope, room, own, ..
    } = active;
    let quit = Cell::new(false);
    let outbox = channel::Outbox::default();
    let port = Port {
        outbox: &outbox,
        active: &active,
        bound: None,
        quit: &quit,
    };
    let mut app = Control::ready(scope, room, &active, port, CaptureOff, clock)
        .map_err(|_| "control_admission")?;
    let result=async {
        let issued=app.snapshot().context;
        app.replace_tree(issued,1,&rooms).map_err(|_|"project_tree")?;
        let mut roster=Roster::new(&app);
        let cursor=app.snapshot().cursor();
        roster.replace(&app,Stamp{cursor,sequence:Id::MIN},local,&members).map_err(|_|"project_roster")?;
        let view=roster.snapshot(&app).map_err(|_|"project_snapshot")?;
        let tree=view.rooms.ok_or("project_rooms")?;
        let membership=view.membership.ok_or("membership")?;
        if view.channel!=room||tree.len()!=names.len()||!tree.iter().all(|c|names.contains_key(&c.id))
            ||membership.members.get(&membership.local).map(|m|m.channel)!=Some(room)||!active.current(){
            return Err("placement")
        }
        let other=membership.members.values().any(|m|m.channel==room && m.id!=local);
        let snap=app.snapshot();
        if snap.view.microphone_open||snap.view.mic_allowed{return Err("capture_gate")}
        println!("project_tree=true project_roster=true self_placed=true local_mic_closed=true other_in_room={other} incomplete_uids={}",unavailable>0);
        if tokio::time::Instant::now()>=deadline{return Err("deadline")}
        let paired = plan.as_ref().and_then(|p|p.lab.as_ref()).map(|leg|leg.pair);
        if paired.is_some(){
            // Mute was applied to both clients before binding the observer.
            // Updating a second time here could invalidate its view revision.
            if !client.self_client().is_some_and(|me|me.input_muted==Some(true)){return Err("mute_scope")}
        }else{
            tokio::time::timeout_at(deadline,mute.observe(client,own,room)).await.map_err(|_|"deadline")??;
        }
        if app.snapshot()!=snap||client.channel_id()!=room.get()||client.client_id()!=own{return Err("session_changed")}
        if let Some(plan)=plan {
            if !other||incomplete_room{return Err("peer_missing")}
            let peer=*uids.get(plan.peer.as_str()).ok_or("peer_missing")?;
            if membership.members.get(&peer).map(|m|m.channel)!=Some(room)||peer==local{return Err("peer_placement")}
            let action=plan.exchange(client,&mut app,&uids,&outbox,deadline);
            let checked=async {
                if let Some(pair)=paired {pair.guard(action).await.map_err(|_|"lab_scope")?}
                else {action.await}
            };
            tokio::time::timeout_at(deadline,checked).await.map_err(|_|"channel_deadline")??;
        }
        Ok(())
    }.await;
    app.close();
    let closed = app.snapshot();
    let cleared = closed.view.phase == Phase::Closed
        && closed.view.channel.is_none()
        && !closed.view.microphone_open
        && !closed.view.mic_allowed
        && quit.get();
    println!("project_cleared={cleared}");
    if !cleared {
        return Err("project_close");
    }
    result
}
