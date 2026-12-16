//! One-shot channel text probe on an already admitted tsclient-rs 0.4.0 client.
//!
//! The caller owns consent, admission and teardown. Use a dedicated room with
//! only the two consenting participants and an independently verified roster.
//! Configure the SDK with its no-op logger and omit logging middleware. Disable
//! automatic reconnect and serialize this probe with room-changing operations.
//! Use one bridge per admitted client and abort it on any external scope loss.

use std::future::{Future, poll_fn};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use std::num::NonZeroU64;
use std::sync::Mutex;
use tokio::sync::oneshot;
use tokio::time::{self, Instant, MissedTickBehavior};
use ts6_session::ChannelId;
use ts6_session::chat::{MAX_TEXT_BYTES, Payload};
use ts6_session::control::{Context, Intent, SCHEMA, Target};
use ts6_session::{
    chat::{self, Chat, Incoming},
    control::{Control, Outcome, Phase},
    ports::{AudioSource, Clock, Transport},
    roster::MemberId,
};
use tsclient_rs::{
    AbortSignal, Client, ClientInfo, ClientStatus, ClientType, Event, TextMessageTarget, ViewStatus,
};
use zeroize::Zeroizing;

const ROOM_CHECK_INTERVAL: Duration = Duration::from_millis(50);

/// A separately verified UID and its current SDK client slot.
pub struct Member<'a> {
    pub slot: i32,
    pub uid: &'a str,
}

/// Explicit opt-in for one admitted connection and two known regular clients.
/// The owner supplies the SDK session number from admission and the matching
/// project Control context. Neither an event nor a nickname grants consent.
pub struct RoomConsent<'a> {
    pub context: Context,
    /// The mapping built during the same admission that populated Roster.
    pub identities: &'a std::collections::BTreeMap<String, MemberId>,
    pub sdk_session: u64,
    pub channel: ChannelId,
    pub local: Member<'a>,
    pub peer: Member<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Cancelled,
    Deadline,
    RoomChanged,
    ReceiveUsed,
    ReceiveClosed,
    Projection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    SendUsed,
    InvalidPayload,
    Stopped(Stop),
    Unconfirmed,
}

struct Scope<'a> {
    client: &'a Client,
    consent: RoomConsent<'a>,
    revision: u64,
    deadline: Instant,
    cancel: AbortSignal,
}

impl Scope<'_> {
    fn check(&self) -> Result<(), Stop> {
        if self.cancel.is_aborted() {
            return Err(Stop::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(Stop::Deadline);
        }
        let client = self.client;
        if self.consent.sdk_session == 0
            || client.status() != ClientStatus::Connected
            || client.session() != self.consent.sdk_session
            || client.view_status() != ViewStatus::Live
            || client.client_id() != self.consent.local.slot
            || client.channel_id() != self.consent.channel.get()
            || client.view_revision() != self.revision
        {
            return Err(Stop::RoomChanged);
        }
        Ok(())
    }

    async fn within<T>(&self, operation: impl Future<Output = T>) -> Result<T, Stop> {
        tokio::pin!(operation);
        let mut checks = time::interval(ROOM_CHECK_INTERVAL);
        checks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = self.cancel.wait_for_abort() => return Err(Stop::Cancelled),
                _ = time::sleep_until(self.deadline) => return Err(Stop::Deadline),
                _ = checks.tick() => self.check()?,
                result = poll_fn(|cx| {
                    if let Err(stop) = self.check() {
                        return Poll::Ready(Err(stop));
                    }
                    operation.as_mut().poll(cx).map(Ok)
                }) => {
                    let result = result?;
                    self.check()?;
                    return Ok(result);
                }
            }
        }
    }
}

struct Inbox {
    deadline: Instant,
    cancel: AbortSignal,
    peer_uid: Zeroizing<String>,
    sender: Mutex<Option<oneshot::Sender<Zeroizing<String>>>>,
}

impl Inbox {
    fn offer(&self, text: Zeroizing<String>) {
        if let Ok(mut slot) = self.sender.lock()
            && let Some(sender) = slot.take()
            && !self.cancel.is_aborted()
            && Instant::now() < self.deadline
        {
            let _ = sender.send(text);
        }
    }
}

pub struct ChannelText<'a> {
    scope: Scope<'a>,
    peer_member: MemberId,
    projection: chat::Scope,
    inbox: Option<(Arc<Inbox>, oneshot::Receiver<Zeroizing<String>>)>,
    send_used: bool,
}

impl<'a> ChannelText<'a> {
    /// Open separately from login, with an absolute Tokio deadline. A change
    /// to the SDK view revision invalidates the entire opt-in.
    pub fn open(
        client: &'a Client,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        chat: &mut Chat,
        consent: RoomConsent<'a>,
        deadline: Instant,
        cancel: AbortSignal,
    ) -> Result<Self, Stop> {
        let state = control.snapshot();
        if state.context != consent.context
            || state.view.phase != Phase::Ready
            || state.view.channel != Some(consent.channel)
            || state
                .view
                .movement
                .is_some_and(|r| r.outcome == Outcome::Pending)
            || client.uid() != consent.local.uid
        {
            return Err(Stop::RoomChanged);
        }
        let projection = chat.sync(control).map_err(|_| Stop::Projection)?;
        let scope = Scope {
            client,
            consent,
            revision: client.view_revision(),
            deadline,
            cancel,
        };
        scope.check()?;
        let RoomConsent {
            channel,
            local,
            peer,
            ..
        } = &scope.consent;
        let channel = channel.get();
        let members = client.clients_in(channel);
        let local_member = scope
            .consent
            .identities
            .get(local.uid)
            .ok_or(Stop::RoomChanged)?;
        let peer_member = *scope
            .consent
            .identities
            .get(peer.uid)
            .ok_or(Stop::RoomChanged)?;
        if *local_member == peer_member
            || local.slot == peer.slot
            || local.uid == peer.uid
            || members.len() != 2
            || !members
                .iter()
                .any(|info| matches_member(info, channel, local))
            || !members
                .iter()
                .any(|info| matches_member(info, channel, peer))
        {
            return Err(Stop::RoomChanged);
        }
        scope.check()?;
        // Subscribe before handing off a send so a fast reply cannot be lost.
        let (sender, receiver) = oneshot::channel();
        let inbox = Arc::new(Inbox {
            deadline,
            cancel: scope.cancel.clone(),
            peer_uid: Zeroizing::new(peer.uid.to_owned()),
            sender: Mutex::new(Some(sender)),
        });
        let weak_inbox = Arc::downgrade(&inbox);
        let peer_slot = peer.slot;
        client.on_text_message(Arc::new(move |event| {
            let Event::TextMessage(message) = event else {
                return;
            };
            let text = Zeroizing::new(message.message);
            let Some(inbox) = weak_inbox.upgrade() else {
                return;
            };
            if message.target_mode == i32::from(TextMessageTarget::Channel)
                && (message.target_id == 0 || message.target_id == channel)
                && message.invoker_id == peer_slot
                && message.invoker_uid == inbox.peer_uid.as_str()
                && !text.is_empty()
                && text.len() <= MAX_TEXT_BYTES
                && !text.contains('\0')
            {
                inbox.offer(text);
            }
        }));

        scope.check()?;
        Ok(Self {
            scope,
            peer_member,
            projection,
            inbox: Some((inbox, receiver)),
            send_used: false,
        })
    }

    /// Project exactly one verified peer event into the original Chat placement.
    /// Sequence comes from the serialized project feed. Never infer an echo.
    pub async fn receive_once(
        &mut self,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        chat: &mut Chat,
        sequence: NonZeroU64,
    ) -> Result<(), Stop> {
        let (_hold, receiver) = self.inbox.take().ok_or(Stop::ReceiveUsed)?;
        let text = self
            .scope
            .within(receiver)
            .await?
            .map_err(|_| Stop::ReceiveClosed)?;
        chat.receive(
            control,
            self.projection,
            sequence,
            Incoming {
                sender: self.peer_member.0,
                recipient: Target::Channel(self.scope.consent.channel),
                text: text.as_str(),
                echo: None,
            },
        )
        .map_err(|_| Stop::Projection)
    }

    /// Calling this method is the explicit send opt-in. Supply the exact
    /// payload taken during the project's synchronous Chat enqueue.
    /// Success means SDK handoff only. Once attempted, an error may leave the
    /// outcome unknown. The bridge never submits a second command.
    pub async fn send_once(
        &mut self,
        control: &mut Control<impl Transport, impl AudioSource, impl Clock>,
        chat: &mut Chat,
        payload: Payload,
    ) -> Result<(), SendError> {
        if self.send_used {
            return Err(SendError::SendUsed);
        }
        self.scope.check().map_err(SendError::Stopped)?;
        let command = payload.command();
        control.tick();
        if !control
            .snapshot()
            .view
            .message
            .is_some_and(|r| r.command == command && r.outcome == Outcome::Pending)
            || chat.sync(control) != Ok(self.projection)
            || !chat.can_send_channel(self.projection)
            || command.schema != SCHEMA
            || command.context != self.scope.consent.context
            || !matches!(
                command.intent,
                Intent::Send { target: Target::Channel(channel), .. }
                    if channel == self.scope.consent.channel
            )
        {
            return Err(SendError::InvalidPayload);
        }
        let text = payload.text();
        let line = channel_command(text)?;
        drop(payload);
        self.scope.check().map_err(SendError::Stopped)?;
        self.send_used = true;

        // The SDK acknowledgement helpers can resubmit after flood refusal.
        // This call hands off once, without waiting for a server command result.
        let send = self.scope.client.send_command_no_wait(line.as_str());
        tokio::pin!(send);
        match self
            .scope
            .within(poll_fn(|cx| {
                // The SDK throttle may suspend. Expire a due receipt before each poll.
                control.tick();
                if !control
                    .snapshot()
                    .view
                    .message
                    .is_some_and(|r| r.command == command && r.outcome == Outcome::Pending)
                {
                    return Poll::Ready(Err(tsclient_rs::Error::NotConnected));
                }
                if self.scope.check().is_err() {
                    return Poll::Ready(Err(tsclient_rs::Error::NotConnected));
                }
                send.as_mut().poll(cx)
            }))
            .await
        {
            Ok(Ok(())) => Ok(()),
            _ => Err(SendError::Unconfirmed),
        }
    }
}

fn matches_member(info: &ClientInfo, channel: u64, member: &Member<'_>) -> bool {
    member.slot > 0
        && !member.uid.is_empty()
        && info.id == member.slot
        && info.channel_id == channel
        && info.r#type == i32::from(ClientType::Voice)
        && info.uid.as_deref() == Some(member.uid)
}
fn channel_command(text: &str) -> Result<Zeroizing<String>, SendError> {
    if text.is_empty()
        || text.len() > MAX_TEXT_BYTES
        || text.chars().any(|ch| {
            ch.is_control() && !matches!(ch, '\x07' | '\x08' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
        })
    {
        return Err(SendError::InvalidPayload);
    }

    let escaped = Zeroizing::new(tsclient_rs::escape(text).0);
    let line = Zeroizing::new(format!(
        "sendtextmessage targetmode=2 msg={}",
        escaped.as_str()
    ));
    drop(escaped);

    Ok(line)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expired_or_cancelled_inbox_drops_late_text() {
        for cancel_first in [true, false] {
            let cancel = AbortSignal::new();
            let deadline = if cancel_first {
                cancel.abort();
                Instant::now() + Duration::from_secs(30)
            } else {
                Instant::now()
            };
            let (sender, mut rx) = oneshot::channel();
            let inbox = Inbox {
                cancel,
                deadline,
                peer_uid: Zeroizing::new(String::new()),
                sender: Mutex::new(Some(sender)),
            };
            inbox.offer(Zeroizing::new("late".to_owned()));
            assert!(matches!(
                rx.try_recv(),
                Err(oneshot::error::TryRecvError::Closed)
            ));
        }
    }

    #[test]
    fn channel_text_cannot_add_a_command_or_another_target() {
        assert_eq!(
            channel_command("A |targetmode=3\nB\\").unwrap().as_str(),
            r"sendtextmessage targetmode=2 msg=A\s\ptargetmode=3\nB\\"
        );
        for text in ["", "\0", "\u{1b}", &"x".repeat(MAX_TEXT_BYTES + 1)] {
            assert!(matches!(
                channel_command(text),
                Err(SendError::InvalidPayload)
            ));
        }
    }
}
