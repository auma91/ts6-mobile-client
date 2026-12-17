//! Read-only native ownership of one already-muted loopback SDK view.

use crate::{
    lab_policy::Placement,
    native::{self, Error, Requests},
    projection::{Active, CaptureOff, Projection, project},
};
use std::{cell::Cell, collections::BTreeMap, num::NonZeroU64 as Id};
use tokio::time::Instant;
use ts6_bindings::{Cursor, Session, roster};
use ts6_session::{
    control::{Command, Context, Control, Error as Denied},
    ports::{Admission, Clock, KeyPort, Transport},
    transport::KeyRequest,
};

/// In-memory names for snapshots from this one admitted cursor.
pub struct RoomNames {
    cursor: Cursor,
    names: BTreeMap<Id, roster::DisplayName>,
}

impl RoomNames {
    pub fn for_snapshot(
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

    fn enqueue(&mut self, _: Command) -> Result<(), Denied> {
        Err(Denied::Unsupported)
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

/// Serve one validated loopback placement with the parent's handle for its
/// authenticated SDK identity. Keep the SDK muted and poll this alongside the
/// native caller. The parent owns SDK disconnect on every outcome.
///
/// After installation, `on_names` receives the cursor-bound name mapping for
/// the native caller. The callback runs synchronously and must return promptly.
pub async fn serve(
    placement: &Placement<'_>,
    handle: Id,
    requests: Requests,
    deadline: Instant,
    on_names: impl FnOnce(RoomNames),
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
    let port = Port {
        scope: &scope,
        bound: None,
        quit: &quit,
    };
    let control = Control::ready(
        active.scope,
        active.room,
        &scope,
        port,
        CaptureOff,
        Elapsed(std::time::Instant::now()),
    )
    .map_err(|_| Error::Scope)?;
    let session = Session::open(control);
    let tree = session
        .replace_tree(session.snapshot().context, 1, &rooms)
        .map_err(|_| Error::Tree);
    let pinned = session.snapshot();
    let installed = tree.and_then(|()| {
        session
            .replace_roster(
                roster::Stamp {
                    cursor: pinned.cursor(),
                    sequence: Id::MIN,
                },
                local,
                &members,
            )
            .map_err(|_| Error::Roster)
    });
    drop((rooms, members));
    if installed.is_ok() && Instant::now() < deadline && scope.current() {
        on_names(RoomNames {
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
