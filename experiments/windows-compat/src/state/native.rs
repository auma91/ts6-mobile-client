//! Read-only native calls over one admitted SDK view.
use super::*;
use std::time::Duration;
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until},
};
use ts6_bindings::{Session, Snapshot, roster};
use windows_compat::lab_policy::Placement;

const CHECK_INTERVAL: Duration = Duration::from_millis(50);

pub(crate) enum Request {
    Snapshot(oneshot::Sender<Result<Summary, &'static str>>),
    Close(oneshot::Sender<Run>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Summary {
    pub(crate) rooms: usize,
    pub(crate) members: usize,
}

pub(crate) async fn serve(
    placement: &Placement<'_>,
    handle: Id,
    requests: mpsc::Receiver<Request>,
    deadline: Instant,
) -> Run {
    if requests.max_capacity() != 1 || requests.is_closed() {
        return Err("native_pipe");
    }
    if Instant::now() >= deadline {
        return Err("deadline");
    }
    let Projection {
        active,
        rooms,
        names,
        members,
        uids,
        local,
        ..
    } = project(placement.client(), handle)?;
    drop((names, uids));
    let current = || {
        active.current()
            && placement.current()
            && active.client.self_client().is_some_and(|me| {
                me.id == active.own
                    && me.channel_id == active.room.get()
                    && me.input_muted == Some(true)
            })
            && active.current()
    };
    if !current() {
        return Err("native_scope");
    }
    let quit = Cell::new(false);
    let outbox = channel::Outbox::default();
    let port = Port {
        active: &active,
        bound: None,
        quit: &quit,
        outbox: &outbox,
    };
    let control = Control::ready(
        active.scope,
        active.room,
        &active,
        port,
        CaptureOff,
        Elapsed(std::time::Instant::now()),
    )
    .map_err(|_| "control_admission")?;
    let session = Session::open(control);
    let installed = install(&session, &rooms, local, &members);
    drop((rooms, members));
    drive(&session, installed, &quit, requests, deadline, current).await
}

fn install(
    session: &Session<impl Transport, CaptureOff, Elapsed>,
    rooms: &[Room],
    local: MemberId,
    members: &[Member],
) -> Result<Snapshot, &'static str> {
    session
        .replace_tree(session.snapshot().context, 1, rooms)
        .map_err(|_| "project_tree")?;
    let pinned = session.snapshot();
    let stamp = Stamp {
        cursor: pinned.cursor(),
        sequence: Id::MIN,
    };
    session
        .replace_roster(stamp, local, members)
        .map_err(|_| "project_roster")?;
    Ok(pinned)
}

fn summary(
    session: &Session<impl Transport, CaptureOff, Elapsed>,
    pinned: Snapshot,
) -> Result<Summary, &'static str> {
    let view = session
        .roster_snapshot(pinned.cursor())
        .map_err(|_| "project_snapshot")?;
    let rooms = view.rooms.ok_or("project_tree")?;
    let roster = view.membership.ok_or("project_roster")?;
    if Some(view.channel) != pinned.view.channel
        || !rooms.iter().any(|r| r.id == view.channel)
        || !roster
            .members
            .iter()
            .any(|m| m.id == roster.local && m.channel == view.channel)
    {
        return Err("native_scope");
    }
    Ok(Summary {
        rooms: rooms.len(),
        members: roster.members.len(),
    })
}

async fn drive(
    session: &Session<impl Transport, CaptureOff, Elapsed>,
    installed: Result<Snapshot, &'static str>,
    quit: &Cell<bool>,
    mut requests: mpsc::Receiver<Request>,
    deadline: Instant,
    current: impl Fn() -> bool,
) -> Run {
    let close = async {
        let pinned = installed?;
        let check = |requests: &mpsc::Receiver<Request>| {
            if pinned.view.phase != Phase::Ready
                || pinned.view.mic_allowed
                || pinned.view.microphone_open
                || session.snapshot() != pinned
                || !current()
            {
                return Err("native_scope");
            }
            if requests.is_closed() {
                return Err("caller_dropped");
            }
            if Instant::now() >= deadline {
                return Err("deadline");
            }
            Ok(())
        };
        loop {
            check(&requests)?;
            let wake = (Instant::now() + CHECK_INTERVAL).min(deadline);
            let request = tokio::select! {
                biased;
                _ = sleep_until(wake) => continue,
                request = requests.recv() => request.ok_or("caller_dropped")?,
            };
            match request {
                Request::Snapshot(reply) => {
                    let result = check(&requests)
                        .and_then(|()| summary(session, pinned))
                        .and_then(|summary| check(&requests).map(|()| summary));
                    reply.send(result).map_err(|_| "reply_dropped")?;
                    result?;
                }
                Request::Close(reply) => break Ok((reply, check(&requests))),
            }
        }
    }
    .await;

    // Every exit after admission uses the facade's teardown path.
    let last = session.snapshot();
    let closed = session.close().await;
    let cleared = quit.get()
        && closed.context == last.context
        && closed.view.phase == Phase::Closed
        && closed.view.channel.is_none()
        && !closed.view.mic_allowed
        && !closed.view.microphone_open
        && closed.tree_revision == 0
        && session.tree(last.cursor()) == Err(Denied::Stale)
        && matches!(
            session.roster_snapshot(last.cursor()),
            Err(roster::Error::Closed)
        );
    let result = cleared.then_some(()).ok_or("project_close");
    match close {
        Ok((reply, checked)) => {
            let result = result.and(checked);
            let delivered = reply.send(result).map_err(|_| "reply_dropped");
            result.and(delivered)
        }
        Err(error) => result.and(Err(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ts6_session::{
        ports::mock::MockKey,
        roster::{DisplayName, TalkPower},
    };

    struct TestPort<'a>(&'a Cell<bool>);

    impl Transport for TestPort<'_> {
        fn enqueue(&mut self, _: Command) -> Result<(), Denied> {
            panic!("read-only session sent a command")
        }
        fn complete(&mut self, _: Context, _: Id) {}
        fn cancel(&mut self, _: Context, _: Id) {}
        fn disconnect(&mut self, _: Context) {
            self.0.set(true);
        }
    }

    fn fixture(quit: &Cell<bool>) -> (Session<TestPort<'_>, CaptureOff, Elapsed>, Snapshot) {
        let id = Id::MIN;
        let control = Control::ready(
            Context::new(id, id, id),
            id,
            &MockKey {
                server: id,
                identity: id,
                locked: false,
            },
            TestPort(quit),
            CaptureOff,
            Elapsed(std::time::Instant::now()),
        )
        .unwrap();
        let session = Session::open(control);
        let local = MemberId(id);
        let pinned = install(
            &session,
            &[Room {
                id,
                parent: None,
                locked: false,
                visible: None,
            }],
            local,
            &[Member {
                id: local,
                channel: id,
                name: DisplayName::new("Fixture").unwrap(),
                talk_power: TalkPower::Unknown,
            }],
        )
        .unwrap();
        (session, pinned)
    }

    #[tokio::test]
    async fn repeated_calls_share_one_cursor_and_close_retires_it() {
        let quit = Cell::new(false);
        let (session, pinned) = fixture(&quit);
        let (tx, rx) = mpsc::channel(1);
        let deadline = Instant::now() + Duration::from_secs(2);
        let owner = drive(&session, Ok(pinned), &quit, rx, deadline, || true);
        let caller = async {
            let expected = Summary {
                rooms: 1,
                members: 1,
            };
            for _ in 0..2 {
                let (reply, response) = oneshot::channel();
                assert!(tx.send(Request::Snapshot(reply)).await.is_ok());
                assert_eq!(response.await.unwrap(), Ok(expected));
                assert_eq!(session.snapshot(), pinned);
            }
            let (reply, response) = oneshot::channel();
            assert!(tx.send(Request::Close(reply)).await.is_ok());
            assert_eq!(response.await.unwrap(), Ok(()));
            assert!(quit.get());
            assert_eq!(session.tree(pinned.cursor()), Err(Denied::Stale));
            assert!(matches!(
                session.roster_snapshot(pinned.cursor()),
                Err(roster::Error::Closed)
            ));
        };
        assert_eq!(tokio::join!(owner, caller).0, Ok(()));
    }

    #[tokio::test]
    async fn lost_reply_and_caller_drop_close_the_binding() {
        for expected in ["reply_dropped", "caller_dropped"] {
            let quit = Cell::new(false);
            let (session, pinned) = fixture(&quit);
            let (tx, rx) = mpsc::channel(1);
            let _caller = if expected == "reply_dropped" {
                let (reply, response) = oneshot::channel();
                drop(response);
                assert!(tx.try_send(Request::Snapshot(reply)).is_ok());
                Some(tx)
            } else {
                drop(tx);
                None
            };
            let deadline = Instant::now() + Duration::from_secs(2);
            assert_eq!(
                drive(&session, Ok(pinned), &quit, rx, deadline, || true).await,
                Err(expected)
            );
            assert!(quit.get());
        }
    }

    #[tokio::test]
    async fn idle_owner_closes_on_scope_change_or_expiry() {
        for expires in [false, true] {
            let quit = Cell::new(false);
            let (session, pinned) = fixture(&quit);
            let (tx, rx) = mpsc::channel(1);
            let valid = Cell::new(true);
            let current = || expires || valid.replace(false);
            let window = if expires {
                CHECK_INTERVAL
            } else {
                Duration::from_secs(2)
            };
            let deadline = Instant::now() + window;
            let expected = if expires { "deadline" } else { "native_scope" };
            assert_eq!(
                drive(&session, Ok(pinned), &quit, rx, deadline, current).await,
                Err(expected)
            );
            assert!(quit.get());
            assert!(tx.is_closed());
        }
    }
}
