use super::*;
use std::pin::pin;
use std::task::{Context as TaskContext, Poll, Waker};
use std::time::Duration;
use ts6_session::chat::{Membership, Peer};
use ts6_session::control::{Context, Control, Error, Outcome};
use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey};
use tsclient_rs::{AbortSignal, Event};

struct Port<'a>(&'a Outbox);

impl Transport for Port<'_> {
    fn enqueue(&mut self, command: Command) -> Result<(), Error> {
        self.0.accept(command)
    }

    fn complete(&mut self, _: Context, _: NonZeroU64) {}
    fn cancel(&mut self, _: Context, _: NonZeroU64) {}
    fn disconnect(&mut self, _: Context) {}
}

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn fixture(
    outbox: &Outbox,
) -> (
    Session<Port<'_>, MockAudio, FakeClock>,
    InteractiveChannelGrant,
) {
    let keys = MockKey {
        server: id(1),
        identity: id(2),
        locked: false,
    };
    let room = id(3);
    let session = Session::open(
        Control::ready(
            Context::new(keys.server, keys.identity, id(1)),
            room,
            &keys,
            Port(outbox),
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap(),
    );
    session.enable_chat(outbox.payloads()).unwrap();
    let grant = InteractiveChannelGrant {
        scope: session.channel_text_route().unwrap().scope(),
        roster_sequence: id(1),
        sdk_revision: 1,
        membership_sequence: id(1),
        capability: Capability::Available(Evidence::ServerPermissions),
        request: id(4),
        expires_at: Instant::now() + Duration::from_secs(30),
    };
    publish(&session, grant, id(1));
    (session, grant)
}

fn publish(
    session: &Session<Port<'_>, MockAudio, FakeClock>,
    grant: InteractiveChannelGrant,
    seq: NonZeroU64,
) {
    session
        .replace_chat_membership(
            grant.scope,
            seq,
            Membership {
                local: id(1),
                peers: &[Peer {
                    uid: id(2),
                    channel: Some(id(3)),
                    send_private: Capability::Unknown,
                }],
                send_channel: grant.capability,
                send_server: Capability::Unknown,
            },
        )
        .unwrap();
}

#[test]
fn explicit_submissions_share_control_but_never_queue_or_replay() {
    let outbox = Outbox::default();
    let (session, approval) = fixture(&outbox);
    let mut last = None;
    let mut submit = |request, text| {
        enqueue_interactive(
            &outbox,
            &session,
            &mut last,
            InteractiveChannelGrant {
                request,
                ..approval
            },
            text,
        )
    };
    let (line, first) = submit(id(4), "first text").unwrap();
    assert_eq!(
        line.as_str(),
        r"sendtextmessage targetmode=2 msg=first\stext"
    );
    assert!(pending_message(session.snapshot(), first.command));
    assert!(matches!(
        submit(id(4), "duplicate"),
        Err(SendError::SendUsed)
    ));
    assert!(matches!(
        submit(id(5), "busy"),
        Err(SendError::Stopped(Stop::Projection))
    ));
    assert!(pending_message(session.snapshot(), first.command));

    assert_eq!(
        settle(&session, first.command, id(1), Receipt::Unknown),
        Err(SendError::Unconfirmed)
    );
    assert!(pending_message(session.snapshot(), first.command));
    assert_eq!(
        settle(&session, first.command, id(1), Receipt::Accepted)
            .unwrap()
            .1,
        Outcome::Accepted
    );
    assert!(matches!(submit(id(5), "replay"), Err(SendError::SendUsed)));
    let (line, second) = submit(id(6), "second").unwrap();
    assert_eq!(line.as_str(), "sendtextmessage targetmode=2 msg=second");
    assert_eq!(second.command.context, first.command.context);
    assert_eq!(second.command.id, id(6));
    let view = session.chat_view(session.snapshot().cursor()).unwrap();
    assert_eq!(view.attempts.len(), 2);
    assert_eq!(view.attempts[0].receipt.outcome, Outcome::Accepted);
    assert_eq!(view.attempts[1].receipt.outcome, Outcome::Pending);
    assert_eq!(
        settle(&session, first.command, id(2), Receipt::Accepted),
        Err(SendError::Unconfirmed)
    );
    assert_eq!(
        settle(
            &session,
            second.command,
            id(2),
            Receipt::Refused { code: None }
        )
        .unwrap()
        .1,
        Outcome::Denied
    );
}

#[test]
fn replacing_membership_or_revoking_permission_prevents_another_sdk_poll() {
    for permission_revoked in [false, true] {
        let outbox = Outbox::default();
        let (session, approval) = fixture(&outbox);
        let cancel = PermissionWatch::from(Arc::new(AbortSignal::new()));
        let polls = Cell::new(0);
        let sdk = poll_fn(|_| {
            polls.set(polls.get() + 1);
            Poll::<()>::Pending
        });
        let check = || check_interactive_grant(&session, approval, Some(approval), &cancel);
        let mut send = pin!(checked_send(check, sdk));
        let mut cx = TaskContext::from_waker(Waker::noop());
        assert_eq!(send.as_mut().poll(&mut cx), Poll::Pending);
        let expected = if permission_revoked {
            cancel.listener()(Event::OwnPermissionsChanged);
            Stop::Permission
        } else {
            publish(&session, approval, id(2));
            assert!(session.channel_text_route().unwrap().can_send());
            Stop::Projection
        };
        assert_eq!(send.as_mut().poll(&mut cx), Poll::Ready(Err(expected)));
        assert_eq!(polls.get(), 1);
    }
}
