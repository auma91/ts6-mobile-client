use std::collections::VecDeque;
use ts6_session::{Event, Session, Share, Snapshot, SCHEMA};

const VECTORS: &str = include_str!("../../../fixtures/session-v1.tsv");

fn input(action: &str, a: u64, b: u64) -> Event {
    use Event::*;
    let id = || a.try_into().unwrap();
    match action {
        "ready" => Ready(id()),
        "lost" => Disconnected,
        "move" => RequestMove(id(), b.try_into().unwrap()),
        "result" => MoveResult(id(), b == 1),
        "forced" => ServerMoved(id()),
        "open" => OpenMicrophone,
        "mute" => Mute,
        "capability" => ShareAvailable(a == 1),
        "choose" => ChooseSource(id()),
        "broadcast" => BroadcastResult(id(), b == 1),
        "stop" => StopShare,
        "interrupt" => Interrupted,
        _ => panic!("Unknown action {action}"),
    }
}

#[derive(Default)]
struct MockTransport(VecDeque<(u64, Event, Snapshot)>);

fn replay() -> Vec<Snapshot> {
    let mut transport = MockTransport::default();
    for row in VECTORS.lines().skip(1) {
        let f: Vec<_> = row.split('\t').collect();
        assert_eq!(f.len(), 12);
        let n = |i: usize| f[i].parse::<u64>().unwrap();
        let expected = Snapshot {
            epoch: n(4),
            revision: n(5),
            channel: n(6).try_into().ok(),
            pending_move: match n(7) {
                0 => None,
                id => Some((id.try_into().unwrap(), n(8).try_into().unwrap())),
            },
            microphone_open: n(9) == 1,
            can_share: n(10) == 1,
            share: match f[11] {
                "off" => Share::Off,
                "live" => Share::Live,
                id => Share::Choosing(id.parse().unwrap()),
            },
        };
        transport
            .0
            .push_back((n(0), input(f[1], n(2), n(3)), expected));
    }

    let mut session = Session::default();
    let mut snapshots = Vec::new();
    while let Some((epoch, event, expected)) = transport.0.pop_front() {
        let actual = session.apply(epoch, event);
        assert_eq!(actual, expected, "row {}: {event:?}", snapshots.len() + 2);
        assert_eq!(session.snapshot(), actual);
        snapshots.push(actual);
    }
    snapshots
}

#[test]
fn session_v1_replays_identically() {
    assert_eq!(SCHEMA, 1);
    let first = replay();
    assert!(!first.is_empty());
    assert_eq!(first, replay());
}
