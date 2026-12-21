//! Opt-in channel exchange on the admitted, capture-closed local session.

mod control;
mod interactive;
pub(crate) use control::bind_pair;
pub use control::{
    ChatCaller, ChatControlError, ChatOwner, ChatReady, ChatReception, chat_control,
};
pub use interactive::{
    InteractiveChatCaller, InteractiveChatError, InteractiveChatPlan, InteractiveSendOutcome,
    run_interactive_chat,
};
pub(crate) use interactive::{cancel_on_drop, run_interactive_chat_with_setup};

use super::*;
use crate::text::{Member, PairError, PairPlan, PairResult, PairSide, RoomConsent, Stop};
use tsclient_rs::AbortSignal;
use zeroize::Zeroizing;

pub struct ChatPair<'a> {
    pub side: PairSide,
    /// Independently confirmed by the isolated lab owner, never selected by name.
    pub peer: Member<'a>,
    pub deadline: Instant,
    pub cancel: AbortSignal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatError {
    Admission(Error),
    Exchange(PairError),
}

impl From<Error> for ChatError {
    fn from(error: Error) -> Self {
        Self::Admission(error)
    }
}

impl ChatPair<'_> {
    /// The owner keeps polling through retirement. Cancel via the shared signal.
    /// Only release the send barrier after both endpoint grants and the explicit
    /// request for this attempt. Keep the SDK connected until both results arrive.
    pub async fn run(
        self,
        placement: &Placement<'_>,
        handle: Id,
        ready: impl AsyncFnOnce(MutedSnapshot, i64) -> Result<(), Stop>,
    ) -> Result<PairResult, ChatError> {
        if self.cancel.is_aborted()
            || Instant::now() >= self.deadline
            || !placement.current_muted_loopback()
        {
            return Err(Error::Scope.into());
        }
        let client = placement.client();
        let (mut view, peer_handle) = project_pair(placement, handle, self.peer)?;
        let names = std::mem::take(&mut view.names);
        let active = &view.active;
        let scope = Scope { active, placement };
        let uid = Zeroizing::new(client.uid());
        let outbox = Outbox::default();
        let quit = Cell::new(false);
        let session = scope.open(&quit, Some(&outbox))?;
        let result = async {
            let (context, muted) = install_pair(&session, &outbox, &view, names, peer_handle)?;
            let plan = PairPlan {
                side: self.side,
                consent: room_consent(&view, context, &uid, self.peer),
                revision: active.revision,
                first_sequence: Id::MIN,
                request: Id::MIN,
                deadline: self.deadline,
            };
            let barrier = async {
                if !scope.current() {
                    return Err(Stop::RoomChanged);
                }
                ready(muted, peer_handle).await?;
                scope.current().then_some(()).ok_or(Stop::RoomChanged)
            };
            let result = plan
                .exchange(client, &session, &outbox, self.cancel.clone(), barrier)
                .await
                .map_err(ChatError::Exchange)?;
            if self.cancel.is_aborted() || !scope.current() || Instant::now() >= self.deadline {
                return Err(Error::Scope.into());
            }
            Ok(result)
        }
        .await;
        native::retire(session, || quit.get()).await?;
        result
    }
}

fn project_pair<'a>(
    placement: &Placement<'a>,
    handle: Id,
    peer: Member<'_>,
) -> Result<(Projection<'a>, i64), Error> {
    let view = project(placement.client(), handle).map_err(|_| Error::Scope)?;
    let peer = view.uids.get(peer.uid).ok_or(Error::Roster)?;
    let peer_handle = number(peer.0)?;
    Ok((view, peer_handle))
}

fn install_pair(
    session: &MutedSession<'_>,
    outbox: &Outbox,
    view: &Projection<'_>,
    names: BTreeMap<Id, roster::DisplayName>,
    peer_handle: i64,
) -> Result<(Context, MutedSnapshot), Error> {
    install(session, &view.rooms, view.local, &view.members)?;
    session
        .enable_chat(outbox.payloads())
        .map_err(|_| Error::Scope)?;
    let pinned = session.snapshot();
    let snapshot = native::read(session, pinned, view.local)?;
    let labels = RoomNames {
        cursor: pinned.cursor(),
        names,
    };
    let mute = view
        .active
        .client
        .self_client()
        .and_then(|me| me.input_muted);
    let mut muted = named(snapshot, &labels, mute)?;
    if !approved_pair(&mut muted, peer_handle, view.incomplete_room) {
        return Err(Error::Roster);
    }
    Ok((pinned.context, muted))
}

fn room_consent<'a>(
    view: &'a Projection<'_>,
    context: Context,
    local_uid: &'a str,
    peer: Member<'a>,
) -> RoomConsent<'a> {
    RoomConsent {
        context,
        identities: &view.uids,
        sdk_session: view.active.scope.epoch.get(),
        channel: view.active.room,
        local: Member {
            slot: view.active.own,
            uid: local_uid,
        },
        peer,
    }
}

// Keep the full roster in Session. The paired readiness signal only needs
// occupants of this channel, including any third party that must veto it.
fn approved_pair(view: &mut MutedSnapshot, peer: i64, incomplete_room: bool) -> bool {
    view.members.retain(|member| member.channel == view.channel);
    !incomplete_room
        && peer != view.local
        && view.members.len() == 2
        && view.members.iter().any(|member| member.id == view.local)
        && view.members.iter().any(|member| member.id == peer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_two_verified_occupants_are_exposed_to_the_pair() {
        let member = |id, channel| VisibleMember {
            id,
            channel,
            name: "synthetic".into(),
        };
        let mut view = MutedSnapshot {
            rooms: vec![],
            members: vec![member(1, 10), member(2, 10), member(3, 11)],
            local: 1,
            channel: 10,
            muted: true,
        };
        assert!(approved_pair(&mut view, 2, false));
        assert_eq!(view.members.len(), 2);
        assert!(!approved_pair(&mut view, 1, false));
        assert!(!approved_pair(&mut view, 3, false));
        assert!(!approved_pair(&mut view, 2, true));
        view.members.push(member(3, 10));
        assert!(!approved_pair(&mut view, 2, false));
        view.members.remove(0);
        assert!(!approved_pair(&mut view, 2, false));
    }
}
