use super::*;

const SETUP: SetupToken = SetupToken(1);
const STALE: SetupToken = SetupToken(2);
const TREE: &str =
    "channellist cid=4 cpid=0 channel_order=0 channel_name=Lobby channel_flag_password=0\
    |cid=5 cpid=0 channel_order=4 channel_name=Other channel_flag_password=0";
const LOCAL: &str = "notifycliententerview clid=7 ctid=4 client_nickname=Local \
    client_type=0 client_unique_identifier=local=";
const PEER: &str = "notifycliententerview clid=8 ctid=4 client_nickname=Peer\\sOne \
    client_type=0 client_unique_identifier=peer\\/= client_description=discarded";
const OTHER: &str = "notifycliententerview clid=9 ctid=5 client_nickname=Elsewhere \
    client_type=0 client_unique_identifier=other=";
const FINISH: &str = "channellistfinished";

fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

fn lookup(uid: &str) -> Option<MemberId> {
    match uid {
        "local=" => Some(MemberId(id(70))),
        "peer/=" | "alias=" => Some(MemberId(id(80))),
        "other=" => Some(MemberId(id(90))),
        _ => None,
    }
}

fn sample(welcome: &Welcome, sequence: u64) -> Option<ObservedOccupants> {
    welcome.observed_occupants(SETUP, id(sequence), MemberId(id(70)), lookup)
}

fn receive(welcome: &mut Welcome, sequence: u64, command: &str) -> Step {
    welcome
        .receive_ordered(SETUP, id(sequence), command.as_bytes())
        .unwrap()
}

fn initial(local: &str) -> Welcome {
    let mut welcome = Welcome::with_members(SETUP);
    receive(&mut welcome, 10, "initserver aclid=7");
    receive(&mut welcome, 11, TREE);
    receive(&mut welcome, 12, local);
    welcome
}

fn finished() -> Welcome {
    let mut welcome = initial(LOCAL);
    assert!(matches!(
        receive(&mut welcome, 13, FINISH),
        Step::Complete(_)
    ));
    welcome
}

#[test]
fn observed_occupants_include_initial_and_later_entries_without_completing_membership() {
    let mut welcome = initial(LOCAL);
    let mixed = format!("{OTHER}|clid=10 ctid=0 client_nickname=Query client_type=1");
    receive(&mut welcome, 13, &mixed);
    assert!(sample(&welcome, 13).is_none());
    let Step::Complete(tree) = receive(&mut welcome, 14, FINISH) else {
        panic!("missing tree")
    };
    assert!(tree.rooms.iter().all(|room| room.visible.is_none()));
    let first = sample(&welcome, 14).unwrap();
    assert_eq!(first.channel, tree.channel);
    assert_eq!(first.occupants.len(), 1);
    assert!(first.occupants[0].is_local);
    assert_eq!(first.occupants[0].name.as_str(), "Local");

    receive(&mut welcome, 15, PEER);
    assert!(sample(&welcome, 14).is_none());
    let later = sample(&welcome, 15).unwrap();
    assert_eq!(later.sequence, id(15));
    assert_eq!(later.occupants.len(), 2);
    assert_eq!(later.occupants[1].name.as_str(), "Peer One");
    assert!(!later.occupants[1].is_local);
    let debug = format!("{later:?} {:?}", later.occupants);
    for private in ["Local", "Peer", "peer/", "local=", "discarded", "Elsewhere"] {
        assert!(!debug.contains(private));
    }

    let completed = welcome.complete_member_view(SETUP, id(16)).unwrap();
    assert_eq!(sample(&welcome, 16).unwrap().occupants.len(), 2);
    assert!(completed.witness.valid());
    drop(completed);
    assert!(sample(&welcome, 16).is_none());
}

#[test]
fn observed_occupants_require_the_completion_owner_through_uid_lookup() {
    let mut welcome = finished();
    let mut completed = Some(welcome.complete_member_view(SETUP, id(14)).unwrap());
    assert!(sample(&welcome, 14).is_some());
    let observed = welcome.observed_occupants(SETUP, id(14), MemberId(id(70)), |uid| {
        drop(completed.take().unwrap());
        lookup(uid)
    });
    assert!(completed.is_none());
    assert!(observed.is_none());
    assert!(sample(&welcome, 14).is_none());
}

#[test]
fn entries_after_an_independent_boundary_revoke_the_sample_and_completion() {
    for (entry, error) in [(PEER, None), (LOCAL, Some(WelcomeError::Unexpected))] {
        let mut welcome = initial(LOCAL);
        let completed = welcome.complete_member_view(SETUP, id(13)).unwrap();
        receive(&mut welcome, 14, FINISH);
        assert!(sample(&welcome, 14).is_some());
        let result = welcome.receive_ordered(SETUP, id(15), entry.as_bytes());
        assert_eq!(result.err(), error);
        assert!(!completed.witness.valid());
        assert!(sample(&welcome, 14).is_none());
        assert!(sample(&welcome, 15).is_none());
    }
}

#[test]
fn observed_occupants_require_original_setup_current_sequence_and_contiguous_input() {
    let mut welcome = finished();
    for (source, sequence) in [(STALE, 13), (SETUP, 12), (SETUP, 14)] {
        assert!(welcome
            .observed_occupants(source, id(sequence), MemberId(id(70)), |_| panic!(
                "stale lookup"
            ))
            .is_none());
    }
    welcome.invalidate_member_view(STALE);
    assert_eq!(
        welcome
            .receive_ordered(STALE, id(14), PEER.as_bytes())
            .unwrap_err(),
        WelcomeError::Stale
    );
    assert!(sample(&welcome, 13).is_some());
    receive(&mut welcome, 15, PEER);
    assert!(sample(&welcome, 15).is_none());
    assert!(sample(&welcome, 13).is_none());

    let mut welcome = initial(LOCAL);
    receive(&mut welcome, 14, FINISH);
    assert!(sample(&welcome, 14).is_none());
}

#[test]
fn observed_occupants_reject_partial_unknown_or_ambiguous_users_across_rooms() {
    let mut partial = initial("notifycliententerview clid=7 ctid=4");
    receive(&mut partial, 13, FINISH);
    assert!(sample(&partial, 13).is_none());
    assert!(finished()
        .observed_occupants(SETUP, id(13), MemberId(id(80)), lookup)
        .is_none());
    for bad in [
        OTHER.replace("ctid=5", "ctid=99"),
        OTHER.replace("other=", "unknown="),
        OTHER.replace("other=", "local="),
        OTHER.replace("other=", r"bad\suid"),
        OTHER.replace("clid=9", "clid=08"),
        OTHER.replace("other=", "alias="),
        OTHER.replace("other=", "peer/="),
    ] {
        let mut welcome = initial(LOCAL);
        receive(&mut welcome, 13, PEER);
        receive(&mut welcome, 14, FINISH);
        assert_eq!(sample(&welcome, 14).unwrap().occupants.len(), 2);
        receive(&mut welcome, 15, &bad);
        assert!(sample(&welcome, 15).is_none());
    }
}

#[test]
fn observed_occupants_retire_on_movement_departure_visibility_loss_or_revocation() {
    for (change, error) in [
        ("notifyclientmoved clid=8 ctid=5", None),
        ("notifyclientleftview clid=8", None),
        (
            "notifyclientmoved clid=8 ctid=5|clid=7 ctid=5",
            Some(WelcomeError::Unexpected),
        ),
        ("notifyclientleftview clid=7", Some(WelcomeError::SelfLeft)),
        (
            "notifychannelunsubscribed cid=4",
            Some(WelcomeError::Finished),
        ),
        (
            "initserver aclid=7 virtualserver_hostmessage_mode=3",
            Some(WelcomeError::Finished),
        ),
    ] {
        let mut welcome = finished();
        receive(&mut welcome, 14, PEER);
        let result = welcome.receive_ordered(SETUP, id(15), change.as_bytes());
        assert_eq!(result.err(), error);
        assert!(sample(&welcome, 14).is_none());
        assert!(sample(&welcome, 15).is_none());
    }
    let mut welcome = initial(LOCAL);
    receive(&mut welcome, 13, "notifyclientmoved clid=7 ctid=5");
    receive(&mut welcome, 14, FINISH);
    assert!(sample(&welcome, 14).is_none());
    let mut welcome = finished();
    welcome.invalidate_member_view(SETUP);
    assert!(sample(&welcome, 13).is_none());
    receive(&mut welcome, 14, PEER);
    assert!(sample(&welcome, 14).is_none());
}
