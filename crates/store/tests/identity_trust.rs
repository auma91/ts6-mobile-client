use std::cell::{Cell, RefCell};
use std::num::NonZeroU64;
use ts6_session::control::{AudioCapture, Command, Context, Control, Error, Phase, Update};
use ts6_session::ports::{AudioSource, Clock};
use ts6_session::transport::Failure;
use ts6_store::{
    Bookmark, KeyPort, LegacyRecords, MigrationError, PeerFingerprint, SchemaVersion, Scope, Store,
    StoreError,
};

mod driver;
mod metadata;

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

fn pin(store: &mut Store, scope: Scope, fingerprint: PeerFingerprint) {
    let review = store.prepare_peer(scope, fingerprint).unwrap();
    store.confirm_peer(review).unwrap();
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
fn pending_peer_review_rejects_foreign_profiles_and_intervening_pin_changes() {
    let scope = Scope::new(id(1), id(2));
    let mut store = Store::default();
    let mut foreign = Store::default();
    for owner in [&mut store, &mut foreign] {
        owner.register_profile(scope.identity, id(31)).unwrap();
    }
    let first_use = store.prepare_peer(scope, peer(1)).unwrap();
    let elsewhere = foreign.prepare_peer(scope, peer(1)).unwrap();
    assert_eq!(
        store.confirm_peer(elsewhere),
        Err(StoreError::TrustConflict)
    );
    assert!(store.pinned_peer(scope).unwrap().is_none());
    pin(&mut store, scope, peer(1));
    assert_eq!(
        store.confirm_peer(first_use),
        Err(StoreError::TrustConflict)
    );
    let obsolete = store.prepare_peer(scope, peer(3)).unwrap();
    assert!(obsolete.previous() == Some(peer(1)));
    pin(&mut store, scope, peer(2));
    pin(&mut store, scope, peer(1));
    assert_eq!(store.confirm_peer(obsolete), Err(StoreError::TrustConflict));
    assert!(store.pinned_peer(scope).unwrap() == Some(peer(1)));
}

#[test]
fn explicit_replacement_lock_and_failed_unlock_are_profile_local() {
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

    pin(&mut store, a, peer(1));
    assert_eq!(
        store.check_peer(b, Some(peer(1))),
        Err(StoreError::UntrustedPeer)
    );
    assert_eq!(
        store.check_peer(other_server, Some(peer(1))),
        Err(StoreError::UntrustedPeer)
    );
    pin(&mut store, b, peer(2));
    assert_eq!(store.check_peer(a, Some(peer(1))), Ok(()));
    let previous = store.pinned_peer(a).unwrap();
    assert!(previous == Some(peer(1)));
    let review = store.prepare_peer(a, peer(3)).unwrap();
    assert!(review.previous() == previous);
    store.confirm_peer(review).unwrap();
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
        driver::admit(&store, attempt_a, 3, &platform),
        Err(Failure::Authentication)
    );
    assert_eq!(platform.calls.borrow().len(), before);
    assert_eq!(driver::admit(&store, attempt_b, 2, &platform), Ok(()));

    platform.result.set(Ok(a_handle));
    store.unlock_profile(a, Some(peer(3)), &platform).unwrap();
    store.lock_profile(a.identity).unwrap();
    let before = platform.calls.borrow().len();
    assert_eq!(
        driver::admit(&store, attempt_a, 3, &platform),
        Err(Failure::Authentication)
    );
    assert_eq!(platform.calls.borrow().len(), before);
    assert_eq!(store.check_peer(b, Some(peer(2))), Ok(()));
}

#[test]
fn invalid_direct_entry_cannot_replace_a_profile_bookmark() {
    let mut store = Store::default();
    let scope = Scope::new(id(1), id(2));
    let profile = (scope.identity, id(31));
    store.register_profile(profile.0, profile.1).unwrap();
    let saved = id(20);
    let endpoint = "[2001:db8::7]:9990";
    store
        .put_bookmark(scope, Bookmark::new(saved, endpoint.into()))
        .unwrap();
    for invalid in [
        "",
        "voice.invalid:0",
        "voice.invalid:65536",
        "a@voice.invalid",
        "voice.invalid?x=y",
        "voice.invalid/path",
        "voice.invalid\n",
    ] {
        let entry = || Bookmark::new(saved, invalid.into());
        assert!(matches!(
            store.put_bookmark(scope, entry()),
            Err(StoreError::InvalidEndpoint)
        ));
        let previous = store.bookmark(scope, saved).unwrap().unwrap();
        assert_eq!(previous.endpoint(), endpoint);
        assert_eq!(
            previous.address().unwrap().explicit_port().unwrap().get(),
            9990
        );
    }
}

#[test]
fn unsupported_legacy_address_can_be_repaired_without_blocking_other_profiles() {
    let first = Scope::new(id(1), id(2));
    let other = Scope::new(id(1), id(3));
    let saved = id(20);
    let mut store = Store::from_v1(LegacyRecords {
        profiles: vec![(first.identity, id(31)), (other.identity, id(32))],
        peers: vec![(other, peer(1))],
        bookmarks: vec![
            (first, Bookmark::new(saved, "2001:db8::7".into())),
            (other, Bookmark::new(saved, "voice.example.test".into())),
        ],
    });
    assert_eq!(store.migrate(|| false), Err(MigrationError::CommitAborted));
    assert_eq!(store.schema_version(), SchemaVersion::V1);
    store.migrate(|| true).unwrap();
    assert_eq!(store.check_peer(other, Some(peer(1))), Ok(()));
    let unrelated = store.bookmark(other, saved).unwrap().unwrap();
    assert_eq!(unrelated.endpoint(), "voice.example.test");
    assert!(unrelated.address().is_ok());
    let original = store.bookmark(first, saved).unwrap().unwrap();
    assert_eq!(original.endpoint(), "2001:db8::7");
    assert!(matches!(
        original.address(),
        Err(StoreError::InvalidEndpoint)
    ));
    let repaired = Bookmark::new(saved, "[2001:db8::7]".into());
    assert!(store.put_bookmark(first, repaired).unwrap().is_some());
    assert!(store
        .bookmark(first, saved)
        .unwrap()
        .unwrap()
        .address()
        .is_ok());
}

#[test]
fn bookmarks_and_opt_in_recents_are_isolated() {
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
    pin(&mut store, a, peer(1));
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
        pin(&mut store, scope, peer(1));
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
    assert_eq!(store.recents(a.identity).unwrap(), [a.server]);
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
        store.prepare_profile_deletion(a.identity),
        Err(StoreError::MigrationRequired)
    ));
    assert!(matches!(
        store.bookmark(a, bookmark),
        Err(StoreError::MigrationRequired)
    ));
    assert_eq!(
        driver::admit(&store, attempt, 1, &keys),
        Err(Failure::Authentication)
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
        driver::admit(&store, attempt, 1, &keys),
        Err(Failure::Authentication)
    );
    assert!(keys.calls.borrow().is_empty());
    store.unlock_profile(a, Some(peer(1)), &keys).unwrap();
    assert_eq!(driver::admit(&store, attempt, 1, &keys), Ok(()));
    store
        .migrate(|| panic!("current schema should skip commit"))
        .unwrap();
    assert_eq!(driver::admit(&store, attempt, 1, &keys), Ok(()));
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
