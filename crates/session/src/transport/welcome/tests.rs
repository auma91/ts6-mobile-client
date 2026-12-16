use super::*;

const TOKEN: SetupToken = SetupToken(1);
const ROOM: &str =
    "channellist cid=4 cpid=0 channel_order=0 channel_name=Demo channel_flag_password=0";
const SELF: &str = "notifycliententerview clid=3 ctid=4";
const FINISH: &str = "channellistfinished";

fn admitted() -> Welcome {
    let mut decoder = Welcome::new(TOKEN);
    assert!(matches!(
        decoder.receive(TOKEN, b"initserver aclid=3"),
        Ok(Step::Admitted(Admission { token: TOKEN }))
    ));
    decoder
}

fn collect(decoder: &mut Welcome, line: &str) {
    assert!(matches!(
        decoder.receive(TOKEN, line.as_bytes()),
        Ok(Step::Collecting)
    ));
}

fn terminal(decoder: &mut Welcome, bytes: &[u8], expected: Error) {
    assert_eq!(decoder.receive(TOKEN, bytes).unwrap_err(), expected);
    assert_eq!(
        decoder.receive(TOKEN, FINISH.as_bytes()).unwrap_err(),
        Error::Finished
    );
}

#[test]
fn assignment_is_local_to_the_live_decoder_and_setup() {
    let mut decoder = Welcome::with_members(TOKEN);
    assert_eq!(decoder.assigned_client_id(TOKEN), Err(Error::Unexpected));
    assert!(matches!(
        decoder.receive_ordered(
            TOKEN,
            std::num::NonZeroU64::MIN,
            b"initserver clid=4 aclid=4660"
        ),
        Ok(Step::Admitted(_))
    ));
    assert_eq!(decoder.assigned_client_id(SetupToken(2)), Err(Error::Stale));
    assert_eq!(admitted().assigned_client_id(TOKEN).unwrap().get(), 3);
    assert_eq!(decoder.assigned_client_id(TOKEN).unwrap().get(), 0x1234);
    terminal(&mut decoder, b"initserver aclid=4660", Error::Unexpected);
    assert_eq!(decoder.assigned_client_id(TOKEN), Err(Error::Finished));
}

#[test]
fn modal_quit_preempts_placement_and_does_not_echo_server_text() {
    let mut decoder = Welcome::new(TOKEN);
    terminal(
        &mut decoder,
        b"initserver aclid=3 virtualserver_hostmessage=private virtualserver_hostmessage_mode=3",
        Error::HostRequestedQuit,
    );
    assert_eq!(decoder.assigned_client_id(TOKEN), Err(Error::Finished));
}

#[test]
fn cannot_publish_unknown_self_or_a_room_after_leaving() {
    let mut decoder = admitted();
    collect(&mut decoder, ROOM);
    collect(&mut decoder, "notifycliententerview clid=8 ctid=4");
    terminal(&mut decoder, FINISH.as_bytes(), Error::MissingPlacement);
    let mut decoder = admitted();
    collect(&mut decoder, SELF);
    collect(&mut decoder, ROOM);
    collect(&mut decoder, "notifyclientmoved clid=3 ctid=9");
    terminal(&mut decoder, FINISH.as_bytes(), Error::MissingPlacement);
    let mut decoder = admitted();
    collect(&mut decoder, SELF);
    terminal(
        &mut decoder,
        b"notifyclientleftview clid=3",
        Error::SelfLeft,
    );
}

#[test]
fn self_must_enter_once_before_moving() {
    let moved = "notifyclientmoved clid=3 ctid=5";
    terminal(&mut admitted(), moved.as_bytes(), Error::Unexpected);
    let mut duplicate = admitted();
    collect(&mut duplicate, SELF);
    terminal(&mut duplicate, SELF.as_bytes(), Error::Unexpected);

    let mut decoder = admitted();
    collect(&mut decoder, SELF);
    collect(&mut decoder, ROOM);
    collect(&mut decoder, moved);
    collect(
        &mut decoder,
        "channellist cid=5 cpid=0 channel_order=4 channel_name=Studio channel_flag_password=1",
    );
    let Step::Complete(view) = decoder.receive(TOKEN, FINISH.as_bytes()).unwrap() else {
        panic!("missing view")
    };
    assert_eq!(view.names[&view.channel].as_str(), "Studio");
    assert_eq!(decoder.assigned_client_id(TOKEN), Err(Error::Finished));
}

#[test]
fn escaping_is_single_pass_and_other_clients_cannot_move_us() {
    let mut decoder = admitted();
    collect(
        &mut decoder,
        r"channellist cid=4 cpid=0 channel_order=0 channel_name=雪\s\p\sA\/B\\s channel_flag_password=0 channel_topic",
    );
    collect(
        &mut decoder,
        "notifycliententerview clid=8 ctid=9|clid=3 ctid=4|clid=6 ctid=9",
    );
    collect(&mut decoder, "notifyclientmoved clid=6 ctid=12");
    let answer = decoder.receive(TOKEN, FINISH.as_bytes()).unwrap();
    assert!(!format!("{answer:?}").contains('雪'));
    let Step::Complete(view) = answer else {
        panic!("missing view")
    };
    assert_eq!(view.names[&view.channel].as_str(), r"雪 | A/B\s");
    assert_eq!(view.rooms.len(), 1);
    terminal(&mut decoder, FINISH.as_bytes(), Error::Finished);
}

#[test]
fn malformed_welcome_never_recovers_into_a_partial_view() {
    for bad in [
        "initserver",
        "initserver aclid=3 aclid=4",
        "initserver aclid=0",
        "initserver aclid=65536",
        "initserver aclid=+1",
        "initserver aclid=3 virtualserver_hostmessage_mode=9",
    ] {
        terminal(&mut Welcome::new(TOKEN), bad.as_bytes(), Error::Malformed);
    }
    terminal(&mut Welcome::new(TOKEN), ROOM.as_bytes(), Error::Unexpected);
    for line in [
        ROOM.replace("Demo", r"bad\nname"),
        ROOM.replace("Demo", r"bad\x"),
        ROOM.replace("Demo", "trailing\\"),
        ROOM.replace("cid=4", "cid=0"),
        ROOM.replace("cid=4", "cid=18446744073709551616"),
        ROOM.replace("password=0", "password=2"),
        ROOM.replace("cpid=0", "cpid=-1"),
        format!("{ROOM}|cid=9"),
        format!("{ROOM} cid=4"),
        format!("{ROOM}\n{SELF}"),
    ] {
        let mut decoder = admitted();
        collect(&mut decoder, SELF);
        terminal(&mut decoder, line.as_bytes(), Error::Malformed);
    }
    terminal(
        &mut admitted(),
        b"notifycliententerview clid=3 ctid=0",
        Error::Malformed,
    );
    terminal(
        &mut admitted(),
        b"notifycliententerview clid=3 ctid=4 client_type=1",
        Error::Malformed,
    );
    terminal(&mut admitted(), b"channellist \xff", Error::Malformed);
}

#[test]
fn duplicate_ids_forks_cycles_and_missing_parents_are_rejected() {
    for extra in [ROOM.to_string(), ROOM.replace("cid=4", "cid=5")] {
        let mut decoder = admitted();
        collect(&mut decoder, ROOM);
        terminal(&mut decoder, extra.as_bytes(), Error::InvalidTree);
    }
    for bad in [
        ROOM.replace("cpid=0", "cpid=99"),
        ROOM.replace("cpid=0", "cpid=4"),
        ROOM.replace("order=0", "order=4"),
        ROOM.replace("order=0", "order=55"),
    ] {
        let mut decoder = admitted();
        collect(&mut decoder, &bad);
        collect(&mut decoder, SELF);
        terminal(&mut decoder, FINISH.as_bytes(), Error::InvalidTree);
    }
}

#[test]
fn budgets_bound_commands_names_fields_and_cumulative_input() {
    terminal(&mut admitted(), &vec![b'a'; MAX_COMMAND + 1], Error::Limit);
    let long = ROOM.replace("Demo", &"a".repeat(crate::roster::MAX_NAME_BYTES + 1));
    terminal(&mut admitted(), long.as_bytes(), Error::Limit);
    let fields = (0..MAX_FIELDS)
        .map(|n| format!(" k{n}"))
        .collect::<String>();
    terminal(
        &mut admitted(),
        format!("{ROOM}{fields}").as_bytes(),
        Error::Limit,
    );
    let mut decoder = admitted();
    decoder.pending.as_mut().unwrap().remaining = SELF.len();
    collect(&mut decoder, SELF);
    terminal(&mut decoder, ROOM.as_bytes(), Error::Limit);
}

#[test]
fn deepest_permitted_tree_does_not_recurse() {
    let mut decoder = admitted();
    collect(&mut decoder, SELF);
    for n in (1..=MAX_CHANNELS).rev() {
        collect(&mut decoder,&format!("channellist cid={n} cpid={} channel_order=0 channel_flag_password=0 channel_name=R",n-1));
    }
    let Step::Complete(view) = decoder.receive(TOKEN, FINISH.as_bytes()).unwrap() else {
        panic!("no view")
    };
    assert_eq!(view.rooms.len(), MAX_CHANNELS);
    assert_eq!(view.rooms[0].id.get(), 1);
    assert_eq!(view.rooms.last().unwrap().id.get(), MAX_CHANNELS as u64);
}
