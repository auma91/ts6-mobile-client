//! Native ownership of one already-muted local SDK view.

pub mod chat;
pub mod updates;
pub use chat::{ChatError, ChatPair};

use crate::{
    lab_policy::Placement,
    native::{self, Error, Requests},
    projection::{Active, CaptureOff, Projection, project},
    text::Outbox,
};
use std::{
    cell::{Cell, OnceCell},
    collections::BTreeMap,
    num::NonZeroU64 as Id,
};
use tokio::{sync::oneshot, time::Instant};
use ts6_bindings::{Cursor, Session, roster};
use ts6_session::{
    control::{Command, Context, Control, Error as Denied},
    ports::{Admission, Clock, KeyPort, Transport},
    transport::KeyRequest,
};

/// In-memory names for snapshots from this one admitted cursor.
struct RoomNames {
    cursor: Cursor,
    names: BTreeMap<Id, roster::DisplayName>,
}

/// In-memory only. The cursor and identity handles never cross into the UI.
#[cfg_attr(feature = "local-ffi", derive(uniffi::Record))]
#[cfg_attr(feature = "retained-ffi", derive(Clone))]
pub struct MutedSnapshot {
    pub rooms: Vec<NamedRoom>,
    pub members: Vec<VisibleMember>,
    pub local: i64,
    pub channel: i64,
    pub muted: bool,
}

#[cfg_attr(feature = "local-ffi", derive(uniffi::Record))]
#[cfg_attr(feature = "retained-ffi", derive(Clone))]
pub struct NamedRoom {
    pub id: i64,
    pub parent: Option<i64>,
    pub name: String,
}

#[cfg_attr(feature = "local-ffi", derive(uniffi::Record))]
#[cfg_attr(feature = "retained-ffi", derive(Clone))]
pub struct VisibleMember {
    pub id: i64,
    pub channel: i64,
    pub name: String,
}

fn number(id: Id) -> Result<i64, Error> {
    id.get().try_into().map_err(|_| Error::Scope)
}

fn named(
    snapshot: native::Snapshot,
    labels: &RoomNames,
    mute: Option<bool>,
) -> Result<MutedSnapshot, Error> {
    let muted = mute.filter(|observed| *observed).ok_or(Error::Scope)?;
    let names = labels.for_snapshot(&snapshot).ok_or(Error::Scope)?;
    let rooms = snapshot
        .rooms
        .iter()
        .map(|room| {
            Ok(NamedRoom {
                id: number(room.id)?,
                parent: room.parent.map(number).transpose()?,
                name: names.get(&room.id).ok_or(Error::Tree)?.as_str().to_owned(),
            })
        })
        .collect::<Result<_, Error>>()?;
    let members = snapshot
        .members
        .iter()
        .map(|member| {
            Ok(VisibleMember {
                id: number(member.id.0)?,
                channel: number(member.channel)?,
                name: member.name.as_str().to_owned(),
            })
        })
        .collect::<Result<_, Error>>()?;
    Ok(MutedSnapshot {
        rooms,
        members,
        local: number(snapshot.local.0)?,
        channel: number(snapshot.channel)?,
        muted,
    })
}

impl RoomNames {
    fn for_snapshot(
        &self,
        snapshot: &native::Snapshot,
    ) -> Option<&BTreeMap<Id, roster::DisplayName>> {
        (snapshot.cursor == self.cursor).then_some(&self.names)
    }
}

struct Elapsed(std::time::Instant);

impl Clock for Elapsed {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
    }
}

struct Scope<'a> {
    active: &'a Active<'a>,
    placement: &'a Placement<'a>,
}

impl Scope<'_> {
    fn current(&self) -> bool {
        self.active.current() && self.placement.current_muted_loopback() && self.active.current()
    }
}

impl KeyPort for Scope<'_> {
    fn unlock(&self, _: Id, _: Id) -> Result<Id, Denied> {
        Err(Denied::Unverified)
    }

    fn unlock_for_attempt(&self, context: Context) -> Result<Id, Denied> {
        (context == self.active.scope && self.current())
            .then_some(context.identity)
            .ok_or(Denied::Stale)
    }
}

struct Port<'a> {
    scope: &'a Scope<'a>,
    bound: Option<Context>,
    quit: &'a Cell<bool>,
    outbox: Option<&'a Outbox>,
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
            && key.context() == self.scope.active.scope
            && room == self.scope.active.room
            && self.scope.current())
        .then_some(())
        .ok_or(Denied::Stale)
    }

    fn bind_scope(&mut self, admission: Admission<'_>) -> Result<(), Denied> {
        let context = admission.context();
        if self.bound.is_some()
            || Context::new(context.server, context.identity, context.epoch)
                != self.scope.active.scope
            || !self.scope.current()
        {
            return Err(Denied::Stale);
        }
        self.bound = Some(context);
        Ok(())
    }

    fn enqueue(&mut self, command: Command) -> Result<(), Denied> {
        let outbox = self.outbox.ok_or(Denied::Unsupported)?;
        if self.bound != Some(command.context) || !self.scope.current() {
            return Err(Denied::Stale);
        }
        outbox.accept(command)
    }

    fn complete(&mut self, _: Context, _: Id) {}
    fn cancel(&mut self, _: Context, _: Id) {}

    fn disconnect(&mut self, context: Context) {
        if self.bound == Some(context) {
            self.bound = None;
            self.quit.set(true);
        }
    }
}

/// Publish one verified muted view. Keep polling until teardown, even if
/// cancellation races a native request. The parent still owns SDK disconnect.
pub async fn run_muted(
    placement: &Placement<'_>,
    handle: Id,
    deadline: Instant,
    ready: oneshot::Sender<MutedSnapshot>,
    stop: oneshot::Receiver<()>,
) -> Result<(), Error> {
    let revision = placement.client().view_revision();
    let (mut caller, requests) = native::channel();
    let names = OnceCell::new();
    let owner = serve(placement, handle, requests, deadline, &names);
    let publish = async {
        let snapshot = caller.snapshot().await?;
        let mute = placement
            .client()
            .self_client()
            .and_then(|me| me.input_muted);
        let view = named(snapshot, names.get().ok_or(Error::Tree)?, mute)?;
        if !placement.current_muted_loopback() || placement.client().view_revision() != revision {
            return Err(Error::Scope);
        }
        if Instant::now() >= deadline {
            return Err(Error::Deadline);
        }
        publish_muted_ready(stop, || ready.send(view).is_ok()).await
    };
    tokio::pin!(owner);
    let result = tokio::select! {
        biased;
        outcome = &mut owner => return outcome,
        result = publish => result,
    };
    let (retired, closed) = tokio::join!(owner, caller.close());
    retired.and(closed).and(result)
}

async fn publish_muted_ready(
    mut stop: oneshot::Receiver<()>,
    send_ready: impl FnOnce() -> bool,
) -> Result<(), Error> {
    if !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return Ok(());
    }
    if send_ready() {
        let _ = stop.await;
    } else if stop.try_recv().is_err() {
        return Err(Error::ReplyDropped);
    }
    Ok(())
}

/// Serve one validated loopback placement with the parent's handle for its
/// authenticated SDK identity. Keep the SDK muted and poll this alongside the
/// native caller. The parent owns SDK disconnect on every outcome.
///
/// Install cursor-bound room names before serving the first request.
async fn serve(
    placement: &Placement<'_>,
    handle: Id,
    requests: Requests,
    deadline: Instant,
    labels: &OnceCell<RoomNames>,
) -> Result<(), Error> {
    if Instant::now() >= deadline {
        return Err(Error::Deadline);
    }
    if !placement.current_muted_loopback() {
        return Err(Error::Scope);
    }
    let Projection {
        active,
        rooms,
        names,
        members,
        local,
        uids,
        ..
    } = project(placement.client(), handle).map_err(|_| Error::Scope)?;
    drop(uids);

    let scope = Scope {
        active: &active,
        placement,
    };
    let quit = Cell::new(false);
    let session = scope.open(&quit, None)?;
    let installed = install(&session, &rooms, local, &members);
    let pinned = session.snapshot();
    drop((rooms, members));
    if installed.is_ok() && Instant::now() < deadline && scope.current() {
        let _ = labels.set(RoomNames {
            cursor: pinned.cursor(),
            names,
        });
    }

    // The native owner also retires the binding when installation fails.
    let result = native::serve(
        session,
        pinned,
        local,
        requests,
        deadline,
        || installed.is_ok() && scope.current(),
        || quit.get(),
    )
    .await;
    match result {
        Err(Error::Scope) => installed.and(result),
        _ => result,
    }
}

type MutedSession<'a> = Session<Port<'a>, CaptureOff, Elapsed>;

impl Scope<'_> {
    fn open<'a>(
        &'a self,
        quit: &'a Cell<bool>,
        outbox: Option<&'a Outbox>,
    ) -> Result<MutedSession<'a>, Error> {
        let port = Port {
            scope: self,
            bound: None,
            quit,
            outbox,
        };
        Control::ready(
            self.active.scope,
            self.active.room,
            self,
            port,
            CaptureOff,
            Elapsed(std::time::Instant::now()),
        )
        .map(Session::open)
        .map_err(|_| Error::Scope)
    }
}

fn install(
    session: &MutedSession<'_>,
    rooms: &[ts6_bindings::Room],
    local: roster::MemberId,
    members: &[roster::Member],
) -> Result<(), Error> {
    session
        .replace_tree(session.snapshot().context, 1, rooms)
        .map_err(|_| Error::Tree)?;
    session
        .replace_roster(
            roster::Stamp {
                cursor: session.snapshot().cursor(),
                sequence: Id::MIN,
            },
            local,
            members,
        )
        .map_err(|_| Error::Roster)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ts6_bindings::Room;

    #[tokio::test]
    async fn muted_readiness_distinguishes_racing_stop_from_reply_loss() {
        for (cancel, expected) in [(true, Ok(())), (false, Err(Error::ReplyDropped))] {
            let (send_stop, stop) = oneshot::channel();
            let mut send_stop = Some(send_stop);
            let (ready, waiter) = oneshot::channel();
            let publication = publish_muted_ready(stop, || {
                // The owner's first stop check has passed. Drop the waiter before send.
                if cancel {
                    send_stop.take().unwrap().send(()).unwrap();
                }
                drop(waiter);
                ready.send(()).is_ok()
            });
            assert_eq!(
                tokio::time::timeout(std::time::Duration::from_secs(1), publication)
                    .await
                    .expect("a dropped readiness receiver must not delay the result"),
                expected,
            );
        }
    }

    #[test]
    fn native_view_requires_current_names_explicit_mute_and_signed_handles() {
        let cursor = Cursor {
            schema: 1,
            context: Context::new(Id::MIN, Id::MIN, Id::MIN),
            revision: 3,
        };
        let local = roster::MemberId(Id::MIN);
        let snapshot = || native::Snapshot {
            cursor,
            channel: Id::MIN,
            rooms: vec![Room {
                id: Id::MIN,
                parent: None,
                locked: false,
                visible: None,
            }],
            local,
            members: vec![roster::Member {
                id: local,
                channel: Id::MIN,
                name: roster::DisplayName::new("Self").unwrap(),
                talk_power: roster::TalkPower::Unknown,
            }],
        };
        let mut labels = RoomNames {
            cursor,
            names: BTreeMap::new(),
        };
        assert!(matches!(
            named(snapshot(), &labels, Some(true)),
            Err(Error::Tree)
        ));
        labels
            .names
            .insert(Id::MIN, roster::DisplayName::new("Lobby").unwrap());
        for unconfirmed in [None, Some(false)] {
            assert!(matches!(
                named(snapshot(), &labels, unconfirmed),
                Err(Error::Scope)
            ));
        }
        let view = named(snapshot(), &labels, Some(true)).unwrap();
        assert!(view.muted);
        assert_eq!(view.rooms[0].name, "Lobby");
        assert_eq!(view.members[0].id, view.local);
        assert_eq!(view.members[0].channel, view.channel);
        assert_eq!(view.members[0].name, "Self");
        assert_eq!(number(Id::MAX), Err(Error::Scope));
        labels.cursor.revision += 1;
        assert!(matches!(
            named(snapshot(), &labels, Some(true)),
            Err(Error::Scope)
        ));
    }
}
