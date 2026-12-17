//! Synchronous handoff only. The SDK may be polled after Session releases its lock.
use super::{ChannelGrantSnapshot, Stop};
use std::{cell::Cell, num::NonZeroU64 as Id};
use tokio::time::Instant;
use ts6_bindings::Session;
#[cfg(windows)]
use ts6_session::{chat::Chat, control::Control};
use ts6_session::{
    chat::{Payload, Payloads},
    control::{Command, Error as Denied, Intent, SCHEMA, Target},
    ports::{AudioSource, Clock, Transport},
};

#[derive(Default)]
pub struct Outbox {
    payloads: Payloads,
    armed: Cell<Option<Command>>,
    payload: Cell<Option<Payload>>,
}
impl Outbox {
    pub fn payloads(&self) -> Payloads {
        self.payloads.clone()
    }

    pub fn accept(&self, cmd: Command) -> Result<(), Denied> {
        if self.armed.take() != Some(cmd)
            || !matches!(
                cmd.intent,
                Intent::Send {
                    target: Target::Channel(_),
                    ..
                }
            )
        {
            return Err(Denied::Unsupported);
        }
        let payload = self.payloads.take(cmd).ok_or(Denied::Unverified)?;
        self.payload.set(Some(payload));
        Ok(())
    }

    /// One local channel command under the original, owner-verified grant.
    /// The caller must keep checking that grant through the final SDK poll.
    pub fn enqueue_native(
        &self,
        session: &Session<impl Transport, impl AudioSource, impl Clock>,
        scope: ts6_session::chat::Scope,
        generation: Id,
        request: Id,
        expires_at: Instant,
        text: &str,
    ) -> Result<(Payload, ChannelGrantSnapshot), Stop> {
        if Instant::now() >= expires_at {
            return Err(Stop::Deadline);
        }
        let route = session.channel_text_route().ok_or(Stop::Projection)?;
        if route.scope() != scope || !route.can_send() {
            return Err(Stop::Projection);
        }
        let target = Target::Channel(route.channel());
        let draft = session
            .draft_chat(scope, target, text)
            .map_err(|_| Stop::Projection)?;
        let command = Command {
            schema: SCHEMA,
            context: route.context(),
            id: request,
            intent: Intent::Send { target, draft },
        };
        let payload = self
            .handoff(command, text, || session.send_chat(draft, request))
            .inspect_err(|_| {
                // A rejected request can leave this temporary draft live.
                // A draft taken by the transport is already gone.
                let _ = session.discard_chat_draft(draft);
            })
            .map_err(|_| Stop::Projection)?;
        Ok((
            payload,
            ChannelGrantSnapshot {
                generation,
                scope,
                command,
                expires_at,
            },
        ))
    }

    #[cfg(windows)]
    pub fn reply(
        &self,
        chat: &mut Chat,
        app: &mut Control<impl Transport, impl AudioSource, impl Clock>,
        room: Id,
        text: &str,
    ) -> Result<Payload, &'static str> {
        let scope = chat.sync(app).map_err(|_| "chat_scope")?;
        let target = Target::Channel(room);
        let draft = chat
            .draft(app, scope, target, text)
            .map_err(|_| "chat_draft")?;
        let command = Command {
            schema: SCHEMA,
            context: app.snapshot().context,
            id: Id::MIN,
            intent: Intent::Send { target, draft },
        };
        self.handoff(command, text, || chat.send(app, draft, command.id))
            .inspect_err(|_| {
                chat.discard_draft(draft);
            })
    }

    fn handoff<T, E>(
        &self,
        command: Command,
        text: &str,
        submit: impl FnOnce() -> Result<T, E>,
    ) -> Result<Payload, &'static str> {
        self.armed.set(Some(command));
        let result = submit();
        self.armed.set(None);
        let payload = self.payload.take();
        result.map_err(|_| "chat_rejected")?;
        payload
            .filter(|p| p.command() == command && p.text() == text)
            .ok_or("chat_handoff")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ts6_session::{
        chat::{Membership, Peer},
        control::{Capability, Context, Control, Evidence},
        ports::mock::{FakeClock, MockAudio, MockKey},
    };

    struct Port<'a>(&'a Outbox);

    impl Transport for Port<'_> {
        fn enqueue(&mut self, command: Command) -> Result<(), Denied> {
            self.0.accept(command)
        }
        fn complete(&mut self, _: Context, _: Id) {}
        fn cancel(&mut self, _: Context, _: Id) {}
        fn disconnect(&mut self, _: Context) {}
    }

    #[test]
    fn only_the_granted_command_reaches_the_native_outbox_once() {
        let outbox = Outbox::default();
        let id = |n| Id::new(n).unwrap();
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
                Port(&outbox),
                MockAudio::default(),
                FakeClock::default(),
            )
            .unwrap(),
        );
        session.enable_chat(outbox.payloads()).unwrap();
        let scope = session.channel_text_route().unwrap().scope();
        let send =
            |expiry| outbox.enqueue_native(&session, scope, id(7), id(4), expiry, "synthetic");
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        assert!(send(deadline).is_err());
        session
            .replace_chat_membership(
                scope,
                id(1),
                Membership {
                    local: id(1),
                    peers: &[Peer {
                        uid: id(2),
                        channel: Some(room),
                        send_private: Capability::Unknown,
                    }],
                    send_channel: Capability::Available(Evidence::Synthetic),
                    send_server: Capability::Unknown,
                },
            )
            .unwrap();
        assert!(matches!(send(Instant::now()), Err(Stop::Deadline)));
        let (payload, grant) = send(deadline).unwrap();
        assert_eq!(payload.command(), grant.command);
        assert_eq!(payload.text(), "synthetic");
        assert_eq!(grant.generation, id(7));
        assert!(outbox.accept(grant.command).is_err());
        session
            .update(
                grant.command.context,
                1,
                ts6_bindings::Update::Ack(id(4), true),
            )
            .unwrap();
        for _ in 0..ts6_session::chat::MAX_DRAFTS {
            assert!(send(deadline).is_err());
            assert!(outbox.payload.take().is_none());
        }
        let (fresh, _) = outbox
            .enqueue_native(&session, scope, id(7), id(5), deadline, "fresh")
            .unwrap();
        assert_eq!(fresh.command().id, id(5));
        assert_eq!(fresh.text(), "fresh");
    }
}
