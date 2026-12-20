//! Opt-in classic chat. Give the transport a clone of [Payloads] before opening
//! the session. It must take the exact command's text during enqueue and verify
//! the route again before transmission. See [Payloads] for the handoff contract.
//!
//! Read [Session::chat_view] after feeding chat events and handling control
//! changes, or poll it while displaying chat. Chat-only changes (membership,
//! incoming messages, drafts and local results) do not advance the control
//! cursor or wake a batch wait. Two reads at the same cursor can differ.
//! Keep the original [Scope] with each registered feed and composition action.
//! The feed has its own dense sequence per epoch, independent of control.
//!
//! Views contain up to [MAX_HISTORY] messages, [MAX_ATTEMPTS] unhandled sends
//! and [MAX_HISTORY] accepted sends awaiting echo. Each text is at most
//! [MAX_TEXT_BYTES] UTF-8 bytes. Text is for display only and omitted from
//! Debug. Retained entries carry their original context across reconnect.
//! Shutdown discards chat, including drafts. [Session::recover] still provides
//! the final control receipts without text. Handle [Error::HandoffUncertain]
//! immediately, since it has no control receipt and can coincide with shutdown.

use super::{Context, Cursor, Error as ControlError, Owner, Receipt, ReceiptId, Session, State};
use std::fmt;
use std::num::NonZeroU64 as Id;
use ts6_session::chat::wire;
use ts6_session::chat::{self, Chat};
use ts6_session::control::{Control, Target};
use ts6_session::ports::{AudioSource, Clock, Transport};
use ts6_session::roster::Roster;

pub use ts6_session::chat::{
    Error, Incoming, Membership, Payloads, Peer, Scope, TextAccess, TextDestination, MAX_ATTEMPTS,
    MAX_DRAFTS, MAX_HISTORY, MAX_PEERS, MAX_TEXT_BYTES,
};
pub use wire::{
    AuthenticatedNotification, ChannelRoute, Error as ChannelTextError, RosterChannelNotification,
};

#[cfg(test)]
mod wire_tests;

#[derive(Debug)]
pub struct View {
    pub scope: Scope,
    pub messages: Vec<Message>,
    pub attempts: Vec<Attempt>,
    pub accepted_without_echo: Vec<Attempt>,
}

pub struct Message {
    pub context: Context,
    pub sequence: Id,
    pub sender: Id,
    pub conversation: Target,
    pub echo: Option<ReceiptId>,
    pub text: String,
}

impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message").finish_non_exhaustive()
    }
}

pub struct Attempt {
    /// Projected send state. A handoff failure can be uncertain without a
    /// corresponding terminal control receipt.
    pub receipt: Receipt,
    pub echo_sequence: Option<Id>,
    pub text: String,
}

impl fmt::Debug for Attempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Attempt")
            .field("outcome", &self.receipt.outcome)
            .finish_non_exhaustive()
    }
}

impl From<&chat::Attempt> for Attempt {
    fn from(attempt: &chat::Attempt) -> Self {
        Self {
            receipt: Receipt {
                command: attempt.payload().command(),
                outcome: attempt.outcome(),
            },
            echo_sequence: attempt.echo_sequence(),
            text: attempt.payload().text().to_owned(),
        }
    }
}

// Reconnect and receipt consumption only perform control operations.
pub(super) fn control_error(error: Error) -> ControlError {
    match error {
        Error::Control(error) => error,
        _ => unreachable!("unexpected chat validation during a control operation"),
    }
}

impl<T: Transport, A: AudioSource, C: Clock> Session<T, A, C> {
    /// Attach once. Existing control-only users can continue using raw sends
    /// until this point. Enabling chat never replaces an existing projection.
    pub fn enable_chat(&self, payloads: Payloads) -> Result<(), ControlError> {
        let mut state = self.lock();
        let State { owner, chat, .. } = &mut *state;
        let Owner::Open(control) = owner else {
            return Err(ControlError::Closed);
        };
        if chat.is_some() {
            return Err(ControlError::Busy);
        }
        *chat = Some(Box::new(Chat::new(control, payloads)));
        Ok(())
    }

    fn with_chat<R>(
        &self,
        apply: impl FnOnce(&mut Chat, &mut Control<T, A, C>) -> Result<R, Error>,
    ) -> Result<R, Error> {
        self.change_with_chat(|control, chat| {
            apply(chat.ok_or(ControlError::Unsupported)?, control)
        })
    }

    /// Sample one settled channel and its send permission under the Session lock.
    /// Returns `None` when chat or settled placement is unavailable.
    /// Serialize route publication with placement and membership changes. Sample
    /// between Session operations, before driving the connection. Synchronous
    /// transport callbacks must read the published sample to avoid reentry.
    pub fn channel_text_route(&self) -> Option<ChannelRoute> {
        let mut state = self.lock();
        let State { owner, chat, .. } = &mut *state;
        let Owner::Open(control) = owner else {
            return None;
        };
        ChannelRoute::capture(chat.as_deref_mut()?, control)
    }

    /// Copy the current projection atomically. Retry a stale cursor with a
    /// fresh snapshot. A move or loss invalidates the previous scope.
    pub fn chat_view(&self, cursor: Cursor) -> Result<View, Error> {
        self.with_chat(|chat, control| {
            if cursor != control.snapshot().cursor() {
                return Err(ControlError::Stale.into());
            }
            Ok(View {
                scope: chat.sync(control)?,
                messages: chat
                    .history()
                    .map(|message| Message {
                        context: message.context(),
                        sequence: message.sequence(),
                        sender: message.sender(),
                        conversation: message.conversation(),
                        echo: message.echo(),
                        text: message.text().to_owned(),
                    })
                    .collect(),
                attempts: chat.attempts().map(Attempt::from).collect(),
                accepted_without_echo: chat.accepted_without_echo().map(Attempt::from).collect(),
            })
        })
    }

    /// Sample classic text access in the supplied chat scope. Keep the exact
    /// selection and scope when composing. Send admission checks them again.
    pub fn text_destination(&self, scope: Scope, target: Target) -> Result<TextDestination, Error> {
        let state = self.lock();
        let Owner::Open(control) = &state.owner else {
            return Err(ControlError::Closed.into());
        };
        let chat = state.chat.as_deref().ok_or(ControlError::Unsupported)?;
        chat.text_destination(control, scope, target)
    }

    pub fn replace_chat_membership(
        &self,
        scope: Scope,
        sequence: Id,
        membership: Membership<'_>,
    ) -> Result<(), Error> {
        self.with_chat(|chat, control| {
            chat.replace_membership(control, scope, sequence, membership)
        })
    }

    pub fn invalidate_chat_membership(&self, scope: Scope, sequence: Id) -> Result<(), Error> {
        self.with_chat(|chat, control| chat.invalidate_membership(control, scope, sequence))
    }

    pub fn receive_chat(
        &self,
        scope: Scope,
        sequence: Id,
        incoming: Incoming<'_>,
    ) -> Result<(), Error> {
        self.with_chat(|chat, control| chat.receive(control, scope, sequence, incoming))
    }

    /// Deliver authenticated channel text with its original Chat scope,
    /// sequence and enter-view stamp. Chat membership must be supplied separately.
    pub fn receive_roster_channel_text(
        &self,
        event: RosterChannelNotification<'_>,
    ) -> Result<(), ChannelTextError> {
        let mut state = self.lock();
        let State {
            owner,
            chat,
            roster,
            ..
        } = &mut *state;
        let Owner::Open(control) = owner else {
            return Err(ChannelTextError::Chat(ControlError::Closed.into()));
        };
        let chat = chat
            .as_deref_mut()
            .ok_or(ChannelTextError::Chat(ControlError::Unsupported.into()))?;
        // Missing roster evidence still goes through the ordered Chat feed.
        let mut empty_roster;
        let roster = match roster {
            Some(roster) => roster,
            None => {
                empty_roster = Roster::new(control);
                &mut empty_roster
            }
        };
        wire::receive_roster_channel_text(chat, control, roster, event)
    }

    /// Create one of at most [MAX_DRAFTS] single-use, placement-bound drafts.
    pub fn draft_chat(&self, scope: Scope, target: Target, text: &str) -> Result<Id, Error> {
        self.with_chat(|chat, control| chat.draft(control, scope, target, text))
    }

    pub fn discard_chat_draft(&self, draft: Id) -> Result<bool, Error> {
        self.with_chat(|chat, _| Ok(chat.discard_draft(draft)))
    }

    /// Success means local admission only. Handle the result in [View::attempts] and
    /// release by exact identity via [crate::Subscriber::acknowledge_receipt].
    /// Never replay a send after [Error::HandoffUncertain].
    pub fn send_chat(&self, draft: Id, request: Id) -> Result<ReceiptId, Error> {
        self.with_chat(|chat, control| chat.send(control, draft, request))
    }
}
