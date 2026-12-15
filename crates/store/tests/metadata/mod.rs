use super::*;
use ts6_store::{MetadataError, MAX_METADATA_BYTES};

fn save(store: &Store) -> Vec<u8> {
    let mut synthetic_snapshot = Vec::new();
    store
        .checkpoint(id(7), |bytes| {
            synthetic_snapshot.extend_from_slice(bytes);
            true
        })
        .unwrap();
    synthetic_snapshot
}

#[test]
fn reopen_keeps_pins_and_scoped_metadata_but_never_unlocks_or_reuses_consent() {
    let a = Scope::new(id(1), id(2));
    let b = Scope::new(id(1), id(3));
    let inventory = [(b.identity, id(32)), (a.identity, id(31))];
    let platform = Keys::new(id(31));
    let mut store = Store::from_v1(LegacyRecords {
        profiles: inventory.to_vec(),
        peers: vec![(a, peer(1)), (b, peer(2))],
        bookmarks: vec![(b, Bookmark::new(id(8), "2001:db8::1".into()))],
    });
    store.migrate(|| true).unwrap();
    store
        .put_bookmark(a, Bookmark::new(id(8), "voice.example.test:9000".into()))
        .unwrap();
    store.unlock_profile(a, Some(peer(1)), &platform).unwrap();
    store.set_recents_enabled(a.identity, true).unwrap();
    store.record_recent(a, Some(peer(1))).unwrap();
    let old = store.prepare_peer(a, peer(3)).unwrap();
    let registration = store.profile_instance(a.identity).unwrap();
    let bytes = save(&store);
    drop(store);

    let mut restored = Store::reopen(&bytes, id(7), &inventory).unwrap();
    assert_ne!(restored.profile_instance(a.identity).unwrap(), registration);
    assert_eq!(restored.confirm_peer(old), Err(StoreError::TrustConflict));
    assert_eq!(
        restored.record_recent(a, Some(peer(1))),
        Err(StoreError::ProfileLocked)
    );
    assert_eq!(
        restored.check_peer(a, Some(peer(2))),
        Err(StoreError::ChangedPeer)
    );
    assert_eq!(restored.check_peer(b, Some(peer(2))), Ok(()));
    assert_eq!(restored.recents(a.identity).unwrap(), &[a.server]);
    assert!(restored.recents(b.identity).unwrap().is_empty());
    assert_eq!(
        restored
            .bookmark(a, id(8))
            .unwrap()
            .unwrap()
            .address()
            .unwrap()
            .explicit_port()
            .unwrap()
            .get(),
        9000
    );
    assert!(matches!(
        restored.bookmark(b, id(8)).unwrap().unwrap().address(),
        Err(StoreError::InvalidEndpoint)
    ));
    assert_eq!(save(&restored), bytes);
    restored
        .unlock_profile(a, Some(peer(1)), &platform)
        .unwrap();
    restored.record_recent(a, Some(peer(1))).unwrap();
}

#[test]
fn stale_truncated_or_mismatched_snapshots_never_publish_a_partial_store() {
    let mut store = Store::default();
    let inventory = [(id(2), id(31))];
    store.register_profile(id(2), id(31)).unwrap();
    let scope = Scope::new(id(1), id(2));
    pin(&mut store, scope, peer(2));
    store
        .put_bookmark(scope, Bookmark::new(id(8), "voice.example.test".into()))
        .unwrap();
    let mut bytes = save(&store);
    for end in 0..bytes.len() {
        assert!(Store::reopen(&bytes[..end], id(7), &inventory).is_err());
    }
    for wrong in [
        vec![],
        vec![(id(2), id(5))],
        vec![(id(3), id(31))],
        inventory.repeat(2),
    ] {
        assert!(matches!(
            Store::reopen(&bytes, id(7), &wrong),
            Err(MetadataError::Inventory)
        ));
    }
    assert!(matches!(
        Store::reopen(&bytes, id(8), &inventory),
        Err(MetadataError::Stale)
    ));
    assert!(matches!(
        Store::reopen(&vec![0; MAX_METADATA_BYTES + 1], id(7), &inventory),
        Err(MetadataError::TooLarge)
    ));
    bytes.push(0);
    assert!(Store::reopen(&bytes, id(7), &inventory).is_err());
    bytes.pop();
    bytes[0] ^= 1;
    assert!(Store::reopen(&bytes, id(7), &inventory).is_err());
}

#[test]
fn pending_backup_and_oversized_metadata_never_invoke_the_commit_port() {
    let mut store = Store::default();
    let confirmation = store.prepare_identity_restore(id(4)).unwrap();
    assert_eq!(
        store.checkpoint(id(1), |_| panic!()),
        Err(MetadataError::Busy)
    );
    store.cancel_backup(&confirmation).unwrap();
    assert!(store.checkpoint(id(1), |_| true).is_ok());
    let mut legacy = Store::from_v1(LegacyRecords {
        profiles: vec![(id(1), id(2))],
        bookmarks: vec![(
            Scope::new(id(3), id(1)),
            Bookmark::new(id(4), "x".repeat(MAX_METADATA_BYTES)),
        )],
        ..Default::default()
    });
    assert_eq!(
        legacy.migrate(|| panic!()),
        Err(MigrationError::InvalidRecords(StoreError::MetadataFull))
    );
    assert_eq!(legacy.schema_version(), SchemaVersion::V1);
}

#[test]
fn unsaved_bookmark_removal_cannot_break_journal_recovery() {
    let mut store = Store::default();
    let scope = Scope::new(id(3), id(1));
    store.register_profile(scope.identity, id(2)).unwrap();
    let host = [63, 63, 63, 50].map(|size| "a".repeat(size)).join(".");
    for n in 1..=4002 {
        store
            .put_bookmark(scope, Bookmark::new(id(n), host.clone()))
            .unwrap();
    }
    // Leave fewer bytes than an empty profile requires in the details budget.
    store
        .put_bookmark(scope, Bookmark::new(id(4003), "voice.example.test".into()))
        .unwrap();
    let bytes = save(&store);
    assert_eq!(
        store
            .put_bookmark(scope, Bookmark::new(id(5000), "new.invalid".into()))
            .err(),
        Some(StoreError::MetadataFull)
    );
    let proposed = store.prepare_peer(scope, peer(1)).unwrap();
    assert_eq!(store.confirm_peer(proposed), Err(StoreError::MetadataFull));
    assert_eq!(store.check_profile_capacity(id(3)), Ok(()));
    store.remove_bookmark(scope, id(1)).unwrap();
    store.register_profile(id(3), id(4)).unwrap();
    assert_eq!(
        store.checkpoint(id(8), |_| false),
        Err(MetadataError::Commit)
    );
    let current = [(id(1), id(2)), (id(3), id(4))];
    let restored = Store::recover_inventory(&bytes, id(7), &current, &[], &current[1..]).unwrap();
    assert_eq!(
        restored.bookmark(scope, id(1)).unwrap().unwrap().endpoint(),
        host
    );
    let recovered = save(&restored);
    assert_eq!(recovered.len(), bytes.len() + 29);
    assert!(Store::reopen(&recovered, id(7), &current).is_ok());
}

#[test]
fn oversized_legacy_rows_can_be_returned_intact_for_repair_and_retry() {
    let scope = Scope::new(id(3), id(1));
    let host = [63, 63, 63, 50].map(|size| "a".repeat(size)).join(".");
    let mut store = Store::from_v1(LegacyRecords {
        profiles: vec![(id(1), id(2))],
        bookmarks: (1..=4003)
            .map(|n| (scope, Bookmark::new(id(n), host.clone())))
            .collect(),
        ..Default::default()
    });
    assert_eq!(
        store.migrate(|| panic!()),
        Err(MigrationError::InvalidRecords(StoreError::MetadataFull))
    );
    let Ok(mut rows) = store.into_legacy_records() else {
        panic!("legacy rows lost")
    };
    assert_eq!(rows.bookmarks.len(), 4003);
    assert_eq!(rows.bookmarks.pop().unwrap().1.endpoint(), host);
    let mut repaired = Store::from_v1(rows);
    repaired.migrate(|| true).unwrap();
    let Err(repaired) = repaired.into_legacy_records() else {
        panic!("current store was consumed")
    };
    assert_eq!(
        repaired.bookmark(scope, id(1)).unwrap().unwrap().endpoint(),
        host
    );
    assert!(save(&repaired).len() <= MAX_METADATA_BYTES);
}

#[test]
fn registration_limit_matches_snapshot_recovery_and_native_preflight() {
    let mut store = Store::default();
    let last = ts6_store::MAX_PROFILES as u64;
    let inventory: Vec<_> = (1..=last).map(|i| (id(i), id(i + 1000))).collect();
    for &(identity, handle) in &inventory {
        store.register_profile(identity, handle).unwrap();
    }
    let bytes = save(&store);
    assert_eq!(
        store.check_profile_capacity(id(last + 1)),
        Err(StoreError::MetadataFull)
    );
    assert_eq!(
        store.prepare_identity_restore(id(last + 1)),
        Err(StoreError::MetadataFull.into())
    );
    assert_eq!(
        store.register_profile(id(last + 1), id(last + 1001)),
        Err(StoreError::MetadataFull)
    );
    let fresh = Store::reopen(&bytes, id(7), &inventory).unwrap();
    assert_eq!(save(&fresh), bytes);
    let mut too_many = inventory;
    too_many.push((id(last + 1), id(last + 1001)));
    assert!(matches!(
        Store::recover_inventory(&bytes, id(7), &too_many, &[], &too_many[last as usize..]),
        Err(MetadataError::TooLarge)
    ));
}

#[test]
fn failed_commit_retains_the_previous_generation_for_recovery() {
    let mut store = Store::default();
    let old = save(&store);
    store.register_profile(id(2), id(31)).unwrap();
    assert_eq!(
        store.checkpoint(id(8), |_| false),
        Err(MetadataError::Commit)
    );
    let current = [(id(2), id(31))];
    assert!(Store::reopen(&old, id(7), &current).is_err());
    let restored = Store::recover_inventory(&old, id(7), &current, &[], &current).unwrap();
    assert_eq!(restored.profile_instance(id(2)).unwrap().handle(), id(31));
    assert!(Store::recover_inventory(&old, id(7), &current, &[], &[(id(2), id(99))]).is_err());
    assert!(Store::recover_inventory(&old, id(7), &current, &[], &[]).is_err());
    assert!(Store::recover_inventory(&old, id(8), &current, &[], &current).is_err());
    assert!(store.profile_instance(id(2)).is_ok());
    let legacy = Store::from_v1(LegacyRecords::default());
    assert!(legacy.checkpoint(id(9), |_| panic!()).is_err());
}
