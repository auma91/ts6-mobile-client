//! Server-confirmed roster observations for a single [Session].
//!
//! Feed observations with their original [Stamp], captured after any related
//! control updates. Establish a baseline during driver admission or with
//! [Session::replace_roster], then use consecutive sequence numbers with
//! [Session::apply_roster].
//! Each admitted context has an independent sequence. After reconnect,
//! establish a fresh baseline for the newly issued context.
//!
//! Read [Session::roster_snapshot] explicitly after feeding observations
//! or processing control changes. Roster-only changes leave the control
//! cursor unchanged and do not wake a batch wait, so two reads at the
//! same cursor can have different membership. Discard cached views on
//! loss, close, or reconnect. A completed [EnterViewBatch] also supplies
//! scoped sender identity evidence for wire channel text. Chat authorization
//! continues to use its own feed, and talk capability comes from Control.

use super::{Cursor, Owner, Room, Session, State};
use std::cell::RefCell;
use ts6_session::control::{Capability, Control, Phase};
use ts6_session::ports::{AudioSource, Clock, Transport};
use ts6_session::roster::Roster;
use ts6_session::transport::welcome::members::{self, Admitted, Completed};
use ts6_session::transport::{Backend, Driver};
use ts6_session::ChannelId;

pub use ts6_session::roster::decoder::{EnterViewBatch, EnterViewCommand, Error as EnterViewError};
pub use ts6_session::roster::{
    DisplayName, Error, Member, MemberId, Stamp, TalkPower, Update, MAX_MEMBERS, MAX_NAME_BYTES,
};

/// Optional one-use evidence and trusted identity mapping for this connection.
/// Keep the decoder alive through admission. The lookup runs synchronously
/// with the driver borrowed and must not reenter the session.
pub struct WelcomeMembers<F> {
    pub completed: Option<Completed>,
    pub local: MemberId,
    pub lookup: F,
}

/// Channel admission succeeded. Only a published baseline supplies slot evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WelcomeOutcome {
    Published(Stamp),
    /// No eligible completion reached the issued context. Membership is unknown.
    ChannelOnly,
    /// Publication failed after binding. Membership remains unknown.
    Rejected(members::Error),
}

pub(super) fn publish_welcome<B: Backend, D: Clock, A: AudioSource, C: Clock>(
    driver: &RefCell<Driver<B, D>>,
    control: &Control<&RefCell<Driver<B, D>>, A, C>,
    roster: &mut Option<Roster>,
    admitted: Option<Admitted>,
    local: MemberId,
    lookup: impl FnMut(&str) -> Option<MemberId>,
) -> WelcomeOutcome {
    let Some(admitted) = admitted else {
        return WelcomeOutcome::ChannelOnly;
    };
    // Retain the roster's sequence watermark even when it rejects the batch.
    let fresh = roster.insert(Roster::new(control));
    match admitted.publish(driver, control, fresh, local, lookup) {
        Ok(stamp) => WelcomeOutcome::Published(stamp),
        Err(error) => WelcomeOutcome::Rejected(error),
    }
}

/// An owned view of the confirmed placement, talk capability and roster.
#[derive(Debug)]
pub struct Snapshot {
    pub cursor: Cursor,
    pub channel: ChannelId,
    /// The local user's effective talk capability from Control permissions.
    pub talk: Capability,
    /// Up to 4096 rooms in parent-first order. None means the tree is
    /// unsynchronized or disagrees with the confirmed placement. See
    /// [Session::named_tree] for optional room names.
    pub rooms: Option<Vec<Room>>,
    /// None means membership is unsynchronized.
    pub membership: Option<Membership>,
}

#[derive(Debug)]
pub struct Membership {
    /// The most recent applied observation in this context.
    pub sequence: u64,
    pub local: MemberId,
    /// Up to [MAX_MEMBERS] visible rows in member ID order. Names are at most
    /// [MAX_NAME_BYTES] UTF-8 bytes and are redacted in Debug output.
    /// The server may report only a subset of occupants.
    pub members: Vec<Member>,
}

impl<T: Transport, A: AudioSource, C: Clock> Session<T, A, C> {
    /// Copy the current roster under the session lock, within the core tree
    /// and member limits. Retry a stale cursor with a fresh control snapshot.
    /// During link loss this returns [Error::NotReady]. Once shutdown starts
    /// it returns [Error::Closed].
    pub fn roster_snapshot(&self, cursor: Cursor) -> Result<Snapshot, Error> {
        self.with_roster(|roster, control| {
            if cursor != control.snapshot().cursor() {
                return Err(Error::Stale);
            }
            let view = roster.snapshot(control)?;
            Ok(Snapshot {
                cursor: view.cursor,
                channel: view.channel,
                talk: view.talk,
                rooms: view.rooms.map(<[Room]>::to_vec),
                membership: view.membership.map(|membership| Membership {
                    sequence: membership.sequence,
                    local: membership.local,
                    members: membership.members.values().cloned().collect(),
                }),
            })
        })?
    }

    /// Install a full baseline of the adapter's visible members, including
    /// the local member at the confirmed placement. A rejected in-scope
    /// observation can invalidate membership and require a newer baseline.
    pub fn replace_roster(
        &self,
        stamp: Stamp,
        local: MemberId,
        members: &[Member],
    ) -> Result<(), Error> {
        self.with_roster(|roster, control| roster.replace(control, stamp, local, members))?
    }

    /// Install a completed authenticated enter view using the original batch
    /// stamp and the adapter's trusted lookup of decoded UIDs. The iterator
    /// and lookup run under the Session lock and must not reenter it.
    pub fn replace_roster_from_enter_view<'a>(
        &self,
        batch: EnterViewBatch,
        commands: impl IntoIterator<Item = EnterViewCommand<'a>>,
        lookup: impl FnMut(&str) -> Option<MemberId>,
    ) -> Result<(), EnterViewError> {
        self.with_roster(|roster, control| {
            roster.replace_from_enter_view(control, batch, commands, lookup)
        })
        .map_err(EnterViewError::Roster)?
    }

    /// Apply the next stamped observation. A gap or malformed update
    /// invalidates membership and requires a newer baseline.
    pub fn apply_roster(&self, stamp: Stamp, update: Update) -> Result<(), Error> {
        self.with_roster(|roster, control| roster.apply(control, stamp, update))?
    }

    fn with_roster<R>(
        &self,
        apply: impl FnOnce(&mut Roster, &Control<T, A, C>) -> R,
    ) -> Result<R, Error> {
        let mut state = self.lock();
        let State { owner, roster, .. } = &mut *state;
        let Owner::Open(control) = owner else {
            return Err(Error::Closed);
        };
        if control.snapshot().view.phase != Phase::Ready {
            return Err(Error::NotReady);
        }
        Ok(apply(
            roster.get_or_insert_with(|| Roster::new(control)),
            control,
        ))
    }
}
