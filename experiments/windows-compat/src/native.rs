//! Read-only native calls over one admitted session.

use std::time::Duration;
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until},
};
use ts6_bindings::{Cursor, Error as SessionError, Room, Session, roster};
use ts6_session::{
    ChannelId,
    control::Phase,
    ports::{AudioSource, Clock, Transport},
};

const CHECK_INTERVAL: Duration = Duration::from_millis(50);

/// An in-memory copy of the confirmed tree and visible roster at one cursor.
pub struct Snapshot {
    pub cursor: Cursor,
    pub channel: ChannelId,
    pub rooms: Vec<Room>,
    pub local: roster::MemberId,
    pub members: Vec<roster::Member>,
}

/// Lifecycle and projection failures with no session data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Scope,
    Tree,
    Roster,
    Deadline,
    Closed,
    CallerDropped,
    ReplyDropped,
    Teardown,
}

type Reply<T> = oneshot::Sender<Result<T, Error>>;

enum Request {
    Snapshot(Reply<Snapshot>),
    Close(Reply<()>),
}

/// The single caller. Dropping it closes the owner.
pub struct Caller(Option<mpsc::Sender<Request>>);

/// The receiving end of a one-slot channel, consumed by [serve].
pub struct Requests(mpsc::Receiver<Request>);

/// Create the two ends for one native session owner.
pub fn channel() -> (Caller, Requests) {
    let (sender, receiver) = mpsc::channel(1);
    (Caller(Some(sender)), Requests(receiver))
}

impl Caller {
    /// Copy the current view. Canceling after enqueueing retires the session.
    pub async fn snapshot(&mut self) -> Result<Snapshot, Error> {
        self.request(Request::Snapshot).await
    }

    /// Close the session and wait for synchronous teardown verification.
    pub async fn close(&mut self) -> Result<(), Error> {
        self.request(Request::Close).await
    }

    async fn request<R>(&mut self, request: impl FnOnce(Reply<R>) -> Request) -> Result<R, Error> {
        let (reply, response) = oneshot::channel();
        // The pending future owns the only sender until the reply is consumed.
        // Dropping it even after a successful send must retire the binding.
        let sender = self.0.take().ok_or(Error::Closed)?;
        sender
            .send(request(reply))
            .await
            .map_err(|_| Error::Closed)?;
        let value = response.await.map_err(|_| Error::Closed)?;
        self.0 = Some(sender);
        value
    }
}

/// Own a session whose tree and roster are already installed. Pass the exact
/// control snapshot and local member expected after installation.
///
/// Run with Tokio time enabled. The absolute deadline also applies while idle
/// and before the first request. Keep polling through teardown. The callbacks
/// run synchronously. `current` checks the external session, placement and mute state.
/// `teardown` verifies the ports have retired after [Session::close].
pub async fn serve(
    session: Session<impl Transport, impl AudioSource, impl Clock>,
    expected: ts6_bindings::Snapshot,
    local: roster::MemberId,
    requests: Requests,
    deadline: Instant,
    current: impl Fn() -> bool,
    teardown: impl FnOnce() -> bool,
) -> Result<(), Error> {
    let mut requests = requests.0;
    let check = |requests: &mpsc::Receiver<Request>| {
        if Instant::now() >= deadline {
            return Err(Error::Deadline);
        }
        if requests.is_closed() {
            return Err(Error::CallerDropped);
        }
        let actual = session.snapshot();
        if actual.view.phase == Phase::Closed {
            return Err(Error::Closed);
        }
        if actual != expected
            || actual.view.phase != Phase::Ready
            || actual.view.mic_allowed
            || actual.view.microphone_open
        {
            return Err(Error::Scope);
        }
        let is_current = current();
        if Instant::now() >= deadline {
            return Err(Error::Deadline);
        }
        is_current.then_some(()).ok_or(Error::Scope)
    };
    let close = async {
        check(&requests)?;
        read(&session, expected, local)?;
        loop {
            check(&requests)?;
            let wake = (Instant::now() + CHECK_INTERVAL).min(deadline);
            let request = tokio::select! {
                biased;
                _ = sleep_until(wake) => continue,
                request = requests.recv() => request.ok_or(Error::CallerDropped)?,
            };
            match request {
                Request::Snapshot(reply) => {
                    let result = check(&requests)
                        .and_then(|()| read(&session, expected, local))
                        .and_then(|snapshot| check(&requests).map(|()| snapshot));
                    let status = result.as_ref().map(|_| ()).map_err(|&error| error);
                    reply.send(result).map_err(|_| Error::ReplyDropped)?;
                    status?;
                }
                Request::Close(reply) => break Ok((reply, check(&requests))),
            }
        }
    }
    .await;

    // Even a failed admission or an elapsed deadline retires the owned session.
    let result = retire(session, teardown).await;
    drop(requests);
    match close {
        Ok((reply, checked)) => {
            let result = result.and(checked);
            let delivered = reply.send(result).map_err(|_| Error::ReplyDropped);
            result.and(delivered)
        }
        Err(error) => result.and(Err(error)),
    }
}

pub(crate) async fn retire(
    session: Session<impl Transport, impl AudioSource, impl Clock>,
    teardown: impl FnOnce() -> bool,
) -> Result<(), Error> {
    let last = session.snapshot();
    let closed = session.close().await;
    let cleared = teardown()
        && closed.context == last.context
        && closed.view.phase == Phase::Closed
        && closed.view.channel.is_none()
        && !closed.view.mic_allowed
        && !closed.view.microphone_open
        && closed.tree_revision == 0
        && (last.view.phase == Phase::Closed
            || session.tree(last.cursor()) == Err(SessionError::Stale))
        && matches!(
            session.roster_snapshot(last.cursor()),
            Err(roster::Error::Closed)
        );
    cleared.then_some(()).ok_or(Error::Teardown)
}

pub(crate) fn read(
    session: &Session<impl Transport, impl AudioSource, impl Clock>,
    expected: ts6_bindings::Snapshot,
    local: roster::MemberId,
) -> Result<Snapshot, Error> {
    let view = session
        .roster_snapshot(expected.cursor())
        .map_err(|_| Error::Scope)?;
    let rooms = view.rooms.ok_or(Error::Tree)?;
    let membership = view.membership.ok_or(Error::Roster)?;
    // A synchronized roster already validates the room and local placement.
    if membership.local != local || Some(view.channel) != expected.view.channel {
        return Err(Error::Scope);
    }
    Ok(Snapshot {
        cursor: view.cursor,
        channel: view.channel,
        rooms,
        local,
        members: membership.members,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, num::NonZeroU64};
    use ts6_bindings::{Command, Context};
    use ts6_session::{
        control::Control,
        ports::mock::{FakeClock, MockAudio, MockKey},
    };

    const ID: NonZeroU64 = NonZeroU64::MIN;
    const LOCAL: roster::MemberId = roster::MemberId(ID);
    const ROOM: Room = Room {
        id: ID,
        parent: None,
        locked: false,
        visible: None,
    };
    const WINDOW: Duration = Duration::from_secs(2);

    struct TestPort<'a>(&'a Cell<bool>);

    impl Transport for TestPort<'_> {
        fn enqueue(&mut self, _: Command) -> Result<(), SessionError> {
            panic!("read-only session sent a command")
        }
        fn complete(&mut self, _: Context, _: NonZeroU64) {}
        fn cancel(&mut self, _: Context, _: NonZeroU64) {}
        fn disconnect(&mut self, _: Context) {
            assert!(!self.0.replace(true));
        }
    }

    fn fixture(
        quit: &Cell<bool>,
    ) -> (
        Session<TestPort<'_>, MockAudio, FakeClock>,
        ts6_bindings::Snapshot,
    ) {
        let control = Control::ready(
            Context::new(ID, ID, ID),
            ID,
            &MockKey {
                server: ID,
                identity: ID,
                locked: false,
            },
            TestPort(quit),
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap();
        let session = Session::open(control);
        session
            .replace_tree(session.snapshot().context, 1, &[ROOM])
            .unwrap();
        let pinned = session.snapshot();
        session
            .replace_roster(
                roster::Stamp {
                    cursor: pinned.cursor(),
                    sequence: ID,
                },
                LOCAL,
                &[roster::Member {
                    id: LOCAL,
                    channel: ID,
                    name: roster::DisplayName::new("Fixture").unwrap(),
                    talk_power: roster::TalkPower::Unknown,
                }],
            )
            .unwrap();
        (session, pinned)
    }

    #[tokio::test]
    async fn repeated_calls_share_one_cursor_and_close_retires_it() {
        let quit = Cell::new(false);
        let (session, pinned) = fixture(&quit);
        let (mut caller, requests) = channel();
        let deadline = Instant::now() + WINDOW;
        let teardown = || quit.get();
        let owner = serve(
            session,
            pinned,
            LOCAL,
            requests,
            deadline,
            || true,
            teardown,
        );
        let call = async {
            for _ in 0..2 {
                let snapshot = caller.snapshot().await.unwrap();
                assert_eq!(snapshot.cursor, pinned.cursor());
                assert_eq!(snapshot.channel, ID);
                assert_eq!(snapshot.rooms, [ROOM]);
                assert_eq!(snapshot.local, LOCAL);
                assert_eq!(snapshot.members.len(), 1);
                assert_eq!(snapshot.members[0].id, LOCAL);
                assert_eq!(snapshot.members[0].name.as_str(), "Fixture");
            }
            assert_eq!(caller.close().await, Ok(()));
            assert!(quit.get());
            assert!(matches!(caller.snapshot().await, Err(Error::Closed)));
        };
        assert_eq!(tokio::join!(owner, call).0, Ok(()));
    }

    #[tokio::test]
    async fn cancelling_after_reply_before_consumption_retires_owner() {
        let quit = Cell::new(false);
        let (session, pinned) = fixture(&quit);
        let (mut caller, requests) = channel();
        let mut owner = Box::pin(serve(
            session,
            pinned,
            LOCAL,
            requests,
            Instant::now() + WINDOW,
            || true,
            || quit.get(),
        ));
        {
            let mut call = Box::pin(caller.snapshot());
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(call.as_mut().poll(&mut cx).is_pending());
            // Drain the queued request and send its reply. Do not poll the caller again.
            assert!(owner.as_mut().poll(&mut cx).is_pending());
        }
        assert_eq!(owner.await, Err(Error::CallerDropped));
        assert!(quit.get());
        assert!(matches!(caller.snapshot().await, Err(Error::Closed)));
    }

    #[tokio::test]
    async fn lost_reply_and_caller_drop_close_the_binding() {
        for expected in [Error::ReplyDropped, Error::CallerDropped] {
            let quit = Cell::new(false);
            let (session, pinned) = fixture(&quit);
            let (caller, requests) = channel();
            let _caller = if expected == Error::ReplyDropped {
                let (reply, response) = oneshot::channel();
                drop(response);
                assert!(
                    caller
                        .0
                        .as_ref()
                        .unwrap()
                        .try_send(Request::Snapshot(reply))
                        .is_ok()
                );
                Some(caller)
            } else {
                drop(caller);
                None
            };
            let end = Instant::now() + WINDOW;
            let teardown = || quit.get();
            let result = serve(session, pinned, LOCAL, requests, end, || true, teardown).await;
            assert_eq!(result, Err(expected));
            assert!(quit.get());
        }
    }

    #[tokio::test]
    async fn owner_closes_on_scope_change_or_expiry() {
        let other_quit = Cell::new(false);
        let (_other, other_snapshot) = fixture(&other_quit);
        for (window, expected, wrong_owner) in [
            (WINDOW, Error::Scope, true),
            (WINDOW, Error::Scope, false),
            (CHECK_INTERVAL, Error::Deadline, false),
            (Duration::ZERO, Error::Deadline, false),
        ] {
            let quit = Cell::new(false);
            let (session, pinned) = fixture(&quit);
            let pinned = if wrong_owner { other_snapshot } else { pinned };
            let (caller, requests) = channel();
            let (reply, _response) = oneshot::channel();
            if window.is_zero() {
                assert!(
                    caller
                        .0
                        .as_ref()
                        .unwrap()
                        .try_send(Request::Close(reply))
                        .is_ok()
                );
            }
            let checks = Cell::new(0);
            let expires = expected == Error::Deadline;
            let current = || expires || checks.replace(checks.get() + 1) < 2;
            let end = Instant::now() + window;
            let teardown = || quit.get();
            let result = serve(session, pinned, LOCAL, requests, end, current, teardown).await;
            assert_eq!(result, Err(expected));
            assert!(quit.get());
            assert!(caller.0.unwrap().is_closed());
        }
    }
}
