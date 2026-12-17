//! The SDK owns only this disposable connection. Project state cannot reopen capture.
use super::*;
use std::cell::Cell;
use ts6_session::{
    control::{Command, Context, Control, Error as Denied, Phase},
    ports::{Admission, KeyPort, Transport},
    roster::{Roster, Stamp},
    transport::KeyRequest,
};
use windows_compat::projection::{Active, CaptureOff, Projection, project};

type Id = NonZeroU64;

// The existing Windows experiment binds only the SDK's current disposable identity.
struct LegacyKey<'a>(&'a Active<'a>);

impl KeyPort for LegacyKey<'_> {
    fn unlock(&self, _: Id, _: Id) -> Result<Id, Denied> {
        Err(Denied::Unverified)
    }
    fn unlock_for_attempt(&self, c: Context) -> Result<Id, Denied> {
        (c == self.0.scope && self.0.current())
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
    let mut app = Control::ready(scope, room, &LegacyKey(&active), port, CaptureOff, clock)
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
            tokio::time::timeout_at(deadline,mute.observe(client,own,room,report)).await.map_err(|_|"deadline")??;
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
