use std::num::NonZeroU64;
use ts6_audio::{capture_source, CaptureRegistrations, CaptureSource};
use ts6_session::{
    control::{
        Capability, Command, Context, Control, Evidence, Intent, Permissions, Update, SCHEMA,
    },
    ports::mock::{FakeClock, MockKey, MockTransport},
};

pub type Session = Control<MockTransport, CaptureSource, FakeClock>;

pub fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

pub fn session() -> (Session, CaptureRegistrations) {
    let candidate = Context::new(id(7), id(8), id(1));
    let keys = MockKey {
        server: candidate.server,
        identity: candidate.identity,
        locked: false,
    };
    let (source, registrations) = capture_source();
    let channel = id(9);
    let mut session = Control::ready(
        candidate,
        channel,
        &keys,
        MockTransport::default(),
        source,
        FakeClock::default(),
    )
    .unwrap();
    let context = session.snapshot().context;
    session
        .update(
            context,
            1,
            Update::Permissions(
                channel,
                Permissions {
                    talk: Capability::Available(Evidence::Synthetic),
                    ..Permissions::default()
                },
            ),
        )
        .unwrap();
    session
        .update(context, 2, Update::MicPermission(true))
        .unwrap();
    (session, registrations)
}

pub fn submit(session: &mut Session, request: u64, intent: Intent) {
    session
        .submit(Command {
            context: session.snapshot().context,
            id: id(request),
            intent,
            schema: SCHEMA,
        })
        .unwrap();
}

pub fn press(session: &mut Session, request: u64) {
    submit(
        session,
        request,
        Intent::Press(session.snapshot().view.capture_generation),
    );
}
