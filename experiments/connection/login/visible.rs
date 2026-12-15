//! Display-only count of regular occupants observed during login.

use super::{Current, Error, Login, Port};
use std::{collections::BTreeSet, num::NonZeroU64};
use ts6_peer_proof::Ts6Self;
use ts6_session::{
    roster::{MemberId, MAX_MEMBERS},
    transport::welcome::members::ObservedOccupants,
    ChannelId,
};

const LOCAL_MEMBER: MemberId = MemberId(NonZeroU64::MIN);

/// A partial observation for display only. It conveys no member authority.
#[derive(Debug, PartialEq, Eq)]
pub struct VisibleRoom {
    pub channel: ChannelId,
    pub sequence: NonZeroU64,
    pub observed_others: usize,
}

impl<P: Port, A: FnMut() -> Option<Current>> Login<P, A> {
    /// Use the disposable self proof for this login's identity. Discard the
    /// sample when new input arrives or the setup is lost. `None` means the
    /// observation is unavailable.
    pub fn visible_room(&mut self, expected: &Ts6Self) -> Result<Option<VisibleRoom>, Error> {
        self.observed_occupants(LOCAL_MEMBER, visible_lookup(|uid| expected.matches(uid)))
            .map(|sample| sample.map(project_room))
    }
}

fn visible_lookup(matches_self: impl Fn(&str) -> bool) -> impl FnMut(&str) -> Option<MemberId> {
    let mut seen = BTreeSet::<Box<str>>::new();
    // The decoder bounds UID bytes and verifies that only LOCAL_MEMBER may
    // occupy the assigned slot, in both directions. The closure and its UIDs
    // live only for this projection.
    move |uid| {
        if seen.len() >= MAX_MEMBERS || !seen.insert(uid.into()) {
            return None;
        }
        if matches_self(uid) {
            return Some(LOCAL_MEMBER);
        }
        // IDs above 1 follow the count of distinct UIDs, independent of slots.
        NonZeroU64::new(seen.len() as u64 + 1).map(MemberId)
    }
}

fn project_room(sample: ObservedOccupants) -> VisibleRoom {
    VisibleRoom {
        channel: sample.channel,
        sequence: sample.sequence,
        observed_others: sample.occupants.iter().filter(|row| !row.is_local).count(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, net::SocketAddr, task::Poll};
    use ts6_session::{
        control::{Command, Context, Error as ControlError},
        ports::{mock::FakeClock, KeyPort},
        transport::{
            welcome::Welcome, Attempt, AuthenticatedPeer, Authentication, Backend, Driver, Event,
            Failure, FailureOrigin, Frame, KeyRequest, PeerFingerprint, SetupToken, VerifiedPeer,
        },
    };

    const SELF_ROW: &str = r"clid=7 ctid=4 client_nickname=Sample client_type=0 client_unique_identifier=fixture\/self=";
    const PEER_ROW: &str =
        "clid=8 ctid=4 client_nickname=Sample client_type=0 client_unique_identifier=peer-one=";
    const TREE: &str =
        "channellist cid=4 cpid=0 channel_order=0 channel_name=Lobby channel_flag_password=0\
        |cid=5 cpid=0 channel_order=4 channel_name=Next channel_flag_password=0";

    fn id(value: u64) -> NonZeroU64 {
        NonZeroU64::new(value).unwrap()
    }

    struct TokenFixture<'a> {
        endpoint: SocketAddr,
        token: &'a Cell<Option<SetupToken>>,
    }

    impl Backend for TokenFixture<'_> {
        type Resolution = Attempt;
        type Connection = (NonZeroU64, SocketAddr);
        type Request = ();

        fn resolve(&mut self, attempt: Attempt, _: u64) -> Result<Attempt, Failure> {
            Ok(attempt)
        }

        fn poll_resolution(
            &mut self,
            attempt: &mut Attempt,
        ) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
            Poll::Ready(Ok((*attempt, self.endpoint)))
        }

        fn acquire(
            &mut self,
            epoch: NonZeroU64,
            endpoint: SocketAddr,
        ) -> Result<Self::Connection, Failure> {
            Ok((epoch, endpoint))
        }

        fn poll_peer(
            &mut self,
            (epoch, endpoint): &mut Self::Connection,
        ) -> Poll<Result<AuthenticatedPeer, Failure>> {
            Poll::Ready(Ok(AuthenticatedPeer {
                epoch: *epoch,
                server: id(1),
                endpoint: *endpoint,
                fingerprint: PeerFingerprint::new([0; 32]),
            }))
        }

        fn authenticate(
            &mut self,
            _: &mut Self::Connection,
            auth: &Authentication,
        ) -> Result<(), Failure> {
            self.token.set(Some(auth.token()));
            Ok(())
        }

        fn bind_context(&mut self, _: &mut Self::Connection, _: Context) {}

        fn poll_frame(
            &mut self,
            _: &mut Self::Connection,
        ) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
            Poll::Pending
        }

        fn send(&mut self, _: &mut Self::Connection, _: Command) -> Result<(), ControlError> {
            Err(ControlError::Unsupported)
        }

        fn quit(&mut self, _: &mut Self::Connection, _: u64) -> Result<(), Failure> {
            Ok(())
        }

        fn poll_quit(&mut self, _: &mut Self::Connection) -> Poll<Result<(), Failure>> {
            Poll::Ready(Ok(()))
        }
    }

    struct FixtureKey(VerifiedPeer);

    impl KeyPort for FixtureKey {
        fn unlock(&self, _: NonZeroU64, _: NonZeroU64) -> Result<NonZeroU64, ControlError> {
            Err(ControlError::Unverified)
        }

        fn verify_peer(&self, token: SetupToken) -> Result<(), Failure> {
            self.0.matches(token).then_some(()).ok_or(Failure::Stale)
        }

        fn unlock_for_connection(&self, request: &KeyRequest) -> Result<NonZeroU64, ControlError> {
            request
                .matches(&self.0)
                .then_some(id(9))
                .ok_or(ControlError::Unverified)
        }
    }

    fn setup_token() -> SetupToken {
        let context = Context::new(id(1), id(2), id(3));
        let token = Cell::new(None);
        let endpoint = ([127, 0, 0, 1], 9987).into();
        let mut driver = Driver::new(
            TokenFixture {
                endpoint,
                token: &token,
            },
            FakeClock::default(),
        );
        driver.start(context, None).unwrap();
        assert!(matches!(driver.poll(), Some((_, Event::Resolved(_)))));
        driver.approve(context, endpoint).unwrap();
        assert!(matches!(driver.poll(), Some((_, Event::Verified))));
        let verified = driver.take_verified_peer(context).unwrap();
        driver.authenticate(context, &FixtureKey(verified)).unwrap();
        token.get().unwrap()
    }

    fn sample(rows: &[&str], matches_self: impl Fn(&str) -> bool) -> Option<VisibleRoom> {
        let token = setup_token();
        let mut welcome = Welcome::with_members(token);
        let entries = format!("notifycliententerview {}", rows.join("|"));
        for (index, command) in ["initserver aclid=7", TREE, &entries, "channellistfinished"]
            .into_iter()
            .enumerate()
        {
            welcome
                .receive_ordered(token, id(10 + index as u64), command.as_bytes())
                .unwrap();
        }
        welcome
            .observed_occupants(token, id(13), LOCAL_MEMBER, visible_lookup(matches_self))
            .map(project_room)
    }

    fn expected(uid: &str) -> bool {
        uid == "fixture/self="
    }

    #[test]
    fn counts_only_other_regular_users_in_the_joined_room() {
        let next_peer = PEER_ROW
            .replace("clid=8", "clid=9")
            .replace("peer-one=", "peer-two=");
        let elsewhere = PEER_ROW
            .replace("clid=8 ctid=4", "clid=10 ctid=5")
            .replace("peer-one=", "elsewhere=");
        let query = "clid=11 ctid=4 client_nickname=Query client_type=1";
        let rows = [PEER_ROW, &next_peer, SELF_ROW, &elsewhere, query];
        for (rows, count) in [(&rows[..], 2), (&rows[2..], 0)] {
            assert_eq!(
                sample(rows, expected),
                Some(VisibleRoom {
                    channel: id(4),
                    sequence: id(13),
                    observed_others: count,
                })
            );
        }
    }

    #[test]
    fn rejects_missing_duplicate_and_misassigned_uids() {
        let no_self_uid = "clid=7 ctid=4 client_nickname=Sample client_type=0";
        let no_peer_uid = "clid=8 ctid=4 client_nickname=Sample client_type=0";
        let wrong_case = SELF_ROW.replace("self=", "Self=");
        let wrong_slot = SELF_ROW.replace("clid=7", "clid=8");
        let impostor = PEER_ROW.replace("clid=8", "clid=7");
        let duplicate = PEER_ROW.replace("clid=8 ctid=4", "clid=9 ctid=5");
        for rows in [
            &[no_self_uid][..],
            &[SELF_ROW, no_peer_uid],
            &[&wrong_case],
            &[&wrong_slot, &impostor],
            &[SELF_ROW, &wrong_slot],
            &[SELF_ROW, PEER_ROW, &duplicate],
        ] {
            assert_eq!(sample(rows, expected), None);
        }
    }

    #[test]
    fn limits_the_number_of_projection_ids() {
        let mut lookup = visible_lookup(expected);
        assert_eq!(lookup("fixture/self="), Some(LOCAL_MEMBER));
        assert_eq!(lookup("fixture/self="), None);
        for index in 1..MAX_MEMBERS {
            assert_eq!(
                lookup(&format!("peer-{index}")),
                Some(MemberId(id(index as u64 + 2)))
            );
        }
        assert_eq!(lookup("overflow"), None);
    }
}
