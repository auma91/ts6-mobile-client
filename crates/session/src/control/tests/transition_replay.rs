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

fn replay() -> Vec<String> {
    let mut client = open();
    let mut registrations = BTreeMap::new();
    let mut trace = Vec::new();
    for (index, row) in VECTORS.lines().skip(1).enumerate() {
        let f: Vec<_> = row.split('\t').collect();
        assert_eq!(f.len(), 19);
        let number = |column: usize| f[column].parse::<u64>().unwrap();
        let (epoch, action, a, b) = (number(0), f[1], number(2), number(3));
        let cursor = client.snapshot().cursor();
        let mut probe = "-".into();
        let result = match action {
            "ready" if index == 0 => {
                assert_eq!((epoch, a, b), (7, 10, 0));
                Ok(())
            }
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
                let result = input(&mut client, context(epoch), action, a, b);
                if result.is_ok() {
                    let registration = client.audio.registration().unwrap();
                    assert!(!registrations.values().any(|&old| old == registration));
                    assert_eq!(registrations.insert(a, registration), None);
                }
                result
            }
            "sample" => {
                probe = if client
                    .audio
                    .capture(registrations[&a], b.try_into().unwrap())
                {
                    "queued"
                } else {
                    "dropped"
                }
                .into();
                Ok(())
            }
            "take" => {
                probe = client
                    .take_mock_sample(registrations[&a])
                    .map_or_else(|| "empty".into(), |sample| sample.to_string());
                Ok(())
            }
            _ => input(&mut client, context(epoch), action, a, b),
        };
        let snapshot = encode(&client, result.err().map_or(0, |e| e as u16));
        let deltas = drain(&client, cursor);
        let actual = format!("{snapshot}\t{probe}\t{deltas}");
        assert_eq!(actual, f[4..].join("\t"), "line {} {action}", index + 2);
        println!("TS6\t3\t{actual}");
        trace.push(actual);
    }
    assert!(client.transport.queued.is_empty());
    trace
}

#[test]
fn replay_v3_checks_ordered_transitions_and_callback_registrations() {
    let first = replay();
    assert_eq!(first.len(), 50);
    assert_eq!(first, replay());
}
