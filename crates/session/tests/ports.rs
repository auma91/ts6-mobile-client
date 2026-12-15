#![cfg(feature = "fixtures")]

use std::num::NonZeroU64;
use ts6_session::control::{
    Command, Context, Control, Intent, Outcome, Target, ACK_TIMEOUT_MS, SCHEMA,
};
use ts6_session::ports::mock::{FakeClock, Ids, MockAudio, MockKey, MockTransport};

#[test]
fn public_ports_support_deterministic_replay() {
    let mut ids = Ids::default();
    let mut next = || ids.issue().unwrap();
    let context = Context {
        server: next(),
        identity: next(),
        epoch: next(),
    };
    let key = MockKey {
        server: context.server,
        identity: context.identity,
        locked: false,
    };
    let channel = next();
    let mut client = Control::ready(
        context,
        channel,
        &key,
        MockTransport::default(),
        MockAudio::default(),
        FakeClock::default(),
    )
    .unwrap();
    assert_eq!(client.mock_audio().registration(), None);
    let command = Command {
        schema: SCHEMA,
        context,
        id: next(),
        intent: Intent::Send {
            target: Target::Channel(channel),
            draft: next(),
        },
    };
    client.submit(command).unwrap();
    assert_eq!(client.mock_transport().queued.front(), Some(&command));
    client.advance(ACK_TIMEOUT_MS);
    assert!(client.mock_transport().queued.is_empty());
    assert_eq!(
        client.snapshot().view.message.unwrap().outcome,
        Outcome::Uncertain
    );
    assert_eq!(client.mock_transport().sent, 1);
    assert_eq!(ids.issue(), NonZeroU64::new(7));
}
