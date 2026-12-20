use super::*;
use crate::chat::{Membership, Peer};
use crate::control::{Capability, DenialReason, Evidence, Outcome, Update};
use crate::ports::mock::{FakeClock, MockAudio, MockKey};
use crate::ports::Admission;
use std::cell::RefCell;
use std::rc::Rc;

const ROOM: ChannelId = NonZeroU64::new(21).unwrap();
const SIDE: ChannelId = NonZeroU64::new(22).unwrap();
const LOCAL: NonZeroU64 = NonZeroU64::new(101).unwrap();
const PEER: NonZeroU64 = NonZeroU64::new(102).unwrap();
const REMOTE: NonZeroU64 = NonZeroU64::new(103).unwrap();
const ALLOWED: Capability = Capability::Available(Evidence::Synthetic);

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn mapped(chat_uid: NonZeroU64) -> Option<SlotIdentity<'static>> {
    Some(SlotIdentity {
        chat_uid,
        wire_uid: None,
    })
}

#[derive(Default)]
struct Adapter {
    payloads: Payloads,
    bound: Option<Context>,
    writes: Rc<RefCell<Vec<Vec<u8>>>>,
    write_error: Option<control::Error>,
}

impl Transport for Adapter {
    fn bind_scope(&mut self, admission: Admission<'_>) -> Result<(), control::Error> {
        self.bound = Some(admission.context());
        Ok(())
    }

    fn enqueue(&mut self, command: Command) -> Result<(), control::Error> {
        use control::Error::*;

        let live = self.bound.unwrap();
        let is_channel_send = matches!(
            command.intent,
            Intent::Send {
                target: Target::Channel(_),
                ..
            }
        );
        let try_write = |command, context, channel| {
            write_channel_text(&self.payloads, command, context, channel, |_| {
                panic!("invalid handoff exposed text")
            })
        };
        if !is_channel_send {
            return try_write(command, live, Some(ROOM));
        }
        let stale = Context::new(live.server, live.identity, live.epoch);
        assert_eq!(try_write(command, stale, Some(ROOM)), Err(Stale));
        assert_eq!(try_write(command, live, None), Err(NotReady));
        assert_eq!(try_write(command, live, Some(SIDE)), Err(WrongTarget));
        let forged = Command {
            id: id(99),
            ..command
        };
        assert_eq!(try_write(forged, live, Some(ROOM)), Err(Unverified));

        write_channel_text(&self.payloads, command, live, Some(ROOM), |bytes| {
            self.writes.borrow_mut().push(bytes.to_vec());
            self.write_error.map_or(Ok(()), Err)
        })?;
        assert_eq!(try_write(command, live, Some(ROOM)), Err(Unverified));
        Ok(())
    }

    fn complete(&mut self, _: Context, _: NonZeroU64) {}
    fn cancel(&mut self, _: Context, _: NonZeroU64) {}
    fn disconnect(&mut self, _: Context) {}
}

struct Fixture {
    chat: Chat,
    control: Control<Adapter, MockAudio, FakeClock>,
    keys: MockKey,
    writes: Rc<RefCell<Vec<Vec<u8>>>>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_write_error(None)
    }

    fn with_write_error(write_error: Option<control::Error>) -> Self {
        let keys = MockKey {
            server: id(1),
            identity: id(2),
            locked: false,
        };
        let adapter = Adapter {
            write_error,
            ..Adapter::default()
        };
        let payloads = adapter.payloads.clone();
        let writes = adapter.writes.clone();
        let control = Control::ready(
            Context::new(keys.server, keys.identity, id(1)),
            ROOM,
            &keys,
            adapter,
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap();
        let chat = Chat::new(&control, payloads);
        Self {
            chat,
            control,
            keys,
            writes,
        }
    }

    fn membership(&mut self, sequence: u64, send_channel: Capability) -> Scope {
        let scope = self.chat.sync(&self.control).unwrap();
        self.chat
            .replace_membership(
                &self.control,
                scope,
                id(sequence),
                Membership {
                    local: LOCAL,
                    peers: &[
                        Peer {
                            uid: PEER,
                            channel: Some(ROOM),
                            send_private: ALLOWED,
                        },
                        Peer {
                            uid: REMOTE,
                            channel: Some(SIDE),
                            send_private: ALLOWED,
                        },
                    ],
                    send_server: ALLOWED,
                    send_channel,
                },
            )
            .unwrap();
        scope
    }

    fn notify<'slots>(
        &mut self,
        scope: Scope,
        sequence: u64,
        bytes: &[u8],
        resolve: impl FnOnce(Scope, NonZeroU64, NonZeroU16) -> Option<SlotIdentity<'slots>>,
    ) -> Result<(), Error> {
        receive_channel_text(
            &mut self.chat,
            &self.control,
            AuthenticatedNotification {
                context: scope.boundary.context,
                scope,
                sequence: id(sequence),
                bytes,
            },
            resolve,
        )
    }
}

#[test]
fn unsupported_text_preserves_draft_and_request_before_writer_failure() {
    let mut fixture = Fixture::with_write_error(Some(control::Error::Busy));
    let scope = fixture.membership(1, ALLOWED);
    let text = "left\u{1f}right";
    let unsupported = fixture
        .chat
        .draft(&fixture.control, scope, Target::Channel(ROOM), text)
        .unwrap();
    let request = id(1);
    assert_eq!(
        fixture
            .chat
            .send(&mut fixture.control, unsupported, request),
        Err(control::Error::Unsupported.into())
    );
    assert_eq!(fixture.chat.draft_text(unsupported), Some(text));
    assert_eq!(fixture.chat.attempts().count(), 0);
    assert!(fixture.control.snapshot().view.message.is_none());
    assert!(fixture.writes.borrow().is_empty());

    let valid = fixture
        .chat
        .draft(&fixture.control, scope, Target::Channel(ROOM), "valid")
        .unwrap();
    assert_eq!(
        fixture.chat.send(&mut fixture.control, valid, request),
        Err(crate::chat::Error::HandoffUncertain)
    );
    assert!(fixture.chat.draft_text(valid).is_none());
    let attempt = fixture.chat.attempts().next().unwrap();
    assert_eq!(attempt.identity().request, request);
    assert_eq!(attempt.outcome(), Outcome::Uncertain);
    assert_eq!(fixture.writes.borrow().len(), 1);
}

const NOTICE: &[u8] = b"notifytextmessage targetmode=2 msg=hi invokerid=9 invokername=Riley";

#[test]
fn channel_route_tracks_valid_membership_sequence() {
    let mut fixture = Fixture::new();
    let capture =
        |fixture: &mut Fixture| ChannelRoute::capture(&mut fixture.chat, &fixture.control).unwrap();
    assert_eq!(capture(&mut fixture).membership_sequence(), None);

    let denied = Capability::Denied(DenialReason::PermissionMissing, Evidence::Synthetic);
    let scope = fixture.membership(1, denied);
    let route = capture(&mut fixture);
    assert!(!route.can_send());
    assert_eq!(route.membership_sequence(), Some(id(1)));

    fixture
        .notify(scope, 2, NOTICE, |_, _, _| mapped(PEER))
        .unwrap();
    assert_eq!(capture(&mut fixture).membership_sequence(), Some(id(1)));

    assert_eq!(fixture.membership(3, denied), scope);
    assert_eq!(capture(&mut fixture).membership_sequence(), Some(id(3)));

    fixture
        .chat
        .invalidate_membership(&fixture.control, scope, id(4))
        .unwrap();
    assert_eq!(capture(&mut fixture).membership_sequence(), None);

    fixture.membership(5, denied);
    assert_eq!(capture(&mut fixture).membership_sequence(), Some(id(5)));
    assert_eq!(
        fixture.chat.replace_membership(
            &fixture.control,
            scope,
            id(6),
            Membership {
                local: REMOTE,
                peers: &[],
                send_server: ALLOWED,
                send_channel: denied,
            },
        ),
        Err(crate::chat::Error::InvalidMembership)
    );
    assert_eq!(capture(&mut fixture).membership_sequence(), None);
}

#[test]
fn sends_authorized_channel_text_once_with_exact_escaping() {
    let mut fixture = Fixture::new();
    let denied = Capability::Denied(DenialReason::PermissionMissing, Evidence::Synthetic);
    let scope = fixture.membership(1, denied);
    let text = " café|\\s/=\u{7}\u{8}\u{c}\n\r\t\u{b}🦀 ";
    let draft = fixture
        .chat
        .draft(&fixture.control, scope, Target::Channel(ROOM), text)
        .unwrap();
    assert_eq!(
        fixture.chat.send(&mut fixture.control, draft, id(1)),
        Err(control::Error::Denied.into())
    );
    assert!(fixture.writes.borrow().is_empty());

    let scope = fixture.membership(2, ALLOWED);
    let server = fixture
        .chat
        .draft(&fixture.control, scope, Target::Server, "outside")
        .unwrap();
    assert_eq!(
        fixture.chat.send(&mut fixture.control, server, id(1)),
        Err(control::Error::WrongTarget.into())
    );
    let receipt = fixture
        .chat
        .send(&mut fixture.control, draft, id(1))
        .unwrap();
    assert_eq!(
        &*fixture.writes.borrow(),
        &[r"sendtextmessage targetmode=2 msg=\scafé\p\\s\/=\a\b\f\n\r\t\v🦀\s".as_bytes()]
    );
    assert!(fixture
        .chat
        .send(&mut fixture.control, draft, id(2))
        .is_err());
    assert_eq!(fixture.writes.borrow().len(), 1);
    assert_eq!(fixture.chat.attempts().next().unwrap().identity(), receipt);
    assert_eq!(
        fixture.chat.attempts().next().unwrap().outcome(),
        Outcome::Pending
    );
    assert_eq!(fixture.chat.history().count(), 0);
}

#[test]
fn maps_the_original_slot_and_keeps_uncorrelated_local_text_unconfirmed() {
    let mut fixture = Fixture::new();
    let scope = fixture.membership(1, ALLOWED);
    fixture
        .notify(scope, 2, NOTICE, |original, sequence, slot| {
            assert_eq!(original, scope);
            assert_eq!(sequence, id(2));
            assert_eq!(slot.get(), 9);
            mapped(PEER)
        })
        .unwrap();
    let draft = fixture
        .chat
        .draft(&fixture.control, scope, Target::Channel(ROOM), "hi")
        .unwrap();
    fixture
        .chat
        .send(&mut fixture.control, draft, id(1))
        .unwrap();
    fixture
        .notify(scope, 3, NOTICE, |_, _, _| mapped(LOCAL))
        .unwrap();
    assert_eq!(
        fixture.notify(scope, 3, NOTICE, |_, _, _| mapped(LOCAL)),
        Err(Error::Chat(control::Error::Duplicate.into()))
    );

    let messages: Vec<_> = fixture.chat.history().collect();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].sender(), PEER);
    assert_eq!(messages[1].sender(), LOCAL);
    for message in messages {
        assert_eq!(message.conversation(), Target::Channel(ROOM));
        assert_eq!(message.text(), "hi");
        assert_eq!(message.echo(), None);
    }
    let attempt = fixture.chat.attempts().next().unwrap();
    assert_eq!(attempt.outcome(), Outcome::Pending);
    assert_eq!(attempt.echo_sequence(), None);
}

#[test]
fn rejects_unmapped_and_out_of_room_slot_mappings() {
    let mut fixture = Fixture::new();
    let scope = fixture.membership(1, ALLOWED);
    assert_eq!(
        fixture.notify(scope, 2, NOTICE, |_, _, _| None),
        Err(Error::UnmappedSender)
    );
    assert_eq!(
        fixture.notify(scope, 3, NOTICE, |_, _, _| mapped(REMOTE)),
        Err(Error::Chat(control::Error::WrongTarget.into()))
    );
    assert_eq!(fixture.chat.history().count(), 0);
}

#[test]
fn rejected_notification_advances_once_and_a_real_gap_still_invalidates_membership() {
    let mut fixture = Fixture::new();
    let scope = fixture.membership(1, ALLOWED);
    assert_eq!(
        fixture.notify(scope, 2, NOTICE, |_, _, _| None),
        Err(Error::UnmappedSender)
    );
    assert_eq!(fixture.chat.history().count(), 0);
    fixture
        .notify(scope, 3, NOTICE, |_, _, _| mapped(PEER))
        .unwrap();
    assert_eq!(fixture.chat.history().next().unwrap().sequence(), id(3));
    assert_eq!(
        fixture.notify(scope, 2, NOTICE, |_, _, _| panic!("replayed slot lookup")),
        Err(Error::Chat(control::Error::Duplicate.into()))
    );

    let malformed = b"notifytextmessage targetmode=2 targetmode=2";
    assert_eq!(
        fixture.notify(scope, 4, malformed, |_, _, _| panic!(
            "malformed input reached slot lookup"
        )),
        Err(Error::Malformed)
    );
    fixture
        .notify(scope, 5, NOTICE, |_, _, _| mapped(PEER))
        .unwrap();
    assert_eq!(
        fixture.notify(scope, 7, malformed, |_, _, _| panic!(
            "gap reached slot lookup"
        )),
        Err(Error::Chat(crate::chat::Error::Gap))
    );
    assert_eq!(
        fixture.notify(scope, 8, NOTICE, |_, _, _| mapped(PEER)),
        Err(Error::Chat(control::Error::Unverified.into()))
    );
    assert_eq!(fixture.chat.history().count(), 2);
    let scope = fixture.membership(9, ALLOWED);
    fixture
        .notify(scope, 10, NOTICE, |_, _, _| mapped(PEER))
        .unwrap();
    assert_eq!(fixture.chat.history().count(), 3);
}

#[test]
fn optional_metadata_requires_a_matching_scoped_uid_and_keeps_chat_order() {
    let mut fixture = Fixture::new();
    let scope = fixture.membership(1, ALLOWED);
    let authoritative_uid = String::from("fixture/peer+token=");
    let prefix = std::str::from_utf8(NOTICE).unwrap();

    for (sequence, fields) in [
        (2, r"invokeruid=fixture\/peer+token="),
        (3, "timestamp=18446744073709551615"),
        (4, r"timestamp=0 invokeruid=fixture\/peer+token="),
    ] {
        let bytes = format!("{prefix} {fields}");
        fixture
            .notify(
                scope,
                sequence,
                bytes.as_bytes(),
                |original, ordered, slot| {
                    assert_eq!(original, scope);
                    assert_eq!(ordered, id(sequence));
                    assert_eq!(slot.get(), 9);
                    Some(SlotIdentity {
                        chat_uid: PEER,
                        wire_uid: (sequence != 3).then_some(authoritative_uid.as_str()),
                    })
                },
            )
            .unwrap();
    }

    let messages: Vec<_> = fixture.chat.history().collect();
    assert_eq!(messages.len(), 3);
    for (message, sequence) in messages.into_iter().zip(2..=4) {
        assert_eq!(message.sequence(), id(sequence));
        assert_eq!(message.sender(), PEER);
        assert_eq!(message.conversation(), Target::Channel(ROOM));
        assert_eq!(message.echo(), None);
        assert!(!format!("{message:?}").contains(&authoritative_uid));
    }
}

#[test]
fn a_known_slot_cannot_authorize_a_missing_or_different_uid() {
    let mut fixture = Fixture::new();
    let scope = fixture.membership(1, ALLOWED);
    let notice = br"notifytextmessage targetmode=2 msg=hello invokerid=9 invokeruid=fixture\/peer+token= invokername=Riley";
    for (sequence, wire_uid) in [
        (2, None),
        (3, Some("fixture/Peer+token=")),
        (4, Some("fixture/other+token=")),
    ] {
        assert_eq!(
            fixture.notify(scope, sequence, notice, |_, _, _| Some(SlotIdentity {
                chat_uid: PEER,
                wire_uid
            })),
            Err(Error::UnmappedSender)
        );
    }
    assert_eq!(fixture.chat.history().count(), 0);
}

#[test]
fn rejects_previous_room_and_epoch_before_slot_lookup() {
    let mut fixture = Fixture::new();
    let original = fixture.membership(1, ALLOWED);
    let context = fixture.control.snapshot().context;
    let stale = Err(Error::Chat(control::Error::Stale.into()));
    let no_lookup = |_, _, _| panic!("stale notification reached identity lookup");
    fixture
        .control
        .update(context, 1, Update::Placement(SIDE))
        .unwrap();
    fixture
        .control
        .update(context, 2, Update::Placement(ROOM))
        .unwrap();
    assert_eq!(fixture.notify(original, 2, NOTICE, no_lookup), stale);
    let previous = fixture.membership(2, ALLOWED);

    fixture.control.update(context, 3, Update::Lost).unwrap();
    let candidate = Context::new(context.server, context.identity, id(2));
    fixture
        .chat
        .reconnect(&mut fixture.control, candidate, ROOM, &fixture.keys)
        .unwrap();
    let current = fixture.membership(1, ALLOWED);
    assert_eq!(fixture.notify(previous, 2, NOTICE, no_lookup), stale);
    assert_eq!(
        receive_channel_text(
            &mut fixture.chat,
            &fixture.control,
            AuthenticatedNotification {
                context,
                scope: current,
                sequence: id(2),
                bytes: NOTICE
            },
            no_lookup,
        ),
        stale
    );
    assert_eq!(fixture.chat.history().count(), 0);
    fixture
        .notify(current, 2, NOTICE, |_, _, _| mapped(PEER))
        .unwrap();
    assert_eq!(fixture.chat.history().next().unwrap().sequence(), id(2));
}

#[test]
fn rejects_ambiguous_fields_before_identity_lookup() {
    let mut fixture = Fixture::new();
    let scope = fixture.membership(1, ALLOWED);
    let ambiguous_fields = [
        "targetmode=2",
        "msg=hi",
        "invokerid=9",
        "invokername=Riley",
        "target=21",
        "targetid=21",
        "cid=21",
        "invokeruid=fixture invokeruid=fixture",
        "invokeruid=fixture invokeruid=other",
        "timestamp=0 timestamp=0",
        "timestamp=1 timestamp=2",
        "invokeruid=fixture timestamp=7 target=21",
        "invokeruid=",
        r"invokeruid=fixture\speer",
        r"invokeruid=fixture\tpeer",
        r"invokeruid=fixture\qpeer",
        "timestamp=",
        "timestamp=-1",
        "timestamp=+1",
        "timestamp=1.5",
        "timestamp=18446744073709551616",
        r"timestamp=1\s2",
        "",
        "bare",
    ];
    for (sequence, field) in (2..).zip(ambiguous_fields) {
        let raw = format!("{} {field}", std::str::from_utf8(NOTICE).unwrap());
        assert_eq!(
            fixture.notify(scope, sequence, raw.as_bytes(), |_, _, _| panic!()),
            Err(Error::Malformed)
        );
    }
    for (mode, text, slot, name) in [
        ("2", "hi", "0", "Riley"),
        ("2", "hi", "09", "Riley"),
        ("2", "hi", "65536", "Riley"),
        ("2", "hi", "+9", "Riley"),
        ("2", "hi", "9", r"Ri\qley"),
        ("2", "multi|row", "9", "Riley"),
        ("2", "hi\nthere", "9", "Riley"),
        ("2", "", "9", "Riley"),
        ("2", r"bad\q", "9", "Riley"),
        ("2", "bad\\", "9", "Riley"),
    ] {
        let raw = format!(
            "notifytextmessage targetmode={mode} msg={text} invokerid={slot} invokername={name}"
        );
        assert_eq!(
            decode_notification(raw.as_bytes()).err(),
            Some(Error::Malformed)
        );
    }
    for mode in ["1", "3", "02", "+2"] {
        let raw =
            format!("notifytextmessage targetmode={mode} msg=hi invokerid=9 invokername=Riley");
        assert_eq!(
            decode_notification(raw.as_bytes()).err(),
            Some(Error::WrongMode)
        );
    }
    assert_eq!(
        decode_notification(b"notifytextmessage targetmode=2 msg=\xff invokerid=9 invokername=A")
            .err(),
        Some(Error::Malformed)
    );
    assert_eq!(
        decode_notification(b"sendtextmessage targetmode=2 msg=hi").err(),
        Some(Error::UnexpectedCommand)
    );
    assert_eq!(
        decode_notification(b"notifytextmessage targetmode=2 msg=hi invokerid=9").err(),
        Some(Error::Malformed)
    );
    assert_eq!(fixture.chat.history().count(), 0);
}

#[test]
fn preserves_utf8_and_checks_decoded_and_encoded_bounds() {
    let mut fixture = Fixture::new();
    let scope = fixture.membership(1, ALLOWED);
    let escaped = r"\scafé\p\\s\/=\a\b\f\n\r\t\v🦀\s";
    let raw =
        format!("notifytextmessage invokername=Synthetic invokerid=9 msg={escaped} targetmode=2");
    fixture
        .notify(scope, 2, raw.as_bytes(), |_, _, _| mapped(PEER))
        .unwrap();
    let message = fixture.chat.history().next().unwrap();
    assert_eq!(message.text(), " café|\\s/=\u{7}\u{8}\u{c}\n\r\t\u{b}🦀 ");
    assert!(!format!("{message:?}").contains("café"));

    for (value, expected_len) in [(r"\s", MAX_TEXT_BYTES), ("é", MAX_TEXT_BYTES / 2)] {
        let raw = |count| {
            format!(
                "notifytextmessage targetmode=2 msg={} invokerid=9 invokername=Synthetic",
                value.repeat(count)
            )
        };
        let accepted = raw(expected_len);
        assert_eq!(
            decode_notification(accepted.as_bytes())
                .unwrap()
                .message
                .len(),
            MAX_TEXT_BYTES
        );
        assert_eq!(
            decode_notification(raw(expected_len + 1).as_bytes()).err(),
            Some(Error::Limit)
        );
    }
    let oversized_uid = format!(
        "{} invokeruid={}",
        std::str::from_utf8(NOTICE).unwrap(),
        "a".repeat(MAX_UID_BYTES + 1)
    );
    assert_eq!(
        decode_notification(oversized_uid.as_bytes()).err(),
        Some(Error::Limit)
    );
    assert_eq!(
        decode_notification(&vec![b'x'; MAX_NOTIFICATION_BYTES + 1]).err(),
        Some(Error::Limit)
    );
}
