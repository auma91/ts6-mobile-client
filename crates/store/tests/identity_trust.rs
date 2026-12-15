use std::cell::{Cell, RefCell};
use std::num::NonZeroU64;
use ts6_session::control::{AudioCapture, Command, Context, Control, Error, Phase, Update};
use ts6_session::ports::{AudioSource, Clock, Transport};
use ts6_session::RequestId;
use ts6_store::{
    Bookmark, KeyPort, LegacyRecords, MigrationError, PeerFingerprint, SchemaVersion, Scope, Store,
    StoreError,
};

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn context(epoch: u64) -> Context {
    Context::new(id(1), id(2), id(epoch))
}

fn peer(value: u8) -> PeerFingerprint {
    PeerFingerprint::new([value; 32])
}

struct Keys {
    calls: RefCell<Vec<Scope>>,
    result: Cell<Result<NonZeroU64, Error>>,
}

impl Keys {
    fn new(handle: NonZeroU64) -> Self {
        Self {
            calls: RefCell::default(),
            result: Cell::new(Ok(handle)),
        }
    }
}

impl KeyPort for Keys {
    fn unlock(&self, server: NonZeroU64, identity: NonZeroU64) -> Result<NonZeroU64, Error> {
        self.calls.borrow_mut().push(Scope::new(server, identity));
        self.result.get()
    }
}

struct Connection<'a> {
    attempts: &'a RefCell<Vec<Context>>,
    disconnected: &'a RefCell<Vec<Context>>,
}

impl Transport for Connection<'_> {
    fn enqueue(&mut self, _: Command) -> Result<(), Error> {
        panic!("unexpected command")
    }

    fn complete(&mut self, _: Context, _: RequestId) {
        panic!("unexpected completion")
    }

    fn cancel(&mut self, _: Context, _: RequestId) {
        panic!("unexpected cancellation")
    }

    fn disconnect(&mut self, context: Context) {
        let mut attempts = self.attempts.borrow_mut();
        let index = attempts.iter().position(|entry| *entry == context).unwrap();
        attempts.remove(index);
        self.disconnected.borrow_mut().push(context);
    }
}

// Mirror the transport handoff only after a successful Control admission.
fn bind(attempts: &RefCell<Vec<Context>>, candidate: Context, issued: Context) -> Context {
    assert_eq!(
        Context::new(issued.server, issued.identity, issued.epoch),
        candidate
    );
    assert_ne!(candidate, issued);
    let mut attempts = attempts.borrow_mut();
    *attempts
        .iter_mut()
        .find(|entry| **entry == candidate)
        .unwrap() = issued;
    issued
}

struct Audio<'a>(&'a Cell<usize>);

impl AudioSource for Audio<'_> {
    fn start(&mut self, _: AudioCapture) -> Result<(), Error> {
        panic!("unexpected capture")
    }

    fn stop_and_purge(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

struct FixedClock;

impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        0
    }
}

#[test]
fn admission_checks_peer_scope_and_lock_before_platform_unlock() {
    let initial = context(1);
    let scope = Scope::new(initial.server, initial.identity);
    let handle = id(31);
    let platform = Keys::new(handle);
    let mut store = Store::default();
    store.register_profile(initial.identity, handle).unwrap();

    assert_eq!(
        store.check_peer(scope, Some(peer(1))),
        Err(StoreError::UntrustedPeer)
    );
    assert_eq!(
        store
            .connection_keys(initial, Some(peer(1)), &platform)
            .unlock_for_attempt(initial),
        Err(Error::Unverified)
    );

    store.confirm_peer(scope, None, peer(1)).unwrap();
    assert_eq!(
        store
            .connection_keys(initial, Some(peer(1)), &platform)
            .unlock_for_attempt(initial),
        Err(Error::KeyUnavailable)
    );
    assert!(platform.calls.borrow().is_empty());

    store
        .unlock_profile(scope, Some(peer(1)), &platform)
        .unwrap();
    platform.calls.borrow_mut().clear();
    let approved = store.connection_keys(initial, Some(peer(1)), &platform);
    assert_eq!(
        approved.unlock(initial.server, initial.identity),
        Err(Error::Unverified)
    );
    assert_eq!(
        approved.unlock_for_attempt(Context::new(id(9), initial.identity, initial.epoch)),
        Err(Error::WrongTarget)
    );
    assert_eq!(
        approved.unlock_for_attempt(Context::new(initial.server, id(9), initial.epoch)),
        Err(Error::WrongTarget)
    );
    assert!(platform.calls.borrow().is_empty());

    let unrelated = context(20);
    let attempts = RefCell::new(vec![unrelated]);
    let disconnected = RefCell::new(Vec::new());
    let stops = Cell::new(0);
    for (epoch, observation) in [(1, None), (2, Some(peer(2)))] {
        let attempt = context(epoch);
        attempts.borrow_mut().push(attempt);
        let keys = store.connection_keys(attempt, observation, &platform);
        let result = Control::ready(
            attempt,
            id(5),
            &keys,
            Connection {
                attempts: &attempts,
                disconnected: &disconnected,
            },
            Audio(&stops),
            FixedClock,
        );
        assert!(matches!(result, Err(Error::Unverified)));
    }
    assert!(platform.calls.borrow().is_empty());
    assert_eq!(*attempts.borrow(), [unrelated]);
    assert_eq!(*disconnected.borrow(), [context(1), context(2)]);
    assert_eq!(stops.get(), 2);
    assert_eq!(
        store.check_peer(scope, Some(peer(2))),
        Err(StoreError::ChangedPeer)
    );
    assert_eq!(approved.unlock_for_attempt(initial), Ok(handle));
    assert_eq!(approved.unlock_for_attempt(initial), Err(Error::Stale));
    assert!(platform.calls.borrow().iter().copied().eq([scope]));
}

#[test]
fn reconnect_requires_fresh_peer_evidence_for_its_epoch() {
    let first = context(1);
    let reused = context(2);
    let unused = context(3);
    let mismatched = context(4);
    let fresh = context(5);
    let scope = Scope::new(first.server, first.identity);
    let handle = id(31);
    let platform = Keys::new(handle);
    let mut store = Store::default();
    store.register_profile(first.identity, handle).unwrap();
    store.confirm_peer(scope, None, peer(1)).unwrap();
    store
        .unlock_profile(scope, Some(peer(1)), &platform)
        .unwrap();
    platform.calls.borrow_mut().clear();

    let attempts = RefCell::new(vec![first]);
    let disconnected = RefCell::new(Vec::new());
    let stops = Cell::new(0);
    let first_keys = store.connection_keys(first, Some(peer(1)), &platform);
    let mut control = Control::ready(
        first,
        id(5),
        &first_keys,
        Connection {
            attempts: &attempts,
            disconnected: &disconnected,
        },
        Audio(&stops),
        FixedClock,
    )
    .unwrap();
    let first = bind(&attempts, first, control.snapshot().context);
    let candidate = context(1);
    let candidate_keys = store.connection_keys(candidate, Some(peer(1)), &platform);
    assert_eq!(candidate_keys.unlock_for_attempt(first), Err(Error::Stale));
    let issued_keys = store.connection_keys(first, Some(peer(1)), &platform);
    assert_eq!(issued_keys.unlock_for_attempt(candidate), Err(Error::Stale));
    assert_eq!(issued_keys.unlock_for_attempt(first), Err(Error::Stale));
    assert_eq!(platform.calls.borrow().len(), 1);
    control.update(first, 1, Update::Lost).unwrap();

    attempts.borrow_mut().push(reused);
    assert_eq!(
        (
            control.reconnect(reused, id(5), &first_keys),
            platform.calls.borrow().len(),
        ),
        (Err(Error::Stale), 1)
    );

    let unused_keys = store.connection_keys(unused, Some(peer(1)), &platform);
    attempts.borrow_mut().extend([unused, mismatched]);
    assert_eq!(
        control.reconnect(mismatched, id(5), &unused_keys),
        Err(Error::Stale)
    );
    assert_eq!(platform.calls.borrow().len(), 1);
    assert_eq!(control.snapshot().context, first);
    assert_eq!(control.snapshot().view.phase, Phase::Reconnecting);
    assert_eq!(*attempts.borrow(), [unused]);
    assert_eq!(*disconnected.borrow(), [first, reused, mismatched]);

    attempts.borrow_mut().push(fresh);
    control
        .reconnect(
            fresh,
            id(6),
            &store.connection_keys(fresh, Some(peer(1)), &platform),
        )
        .unwrap();
    assert_eq!(platform.calls.borrow().len(), 2);
    let fresh = bind(&attempts, fresh, control.snapshot().context);
    assert_eq!(control.snapshot().view.phase, Phase::Ready);
    assert!(!control.snapshot().view.microphone_open);
    control.close();
    assert_eq!(*attempts.borrow(), [unused]);
    assert_eq!(*disconnected.borrow(), [first, reused, mismatched, fresh]);
}

#[test]
fn failed_platform_unlock_retires_only_attempted_epoch_and_requires_fresh_epoch() {
    let failed = context(1);
    let first = context(2);
    let scope = Scope::new(first.server, first.identity);
    let mut store = Store::default();
    let handle = id(31);
    let platform = Keys::new(handle);
    store.register_profile(first.identity, handle).unwrap();
    store.confirm_peer(scope, None, peer(1)).unwrap();
    store
        .unlock_profile(scope, Some(peer(1)), &platform)
        .unwrap();
    let attempts = RefCell::new(vec![failed]);
    let disconnected = RefCell::new(Vec::new());
    let stops = Cell::new(0);
    platform.result.set(Err(Error::KeyUnavailable));
    let result = Control::ready(
        failed,
        id(5),
        &store.connection_keys(failed, Some(peer(1)), &platform),
        Connection {
            attempts: &attempts,
            disconnected: &disconnected,
        },
        Audio(&stops),
        FixedClock,
    );
    assert!(matches!(result, Err(Error::KeyUnavailable)));
    assert!(attempts.borrow().is_empty());
    assert_eq!(*disconnected.borrow(), [failed]);

    platform.result.set(Ok(handle));
    attempts.borrow_mut().push(first);
    let mut control = Control::ready(
        first,
        id(5),
        &store.connection_keys(first, Some(peer(1)), &platform),
        Connection {
            attempts: &attempts,
            disconnected: &disconnected,
        },
        Audio(&stops),
        FixedClock,
    )
    .unwrap();
    assert_eq!(control.snapshot().view.phase, Phase::Ready);
    assert!(!control.snapshot().view.microphone_open);
    let first = bind(&attempts, first, control.snapshot().context);
    control.update(first, 1, Update::Lost).unwrap();

    let changed = context(3);
    attempts.borrow_mut().push(changed);
    let call_count = platform.calls.borrow().len();
    let changed_keys = store.connection_keys(changed, Some(peer(2)), &platform);
    assert_eq!(
        control.reconnect(changed, id(5), &changed_keys),
        Err(Error::Unverified)
    );
    assert_eq!(platform.calls.borrow().len(), call_count);

    let wrong_handle = context(4);
    attempts.borrow_mut().push(wrong_handle);
    platform.result.set(Ok(id(32)));
    let keys = store.connection_keys(wrong_handle, Some(peer(1)), &platform);
    assert_eq!(
        control.reconnect(wrong_handle, id(5), &keys),
        Err(Error::KeyUnavailable)
    );

    let unavailable = context(5);
    attempts.borrow_mut().push(unavailable);
    platform.result.set(Err(Error::Busy));
    let keys = store.connection_keys(unavailable, Some(peer(1)), &platform);
    assert_eq!(
        control.reconnect(unavailable, id(5), &keys),
        Err(Error::Busy)
    );
    assert_eq!(control.snapshot().context, first);
    assert_eq!(control.snapshot().view.phase, Phase::Reconnecting);
    assert_eq!(
        *disconnected.borrow(),
        [failed, first, changed, wrong_handle, unavailable]
    );
    assert!(attempts.borrow().is_empty());

    platform.result.set(Ok(handle));
    let call_count = platform.calls.borrow().len();
    assert_eq!(keys.unlock_for_attempt(unavailable), Err(Error::Stale));
    assert_eq!(
        control.reconnect(unavailable, id(5), &keys),
        Err(Error::Stale)
    );
    assert_eq!(platform.calls.borrow().len(), call_count);
    let fresh = context(6);
    attempts.borrow_mut().push(fresh);
    control
        .reconnect(
            fresh,
            id(6),
            &store.connection_keys(fresh, Some(peer(1)), &platform),
        )
        .unwrap();
    let fresh = bind(&attempts, fresh, control.snapshot().context);
    assert_eq!(control.snapshot().view.phase, Phase::Ready);
    control.close();
    assert!(attempts.borrow().is_empty());
    assert_eq!(
        *disconnected.borrow(),
        [failed, first, changed, wrong_handle, unavailable, fresh]
    );
}

#[test]
fn explicit_replacement_lock_failed_unlock_and_delete_are_profile_local() {
    let mut store = Store::default();
    let attempt_a = context(1);
    let a = Scope::new(attempt_a.server, attempt_a.identity);
    let b = Scope::new(id(1), id(3));
    let attempt_b = Context::new(attempt_a.server, b.identity, attempt_a.epoch);
    let other_server = Scope::new(id(4), a.identity);
    let a_handle = id(31);
    let b_handle = id(32);
    let platform = Keys::new(a_handle);
    store.register_profile(a.identity, a_handle).unwrap();
    assert_eq!(
        store.register_profile(b.identity, a_handle),
        Err(StoreError::DuplicateHandle)
    );
    store.register_profile(b.identity, b_handle).unwrap();
    assert_eq!(
        store.register_profile(a.identity, id(33)),
        Err(StoreError::DuplicateProfile)
    );

    store.confirm_peer(a, None, peer(1)).unwrap();
    assert_eq!(
        store.check_peer(b, Some(peer(1))),
        Err(StoreError::UntrustedPeer)
    );
    assert_eq!(
        store.check_peer(other_server, Some(peer(1))),
        Err(StoreError::UntrustedPeer)
    );
    store.confirm_peer(b, None, peer(2)).unwrap();
    assert_eq!(
        store.confirm_peer(a, None, peer(3)),
        Err(StoreError::TrustConflict)
    );
    assert_eq!(
        store.confirm_peer(a, Some(peer(2)), peer(3)),
        Err(StoreError::TrustConflict)
    );
    assert_eq!(store.check_peer(a, Some(peer(1))), Ok(()));
    let previous = store.pinned_peer(a).unwrap();
    assert!(previous == Some(peer(1)));
    store.confirm_peer(a, previous, peer(3)).unwrap();
    assert_eq!(
        store.check_peer(a, Some(peer(1))),
        Err(StoreError::ChangedPeer)
    );
    assert_eq!(store.check_peer(b, Some(peer(2))), Ok(()));

    store.unlock_profile(a, Some(peer(3)), &platform).unwrap();
    platform.result.set(Ok(b_handle));
    store.unlock_profile(b, Some(peer(2)), &platform).unwrap();
    assert_eq!(
        store.unlock_profile(a, Some(peer(3)), &platform),
        Err(StoreError::KeyPort(Error::KeyUnavailable))
    );
    let before = platform.calls.borrow().len();
    assert_eq!(
        store
            .connection_keys(attempt_a, Some(peer(3)), &platform)
            .unlock_for_attempt(attempt_a),
        Err(Error::KeyUnavailable)
    );
    assert_eq!(platform.calls.borrow().len(), before);
    assert_eq!(
        store
            .connection_keys(attempt_b, Some(peer(2)), &platform)
            .unlock_for_attempt(attempt_b),
        Ok(b_handle)
    );

    platform.result.set(Ok(a_handle));
    store.unlock_profile(a, Some(peer(3)), &platform).unwrap();
    store.lock_profile(a.identity).unwrap();
    let before = platform.calls.borrow().len();
    assert_eq!(
        store
            .connection_keys(attempt_a, Some(peer(3)), &platform)
            .unlock_for_attempt(attempt_a),
        Err(Error::KeyUnavailable)
    );
    store.delete_profile(a.identity).unwrap();
    assert_eq!(
        store
            .connection_keys(attempt_a, Some(peer(3)), &platform)
            .unlock_for_attempt(attempt_a),
        Err(Error::KeyUnavailable)
    );
    assert_eq!(platform.calls.borrow().len(), before);
    store.register_profile(a.identity, a_handle).unwrap();
    assert_eq!(
        store.check_peer(a, Some(peer(3))),
        Err(StoreError::UntrustedPeer)
    );
    assert_eq!(store.check_peer(b, Some(peer(2))), Ok(()));
}

#[test]
fn bookmarks_and_opt_in_recents_are_isolated_and_delete_with_profile() {
    let mut store = Store::default();
    let a = Scope::new(id(1), id(2));
    let b = Scope::new(a.server, id(3));
    let other = Scope::new(id(4), a.identity);
    let bookmark = id(20);
    store.register_profile(a.identity, id(31)).unwrap();
    store.register_profile(b.identity, id(32)).unwrap();
    for (scope, endpoint) in [(a, "a.invalid"), (b, "b.invalid"), (other, "other.invalid")] {
        assert!(store
            .put_bookmark(scope, Bookmark::new(bookmark, endpoint.into()))
            .unwrap()
            .is_none());
    }
    assert_eq!(
        store.bookmark(a, bookmark).unwrap().unwrap().endpoint(),
        "a.invalid"
    );
    assert_eq!(
        store.bookmark(b, bookmark).unwrap().unwrap().endpoint(),
        "b.invalid"
    );
    assert_eq!(
        store
            .remove_bookmark(other, bookmark)
            .unwrap()
            .unwrap()
            .endpoint(),
        "other.invalid"
    );
    assert!(store.bookmark(other, bookmark).unwrap().is_none());
    assert!(matches!(
        store.bookmark(Scope::new(a.server, id(99)), bookmark),
        Err(StoreError::MissingProfile)
    ));

    let keys = Keys::new(id(31));
    store.confirm_peer(a, None, peer(1)).unwrap();
    assert_eq!(
        store.record_recent(a, Some(peer(1))),
        Err(StoreError::ProfileLocked)
    );
    store.unlock_profile(a, Some(peer(1)), &keys).unwrap();
    store.record_recent(a, Some(peer(1))).unwrap();
    assert!(store.recents(a.identity).unwrap().is_empty());
    store.set_recents_enabled(a.identity, true).unwrap();
    assert_eq!(
        store.record_recent(a, Some(peer(2))),
        Err(StoreError::ChangedPeer)
    );
    for server in 10..20 {
        let scope = Scope::new(id(server), a.identity);
        store.confirm_peer(scope, None, peer(1)).unwrap();
        store.record_recent(scope, Some(peer(1))).unwrap();
    }
    let repeated = Scope::new(id(14), a.identity);
    store.record_recent(repeated, Some(peer(1))).unwrap();
    let expected = [14, 19, 18, 17, 16, 15, 13, 12].map(id);
    assert_eq!(store.recents(a.identity).unwrap(), expected);
    assert!(store.recents(b.identity).unwrap().is_empty());
    store.set_recents_enabled(a.identity, false).unwrap();
    store.record_recent(a, Some(peer(1))).unwrap();
    assert!(store.recents(a.identity).unwrap().is_empty());

    store.set_recents_enabled(a.identity, true).unwrap();
    store.record_recent(a, Some(peer(1))).unwrap();
    store.delete_profile(a.identity).unwrap();
    store.register_profile(a.identity, id(31)).unwrap();
    assert!(store.bookmark(a, bookmark).unwrap().is_none());
    assert!(store.recents(a.identity).unwrap().is_empty());
    assert_eq!(
        store.bookmark(b, bookmark).unwrap().unwrap().endpoint(),
        "b.invalid"
    );
    assert!(Store::default().recents(a.identity).is_err());
}

#[test]
fn migration_publishes_only_after_commit_and_can_retry_from_original_records() {
    let attempt = context(1);
    let a = Scope::new(attempt.server, attempt.identity);
    let b = Scope::new(a.server, id(3));
    let bookmark = id(20);
    let mut store = Store::from_v1(LegacyRecords {
        profiles: vec![(a.identity, id(31)), (b.identity, id(32))],
        peers: vec![(a, peer(1)), (b, peer(2))],
        bookmarks: vec![
            (a, Bookmark::new(bookmark, "a.invalid".into())),
            (b, Bookmark::new(bookmark, "b.invalid".into())),
        ],
    });
    let keys = Keys::new(id(31));
    assert_eq!(store.schema_version(), SchemaVersion::V1);
    assert_eq!(store.migrate(|| false), Err(MigrationError::CommitAborted));
    assert_eq!(store.schema_version(), SchemaVersion::V1);
    assert!(matches!(
        store.bookmark(a, bookmark),
        Err(StoreError::MigrationRequired)
    ));
    assert_eq!(
        store
            .connection_keys(attempt, Some(peer(1)), &keys)
            .unlock_for_attempt(attempt),
        Err(Error::KeyUnavailable)
    );
    assert!(keys.calls.borrow().is_empty());

    store.migrate(|| true).unwrap();
    assert_eq!(store.schema_version(), SchemaVersion::V2);
    assert_eq!(
        store.bookmark(a, bookmark).unwrap().unwrap().endpoint(),
        "a.invalid"
    );
    assert_eq!(
        store.bookmark(b, bookmark).unwrap().unwrap().endpoint(),
        "b.invalid"
    );
    assert_eq!(store.check_peer(a, Some(peer(1))), Ok(()));
    assert!(store.pinned_peer(a).unwrap() == Some(peer(1)));
    assert_eq!(store.check_peer(b, Some(peer(2))), Ok(()));
    assert_eq!(
        store.check_peer(b, Some(peer(1))),
        Err(StoreError::ChangedPeer)
    );
    assert!(store.recents(a.identity).unwrap().is_empty());
    assert_eq!(
        store
            .connection_keys(attempt, Some(peer(1)), &keys)
            .unlock_for_attempt(attempt),
        Err(Error::KeyUnavailable)
    );
    assert!(keys.calls.borrow().is_empty());
    store.unlock_profile(a, Some(peer(1)), &keys).unwrap();
    assert_eq!(
        store
            .connection_keys(attempt, Some(peer(1)), &keys)
            .unlock_for_attempt(attempt),
        Ok(id(31))
    );
    store
        .migrate(|| panic!("current schema should skip commit"))
        .unwrap();
    assert_eq!(
        store
            .connection_keys(attempt, Some(peer(1)), &keys)
            .unlock_for_attempt(attempt),
        Ok(id(31))
    );
}

#[test]
fn migration_never_commits_duplicate_bookmarks_or_orphaned_and_ambiguous_references() {
    let scope = Scope::new(id(1), id(2));
    let profile = (scope.identity, id(31));
    let bookmark = id(20);
    for (legacy, error) in [
        (
            LegacyRecords {
                profiles: vec![profile, profile],
                ..Default::default()
            },
            StoreError::DuplicateProfile,
        ),
        (
            LegacyRecords {
                profiles: vec![profile, (id(3), profile.1)],
                ..Default::default()
            },
            StoreError::DuplicateHandle,
        ),
        (
            LegacyRecords {
                peers: vec![(scope, peer(1))],
                ..Default::default()
            },
            StoreError::MissingProfile,
        ),
        (
            LegacyRecords {
                profiles: vec![profile],
                peers: vec![(scope, peer(1)), (scope, peer(2))],
                ..Default::default()
            },
            StoreError::TrustConflict,
        ),
        (
            LegacyRecords {
                bookmarks: vec![(scope, Bookmark::new(bookmark, "a.invalid".into()))],
                ..Default::default()
            },
            StoreError::MissingProfile,
        ),
        (
            LegacyRecords {
                profiles: vec![profile],
                peers: vec![(scope, peer(1))],
                bookmarks: vec![
                    (scope, Bookmark::new(bookmark, "a.invalid".into())),
                    (scope, Bookmark::new(bookmark, "b.invalid".into())),
                ],
            },
            StoreError::DuplicateBookmark,
        ),
    ] {
        let mut store = Store::from_v1(legacy);
        for _ in 0..2 {
            assert_eq!(
                store.migrate(|| panic!("validation must precede commit")),
                Err(MigrationError::InvalidRecords(error))
            );
            assert_eq!(store.schema_version(), SchemaVersion::V1);
            assert_eq!(
                store.check_peer(scope, Some(peer(1))),
                Err(StoreError::MigrationRequired)
            );
        }
    }
}
