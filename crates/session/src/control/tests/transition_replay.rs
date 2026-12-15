use super::*;
use std::collections::BTreeMap;

const VECTORS: &str = include_str!("../../../../../fixtures/session-v3.tsv");

fn drain(client: &Client, mut cursor: Cursor) -> String {
    let final_state = client.snapshot();
    if cursor.context != final_state.context {
        assert_eq!(client.next_batch(cursor, 1), Batch::Resync);
        return "resync".into();
    }

    let mut deltas = Vec::new();
    while cursor.revision < final_state.revision {
        let Batch::Delta { from, to, changes } = client.next_batch(cursor, 1) else {
            panic!("missing delta after {cursor:?}");
        };
        assert_eq!(from, cursor);
        assert_eq!(to.revision, from.revision + 1);
        assert_eq!(to.context, from.context);
        let [change] = changes.as_slice() else {
            panic!("expected one delta for {from:?} to {to:?}");
        };
        if to == final_state.cursor() {
            assert_eq!(change.view, final_state.view);
            assert_eq!(change.tree_revision, final_state.tree_revision);
        }
        let fields = project(change.view, change.tree_revision);
        deltas.push(format!("{}~{}", to.revision, fields.join("~")));
        cursor = to;
    }
    assert_eq!(cursor, final_state.cursor());
    assert_eq!(
        client.next_batch(cursor, 1),
        Batch::Delta {
            from: cursor,
            to: cursor,
            changes: Vec::new(),
        }
    );
    if deltas.is_empty() {
        "-".into()
    } else {
        deltas.join("|")
    }
}

struct Replay {
    client: Client,
    registrations: BTreeMap<(u64, u64), AudioCapture>,
}

impl Replay {
    fn new() -> Self {
        Self {
            client: open(),
            registrations: BTreeMap::new(),
        }
    }

    fn apply(&mut self, epoch: u64, action: &str, a: u64, b: u64) -> Result<String, Error> {
        let client = &mut self.client;
        match action {
            "elapse" => {
                client.clock.advance(a);
                Ok(())
            }
            "forced" => client.update(
                context(epoch),
                client.sequence + 1,
                Update::Placement(id(a)),
            ),
            "press" => {
                let context = context(epoch);
                let previous = client.audio.registration();
                input(client, context, action, a, b)?;
                let registration = client.audio.registration().unwrap();
                assert_eq!(registration.context, context);
                if let Some(previous) = previous {
                    assert_eq!(registration, previous, "press restarted open capture");
                } else {
                    assert!(!self.registrations.values().any(|&old| old == registration));
                    assert_eq!(self.registrations.insert((epoch, a), registration), None);
                }
                Ok(())
            }
            "sample" => {
                let probe = if client
                    .audio
                    .capture(self.registrations[&(epoch, a)], b.try_into().unwrap())
                {
                    "queued"
                } else {
                    "dropped"
                };
                return Ok(probe.into());
            }
            "take" => {
                return Ok(client
                    .take_mock_sample(self.registrations[&(epoch, a)])
                    .map_or_else(|| "empty".into(), |sample| sample.to_string()));
            }
            _ => input(client, context(epoch), action, a, b),
        }
        .map(|()| "-".into())
    }
}

fn replay() -> Vec<String> {
    let mut replay = Replay::new();
    let mut trace = Vec::new();
    for (index, row) in VECTORS.lines().skip(1).enumerate() {
        let f: Vec<_> = row.split('\t').collect();
        assert_eq!(f.len(), 19);
        let number = |column: usize| f[column].parse::<u64>().unwrap();
        let (epoch, action, a, b) = (number(0), f[1], number(2), number(3));
        let cursor = replay.client.snapshot().cursor();
        let result = if index == 0 {
            assert_eq!((epoch, action, a, b), (7, "ready", 10, 0));
            Ok("-".into())
        } else {
            replay.apply(epoch, action, a, b)
        };
        let (error, probe) =
            result.map_or_else(|error| (error as u16, "-".into()), |probe| (0, probe));
        let snapshot = encode(&replay.client, error);
        let deltas = drain(&replay.client, cursor);
        let actual = format!("{snapshot}\t{probe}\t{deltas}");
        assert_eq!(actual, f[4..].join("\t"), "line {} {action}", index + 2);
        println!("TS6\t3\t{actual}");
        trace.push(actual);
    }
    assert!(replay.client.transport.queued.is_empty());
    trace
}

#[test]
fn replay_v3_checks_ordered_transitions_and_callback_registrations() {
    let first = replay();
    assert_eq!(first.len(), 50);
    assert_eq!(first, replay());
}

#[test]
fn replay_v3_idempotent_press_preserves_registration_and_samples() {
    let mut replay = Replay::new();
    replay.apply(7, "permissions", 10, 2).unwrap();
    replay.apply(7, "allow", 1, 0).unwrap();
    replay.apply(7, "press", 1, 0).unwrap();
    assert_eq!(replay.apply(7, "sample", 1, 42).unwrap(), "queued");

    let before = replay.client.snapshot();
    replay.apply(7, "press", 2, 0).unwrap();
    assert_eq!(replay.client.snapshot(), before);
    assert_eq!(drain(&replay.client, before.cursor()), "-");
    assert_eq!(replay.registrations.len(), 1);
    assert_eq!(replay.apply(7, "take", 1, 0).unwrap(), "42");
    assert_eq!(replay.apply(7, "sample", 1, 43).unwrap(), "queued");
    assert_eq!(replay.apply(7, "take", 1, 0).unwrap(), "43");
}

#[test]
fn replay_v3_request_ids_can_repeat_across_epochs() {
    let mut replay = Replay::new();
    replay.apply(7, "permissions", 10, 2).unwrap();
    replay.apply(7, "allow", 1, 0).unwrap();
    replay.apply(7, "press", 1, 0).unwrap();
    assert_eq!(replay.apply(7, "sample", 1, 42).unwrap(), "queued");

    replay.apply(7, "lost", 0, 0).unwrap();
    replay.apply(8, "ready", 10, 0).unwrap();
    replay.apply(8, "permissions", 10, 2).unwrap();
    replay.apply(8, "allow", 1, 0).unwrap();
    replay.apply(8, "press", 1, 0).unwrap();
    assert_eq!(replay.apply(8, "take", 1, 0).unwrap(), "empty");
    assert_eq!(replay.apply(8, "sample", 1, 43).unwrap(), "queued");
    assert_eq!(replay.apply(7, "sample", 1, 99).unwrap(), "dropped");
    assert_eq!(replay.apply(7, "take", 1, 0).unwrap(), "empty");
    assert_eq!(replay.apply(8, "take", 1, 0).unwrap(), "43");
}
