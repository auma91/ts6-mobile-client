//! Optional private check in a dedicated room with a consenting official peer.
//! Never activated by the login-only command. The operator supplies the
//! agreed room, stable peer UID and fresh check word over the private pipe.
//! Incoming content, credentials and identifiers are never echoed or logged.
use super::*;
use std::{cell::Cell, collections::BTreeMap};
use ts6_session::{
    chat::{Chat, Membership, Payload, Payloads, Peer},
    control::{Capability, Command, Control, Error as Denied, Evidence, Intent, SCHEMA, Target},
    ports::{AudioSource, Clock, Transport},
    roster::MemberId,
};
use windows_compat::text::{ChannelText, Member, RoomConsent};

type Id = NonZeroU64;
type Login = (SocketAddr, Zeroizing<String>);
const CHANNEL_PERMISSION: &str = "b_client_channel_textmessage_send";
const REPLY: &str = "TS6 test reply";

pub(super) struct Plan<'a> {
    pub(super) lab: Option<lab::Step<'a>>,
    room: Id,
    pub(super) peer: Zeroizing<String>,
    expected: Zeroizing<String>,
}

// The first three lines exist only for the opt-in channel check. Never fall
// back to the two-field login parser if a channel plan is incomplete.
pub(super) fn input(input: impl Read, chat: bool) -> Option<(Login, Option<Plan<'static>>)> {
    if !chat {
        return read(input).map(|login| (login, None));
    }
    let mut record = Zeroizing::new(String::with_capacity(2305));
    input.take(2305).read_to_string(&mut record).ok()?;
    if record.len() > 2304 {
        return None;
    }
    let mut lines = record.splitn(4, '\n');
    let room = lines.next()?.parse::<Id>().ok()?;
    let uid = lines.next()?;
    let word = lines.next()?;
    if uid.is_empty()
        || uid.len() > 128
        || !uid.bytes().all(|b| b.is_ascii_graphic())
        || !(8..=32).contains(&word.len())
        || !word.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    let login = read(lines.next()?.as_bytes())?;
    Some((
        login,
        Some(Plan {
            lab: None,
            room,
            peer: Zeroizing::new(uid.to_owned()),
            expected: Zeroizing::new(format!("TS6 check {word}")),
        }),
    ))
}

#[derive(Default)]
pub(super) struct Outbox {
    payloads: Payloads,
    armed: Cell<Option<Command>>,
    payload: Cell<Option<Payload>>,
}
impl Outbox {
    pub(super) fn accept(&self, cmd: Command) -> Result<(), Denied> {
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

    fn reply(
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
        self.armed.set(Some(command));
        let result = chat.send(app, draft, command.id);
        self.armed.set(None);
        let payload = self.payload.take();
        result.map_err(|_| "chat_rejected")?;
        payload
            .filter(|p| p.command() == command && p.text() == text)
            .ok_or("chat_handoff")
    }
}

impl<'a> Plan<'a> {
    pub(super) fn paired(room: Id, peer: String, expected: String, step: lab::Step<'a>) -> Self {
        Self {
            room,
            peer: Zeroizing::new(peer),
            expected: Zeroizing::new(expected),
            lab: Some(step),
        }
    }

    pub(super) async fn exchange(
        mut self,
        client: &Client,
        app: &mut Control<impl Transport, impl AudioSource, impl Clock>,
        identities: &BTreeMap<String, MemberId>,
        outbox: &Outbox,
        deadline: tokio::time::Instant,
    ) -> Run {
        let revision = client.view_revision();
        let session = client.session();
        let local_uid = Zeroizing::new(client.uid());
        let local = *identities.get(local_uid.as_str()).ok_or("chat_self")?;
        let peer = *identities.get(self.peer.as_str()).ok_or("chat_peer")?;
        let room = self.room;
        let state = app.snapshot();
        let rows = client.clients_in(room.get());
        if rows.len() != 2
            || state.view.channel != Some(room)
            || client.channel_id() != room.get()
            || state.view.microphone_open
            || state.view.mic_allowed
        {
            return Err("chat_room");
        }
        let peer_slot = rows
            .iter()
            .find(|c| c.uid.as_deref() == Some(self.peer.as_str()))
            .ok_or("chat_peer")?
            .id;
        let mut chat = Chat::new(app, outbox.payloads.clone());
        let consent = RoomConsent {
            context: state.context,
            identities,
            sdk_session: session,
            channel: room,
            local: Member {
                slot: client.client_id(),
                uid: &local_uid,
            },
            peer: Member {
                slot: peer_slot,
                uid: &self.peer,
            },
        };
        // Permission notifications do not necessarily change the view revision.
        let cancel = self
            .lab
            .as_ref()
            .map(|leg| leg.pair.cancellation())
            .unwrap_or_else(AbortSignal::new);
        let revoke = cancel.clone();
        client.on_own_permissions_changed(Arc::new(move |_| revoke.abort()));
        let mut bridge = ChannelText::open(client, app, &mut chat, consent, deadline, cancel)
            .map_err(|_| "chat_consent")?;
        if revision != client.view_revision() {
            return Err("chat_changed");
        }
        // Require an effective server grant. A local opt-in is not permission.
        let permission = client
            .get_own_permission(CHANNEL_PERMISSION)
            .await
            .map_err(|_| "chat_permission")?;
        if permission.name != CHANNEL_PERMISSION
            || permission.value != 1
            || client.view_revision() != revision
        {
            return Err("chat_permission");
        }
        let scope = chat.sync(app).map_err(|_| "chat_scope")?;
        chat.replace_membership(
            app,
            scope,
            Id::MIN,
            Membership {
                local: local.0,
                peers: &[Peer {
                    uid: peer.0,
                    channel: Some(room),
                    send_private: Capability::Unknown,
                }],
                send_server: Capability::Unknown,
                send_channel: Capability::Available(Evidence::ServerPermissions),
            },
        )
        .map_err(|_| "chat_membership")?;
        // Official-peer mode waits for its challenge. Paired mode arms both
        // inboxes and checks both grants before either project owner sends.
        let outbound = match self.lab.take() {
            Some(step) => Some(step.ready().await?),
            None => None,
        };
        let first = outbound.is_some();
        for sending in [first, !first] {
            if sending {
                if deadline.saturating_duration_since(tokio::time::Instant::now())
                    < Duration::from_secs(1)
                    || !client
                        .self_client()
                        .is_some_and(|c| c.input_muted == Some(true))
                {
                    return Err("chat_scope");
                }
                let payload = outbox.reply(
                    &mut chat,
                    app,
                    room,
                    outbound.as_ref().map_or(REPLY, |s| s.as_str()),
                )?;
                bridge
                    .send_once(app, &mut chat, payload)
                    .await
                    .map_err(|_| "chat_unconfirmed")?;
                println!("text_handed_off=true peer_receipt=unconfirmed");
            } else {
                println!("channel_inbox=true");
                bridge
                    .receive_once(app, &mut chat, Id::new(2).unwrap())
                    .await
                    .map_err(|_| "chat_receive")?;
                if !chat.history().last().is_some_and(|m| {
                    m.sender() == peer.0
                        && m.conversation() == Target::Channel(room)
                        && m.text() == self.expected.as_str()
                }) {
                    return Err("chat_mismatch");
                }
                println!("project_text_received=true");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordinary_login_cannot_arm_a_reply() {
        let login = b"192.0.2.2:9987\nexample";
        assert!(matches!(input(&login[..], false), Some((_, None))));
        assert!(input(&login[..], true).is_none());
        let scoped = b"1\nexample-peer\nTEST1234\n192.0.2.2:9987\nexample";
        assert!(input(&scoped[..], false).is_none());
        assert!(matches!(input(&scoped[..], true), Some((_, Some(_)))));
        for invalid in [
            "0\npeer\nTEST1234",
            "1\n\nTEST1234",
            "1\npeer\nX",
            "1\npeer\nA|B23456",
        ] {
            assert!(
                input(
                    format!("{invalid}\n192.0.2.2:9987\nexample").as_bytes(),
                    true
                )
                .is_none()
            );
        }
    }
}
