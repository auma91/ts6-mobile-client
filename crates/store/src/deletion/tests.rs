use std::cell::{Cell, RefCell};

use super::*;
use crate::{Bookmark, KeyPort, LegacyRecords, PeerFingerprint, Scope};

fn id(value: u64) -> Id {
    Id::new(value).unwrap()
}

struct Keys {
    handle: Id,
    calls: Cell<usize>,
}

impl KeyPort for Keys {
    fn unlock(&self, _: Id, _: Id) -> Result<Id, Error> {
        self.calls.set(self.calls.get() + 1);
        Ok(self.handle)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    Retire,
    Destroy,
}

type Calls = RefCell<Vec<Call>>;

struct Sessions<'a> {
    calls: &'a Calls,
    active: Vec<(ProfileInstance, Id)>,
    interrupt_once: bool,
}

impl SessionRetirementPort for Sessions<'_> {
    fn retire_sessions(&mut self, profile: &ProfileInstance) -> Result<(), Error> {
        self.calls.borrow_mut().push(Call::Retire);
        if std::mem::take(&mut self.interrupt_once) {
            let first = self.active.iter().position(|(owner, _)| owner == profile);
            self.active.remove(first.unwrap());
            return Err(Error::Busy);
        }
        self.active.retain(|(owner, _)| owner != profile);
        Ok(())
    }
}

struct Material<'a> {
    calls: &'a Calls,
    owner: ProfileInstance,
    remaining: u8,
    lose_acknowledgement: bool,
}

impl ProfileDestructionPort for Material<'_> {
    fn destroy_material(&mut self, profile: &ProfileInstance) -> Result<(), Error> {
        self.calls.borrow_mut().push(Call::Destroy);
        if *profile != self.owner {
            return Err(Error::Stale);
        }
        if self.remaining > 1 {
            self.remaining -= 1;
            return Err(Error::Busy);
        }
        self.remaining = 0;
        if std::mem::take(&mut self.lose_acknowledgement) {
            return Err(Error::Busy);
        }
        Ok(())
    }
}

fn setup(store: &mut Store, identity: Id, keys: &Keys) -> (Scope, PeerFingerprint) {
    let scope = Scope::new(id(1), identity);
    let peer = PeerFingerprint::new([5; 32]);
    store.register_profile(identity, keys.handle).unwrap();
    store
        .confirm_peer(store.prepare_peer(scope, peer).unwrap())
        .unwrap();
    store.unlock_profile(scope, Some(peer), keys).unwrap();
    store.set_recents_enabled(identity, true).unwrap();
    store.record_recent(scope, Some(peer)).unwrap();
    store
        .put_bookmark(scope, Bookmark::new(id(40), "synthetic.invalid".into()))
        .unwrap();
    (scope, peer)
}

fn assert_pending(store: &mut Store, scope: Scope, peer: PeerFingerprint, keys: &Keys) {
    let previous_calls = keys.calls.get();
    assert_eq!(
        store.checkpoint(id(7), |_| panic!()),
        Err(crate::MetadataError::Busy)
    );
    assert_eq!(
        store.unlock_profile(scope, Some(peer), keys),
        Err(StoreError::DeletionPending)
    );
    assert_eq!(
        store.connection_profile(scope, peer).map(|_| ()),
        Err(StoreError::DeletionPending)
    );
    assert_eq!(keys.calls.get(), previous_calls);
    assert_eq!(
        store.profile_instance(scope.identity),
        Err(StoreError::DeletionPending)
    );
    assert_eq!(
        store.lock_profile(scope.identity),
        Err(StoreError::DeletionPending)
    );
    assert_eq!(
        store.check_peer(scope, Some(peer)),
        Err(StoreError::DeletionPending)
    );
    assert!(matches!(
        store.pinned_peer(scope),
        Err(StoreError::DeletionPending)
    ));
    assert_eq!(
        store.prepare_peer(scope, peer).map(|_| ()),
        Err(StoreError::DeletionPending)
    );
    assert!(matches!(
        store.bookmark(scope, id(40)),
        Err(StoreError::DeletionPending)
    ));
    assert!(matches!(
        store.put_bookmark(scope, Bookmark::new(id(40), "replacement.invalid".into())),
        Err(StoreError::DeletionPending)
    ));
    assert!(matches!(
        store.remove_bookmark(scope, id(40)),
        Err(StoreError::DeletionPending)
    ));
    assert_eq!(
        store.recents(scope.identity),
        Err(StoreError::DeletionPending)
    );
    assert_eq!(
        store.set_recents_enabled(scope.identity, false),
        Err(StoreError::DeletionPending)
    );
    assert_eq!(
        store.record_recent(scope, Some(peer)),
        Err(StoreError::DeletionPending)
    );
}

#[test]
fn partial_retirement_and_destruction_keep_the_profile_pending_until_retry_succeeds() {
    let a_keys = Keys {
        handle: id(531),
        calls: Cell::new(0),
    };
    let b_keys = Keys {
        handle: id(532),
        calls: Cell::new(0),
    };
    let mut store = Store::default();
    let (a, peer) = setup(&mut store, id(301), &a_keys);
    let (b, b_peer) = setup(&mut store, id(302), &b_keys);
    let a_other = Scope::new(id(2), a.identity);
    store
        .confirm_peer(store.prepare_peer(a_other, peer).unwrap())
        .unwrap();
    store.record_recent(a_other, Some(peer)).unwrap();
    store
        .put_bookmark(a_other, Bookmark::new(id(40), "other.invalid".into()))
        .unwrap();

    let calls = Calls::default();
    let a_instance = store.profile_instance(a.identity).unwrap();
    let b_instance = store.profile_instance(b.identity).unwrap();
    let mut committed = Vec::new();
    store
        .checkpoint(id(7), |bytes| {
            committed.extend_from_slice(bytes);
            true
        })
        .unwrap();
    let mut sessions = Sessions {
        calls: &calls,
        active: vec![
            (a_instance.clone(), a.server),
            (a_instance.clone(), a_other.server),
            (b_instance.clone(), b.server),
        ],
        interrupt_once: true,
    };
    let mut material = Material {
        calls: &calls,
        owner: a_instance.clone(),
        remaining: 2,
        lose_acknowledgement: true,
    };
    let confirmation = store.prepare_profile_deletion(a.identity).unwrap();
    let peer_review = store.prepare_peer(a, peer).unwrap();
    assert!(calls.borrow().is_empty());
    assert_eq!(
        store.recents(a.identity).unwrap(),
        [a_other.server, a.server]
    );
    assert_eq!(format!("{a_instance:?}"), "ProfileInstance { .. }");
    assert_eq!(format!("{confirmation:?}"), "DeletionConfirmation { .. }");

    assert_eq!(
        store.confirm_profile_deletion(&confirmation, &mut sessions, &mut material),
        Err(StoreError::SessionRetirement(Error::Busy))
    );
    assert_eq!(*calls.borrow(), [Call::Retire]);
    assert_eq!(material.remaining, 2);
    assert_eq!(
        sessions.active,
        [
            (a_instance.clone(), a_other.server),
            (b_instance.clone(), b.server)
        ]
    );
    assert_pending(&mut store, a, peer, &a_keys);
    assert_eq!(
        store.confirm_peer(peer_review),
        Err(StoreError::DeletionPending)
    );
    assert_pending(&mut store, a_other, peer, &a_keys);
    assert_eq!(
        store.register_profile(a.identity, id(999)),
        Err(StoreError::DuplicateProfile)
    );
    assert_eq!(
        store.register_profile(id(303), a_keys.handle),
        Err(StoreError::DuplicateHandle)
    );
    store
        .migrate(|| panic!("current schema should skip commit"))
        .unwrap();

    for remaining in [1, 0] {
        assert_eq!(
            store.confirm_profile_deletion(&confirmation, &mut sessions, &mut material),
            Err(StoreError::MaterialDestruction(Error::Busy))
        );
        assert_eq!(material.remaining, remaining);
        assert_pending(&mut store, a, peer, &a_keys);
        let retained = &store.profiles().unwrap()[&a.identity];
        assert_eq!(retained.instance, a_instance);
        assert_eq!(retained.recents, [a_other.server, a.server]);
        assert_eq!(
            retained.bookmarks[&(a.server, id(40))].endpoint(),
            "synthetic.invalid"
        );
        assert_eq!(
            retained.bookmarks[&(a_other.server, id(40))].endpoint(),
            "other.invalid"
        );
        assert!(retained.peers[&a.server].as_ref() == &peer);
        assert_eq!(sessions.active, [(b_instance.clone(), b.server)]);
        assert_eq!(
            store
                .connection_profile(b, b_peer)
                .map(|profile| profile.instance.handle()),
            Ok(b_keys.handle)
        );
    }
    assert_eq!(
        *calls.borrow(),
        [Call::Retire, Call::Retire, Call::Destroy, Call::Destroy]
    );

    let recovered = store.prepare_profile_deletion(a.identity).unwrap();
    for consent in [&recovered, &confirmation] {
        store
            .confirm_profile_deletion(consent, &mut sessions, &mut material)
            .unwrap();
    }
    assert_eq!(
        store.checkpoint(id(8), |_| false),
        Err(crate::MetadataError::Commit)
    );
    let current = [(b.identity, b_keys.handle)];
    let removed = [(a.identity, a_keys.handle)];
    assert!(Store::reopen(&committed, id(7), &current).is_err());
    let survivors = Store::recover_inventory(&committed, id(7), &current, &removed, &[]).unwrap();
    assert_eq!(
        survivors.profile_instance(a.identity),
        Err(StoreError::MissingProfile)
    );
    assert_eq!(survivors.check_peer(b, Some(b_peer)), Ok(()));
    assert_eq!(
        survivors.bookmark(b, id(40)).unwrap().unwrap().endpoint(),
        "synthetic.invalid"
    );
    assert_eq!(survivors.recents(b.identity).unwrap(), [b.server]);
    // Reusing both numbers after a completed deletion starts with no trust.
    let reused = [current[0], removed[0]];
    let fresh = Store::recover_inventory(&committed, id(7), &reused, &removed, &removed).unwrap();
    assert_eq!(
        fresh.check_peer(a, Some(peer)),
        Err(StoreError::UntrustedPeer)
    );
    assert!(fresh.bookmark(a, id(40)).unwrap().is_none());
    assert!(fresh.recents(a.identity).unwrap().is_empty());
    assert_eq!(
        *calls.borrow(),
        [
            Call::Retire,
            Call::Retire,
            Call::Destroy,
            Call::Destroy,
            Call::Destroy
        ]
    );
    assert!(matches!(
        store.prepare_profile_deletion(a.identity),
        Err(StoreError::MissingProfile)
    ));
    assert_eq!(store.recents(a.identity), Err(StoreError::MissingProfile));
    assert!(matches!(
        store.bookmark(a, id(40)),
        Err(StoreError::MissingProfile)
    ));

    store.register_profile(a.identity, a_keys.handle).unwrap();
    assert_ne!(store.profile_instance(a.identity).unwrap(), a_instance);
    assert!(store.recents(a.identity).unwrap().is_empty());
    assert!(store.bookmark(a, id(40)).unwrap().is_none());
    assert!(store.bookmark(a_other, id(40)).unwrap().is_none());
    assert!(store.pinned_peer(a).unwrap().is_none());

    store
        .confirm_peer(store.prepare_peer(a, peer).unwrap())
        .unwrap();
    store.unlock_profile(a, Some(peer), &a_keys).unwrap();
    assert_eq!(
        store.confirm_profile_deletion(&confirmation, &mut sessions, &mut material),
        Err(StoreError::StaleDeletionConfirmation)
    );
    assert_eq!(calls.borrow().len(), 5);
    assert_eq!(
        store
            .connection_profile(a, peer)
            .map(|profile| profile.instance.handle()),
        Ok(a_keys.handle)
    );
    assert_eq!(store.recents(b.identity).unwrap(), [b.server]);
    assert_eq!(
        store.bookmark(b, id(40)).unwrap().unwrap().endpoint(),
        "synthetic.invalid"
    );
}

#[test]
fn foreign_confirmation_and_reused_platform_handle_cannot_delete_a_replacement() {
    let keys = Keys {
        handle: id(531),
        calls: Cell::new(0),
    };
    let mut other = Store::default();
    let (scope, peer) = setup(&mut other, id(301), &keys);
    let mut original = Store::from_v1(LegacyRecords {
        profiles: vec![(scope.identity, keys.handle)],
        ..LegacyRecords::default()
    });
    original.migrate(|| true).unwrap();
    let consent = original.prepare_profile_deletion(scope.identity).unwrap();
    let replacement = other.profile_instance(scope.identity).unwrap();
    let calls = Calls::default();
    let mut sessions = Sessions {
        calls: &calls,
        active: vec![(replacement.clone(), scope.server)],
        interrupt_once: false,
    };
    let mut material = Material {
        calls: &calls,
        owner: replacement.clone(),
        remaining: 1,
        lose_acknowledgement: false,
    };
    assert_eq!(
        other.confirm_profile_deletion(&consent, &mut sessions, &mut material),
        Err(StoreError::StaleDeletionConfirmation)
    );
    assert!(calls.borrow().is_empty());

    // The synthetic platform now resolves the numeric handle to a different registration.
    for _ in 0..2 {
        assert_eq!(
            original.confirm_profile_deletion(&consent, &mut sessions, &mut material),
            Err(StoreError::MaterialDestruction(Error::Stale))
        );
        assert_pending(&mut original, scope, peer, &keys);
    }
    assert_eq!(
        *calls.borrow(),
        [Call::Retire, Call::Destroy, Call::Destroy]
    );
    assert_eq!(material.remaining, 1);
    assert_eq!(sessions.active, [(replacement, scope.server)]);
    assert_eq!(other.recents(scope.identity).unwrap(), [scope.server]);
    assert_eq!(
        other
            .connection_profile(scope, peer)
            .map(|profile| profile.instance.handle()),
        Ok(keys.handle)
    );
}
