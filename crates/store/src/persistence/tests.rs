use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::PersistenceError::{Commit, InvalidNativeState, Load, Metadata, Reserve, Retired};
use super::*;

mod connection;

// Shared synthetic native state. Bytes stand in for authenticated plaintext.
#[derive(Default)]
struct MemoryState {
    committed: Option<Generation>,
    reserved: Option<Generation>,
    bytes: Option<Vec<u8>>,
    inventory: Vec<(NonZeroU64, NonZeroU64)>,
    load_error: Option<LoadError>,
    recovery_pending: bool,
    lose_next_reservation: bool,
    next_commit: Option<NextCommit>,
    commit_attempts: usize,
    unlock_result: Option<(Scope, Result<NonZeroU64, KeyError>)>,
    lookups: Cell<usize>,
}

enum NextCommit {
    Fail,
    LoseOutcome { publish: bool },
}

#[derive(Clone, Default)]
struct MemoryPort(Rc<RefCell<MemoryState>>);

impl MemoryState {
    fn open_state(&self) -> Result<OpenState, LoadError> {
        if self.recovery_pending {
            return Err(LoadError::RecoveryRequired);
        }
        if let Some(error) = self.load_error {
            return Err(error);
        }
        Ok(OpenState {
            committed_generation: self.committed,
            last_reserved_generation: self.reserved,
            authenticated_bytes: self.bytes.clone(),
            inventory: self.inventory.clone(),
        })
    }
}

impl CheckpointPort for MemoryPort {
    fn load(&mut self) -> Result<OpenState, LoadError> {
        self.0.borrow().open_state()
    }

    fn reserve_generation(&mut self) -> Result<Generation, ReserveError> {
        let mut state = self
            .0
            .try_borrow_mut()
            .map_err(|_| ReserveError::Unavailable)?;
        let generation = state
            .reserved
            .map_or(0, Generation::get)
            .checked_add(1)
            .ok_or(ReserveError::Exhausted)?;
        let generation = id(generation);
        state.reserved = Some(generation);
        if std::mem::take(&mut state.lose_next_reservation) {
            state.recovery_pending = true;
            return Err(ReserveError::Indeterminate);
        }
        Ok(generation)
    }

    fn commit_checkpoint(
        &mut self,
        expected: Option<Generation>,
        generation: Generation,
        inventory: &[(NonZeroU64, NonZeroU64)],
        plaintext: &[u8],
    ) -> Result<(), CommitError> {
        let mut state = self.0.borrow_mut();
        state.commit_attempts += 1;
        if state.recovery_pending {
            return Err(CommitError::RecoveryRequired);
        }
        if state.committed != expected {
            return Err(CommitError::Stale);
        }
        if inventory.len() != state.inventory.len()
            || !inventory.iter().all(|pair| state.inventory.contains(pair))
        {
            return Err(CommitError::Inventory);
        }
        assert!(Some(generation) > expected && Some(generation) <= state.reserved);
        let outcome = state.next_commit.take();
        match outcome {
            Some(NextCommit::Fail) => return Err(CommitError::Unavailable),
            Some(NextCommit::LoseOutcome { publish: false }) => {}
            _ => {
                state.committed = Some(generation);
                state.bytes = Some(plaintext.to_vec());
            }
        }
        if matches!(outcome, Some(NextCommit::LoseOutcome { .. })) {
            state.recovery_pending = true;
            return Err(CommitError::Indeterminate);
        }
        Ok(())
    }
}

impl CheckpointUnlockPort for MemoryPort {
    fn with_unlock<T>(
        &mut self,
        scope: Scope,
        operation: impl FnOnce(OpenState, &dyn Fn() -> Result<NonZeroU64, KeyError>) -> T,
    ) -> Result<T, LoadError> {
        // Keep the shared state borrowed until the operation and lookup return.
        let state = self.0.borrow();
        let opened = state.open_state()?;
        Ok(operation(opened, &|| {
            state.lookups.set(state.lookups.get() + 1);
            let (expected, result) = state.unlock_result.expect("unexpected native lookup");
            assert!(scope == expected);
            result
        }))
    }
}

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn seeded_port() -> MemoryPort {
    let port = MemoryPort::default();
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    let mut edit = owner.edit_metadata().unwrap();
    edit.register_profile(id(2), id(3)).unwrap();
    let bookmark = Bookmark::new(id(4), "voice.example.test".into());
    assert!(edit
        .put_bookmark(Scope::new(id(1), id(2)), bookmark)
        .unwrap()
        .is_none());
    port.0.borrow_mut().inventory.push((id(2), id(3)));
    assert_eq!(owner.checkpoint(), Ok(id(1)));
    port
}

fn open_error(port: &MemoryPort) -> PersistenceError {
    match CheckpointOwner::open(port.clone()) {
        Ok(_) => panic!("open should fail"),
        Err(error) => error,
    }
}

fn set_pin(owner: &mut CheckpointOwner<MemoryPort>, scope: Scope, pin: PeerFingerprint) {
    let mut edit = owner.edit_metadata().unwrap();
    let confirmation = edit.prepare_peer(scope, pin).unwrap();
    edit.confirm_peer(confirmation).unwrap();
}

#[test]
fn committed_peer_check_retires_owner_after_pin_replacement() {
    let port = seeded_port();
    let scope = Scope::new(id(1), id(2));
    let original = PeerFingerprint::new([7; 32]);
    let replacement = PeerFingerprint::new([8; 32]);
    let mut writer = CheckpointOwner::open(port.clone()).unwrap();
    set_pin(&mut writer, scope, original);
    assert_eq!(writer.checkpoint(), Ok(id(2)));

    let mut reader = CheckpointOwner::open(port.clone()).unwrap();
    let mut unlocker = CheckpointOwner::open(port.clone()).unwrap();
    assert_eq!(reader.check_committed_peer(scope, original), Ok(()));
    assert_eq!(unlocker.check_committed_peer(scope, original), Ok(()));
    set_pin(&mut writer, scope, replacement);
    assert_eq!(writer.checkpoint(), Ok(id(3)));

    assert_eq!(
        reader.check_committed_peer(scope, original),
        Err(LoginError::Persistence(Metadata(MetadataError::Stale)))
    );
    assert_eq!(
        reader.check_committed_peer(scope, replacement),
        Err(LoginError::Persistence(Retired))
    );
    assert!(matches!(reader.edit_metadata(), Err(Retired)));
    assert_eq!(reader.checkpoint(), Err(Retired));
    assert_eq!(
        unlocker.unlock_profile(scope, original),
        Err(LoginError::Persistence(Metadata(MetadataError::Stale)))
    );
    assert_eq!(
        unlocker.unlock_profile(scope, replacement),
        Err(LoginError::Persistence(Retired))
    );
    assert_eq!(
        unlocker.lock_profile(scope.identity),
        Err(LoginError::Persistence(Retired))
    );
    assert_eq!(port.0.borrow().lookups.get(), 0);

    let mut reopened = CheckpointOwner::open(reader.into_port()).unwrap();
    assert_eq!(reopened.check_committed_peer(scope, replacement), Ok(()));
}

#[test]
fn committed_peer_check_rejects_unpublished_registration_and_pin() {
    let port = MemoryPort::default();
    let scope = Scope::new(id(1), id(2));
    let original = PeerFingerprint::new([7; 32]);
    let replacement = PeerFingerprint::new([8; 32]);
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    owner
        .edit_metadata()
        .unwrap()
        .register_profile(scope.identity, id(3))
        .unwrap();
    set_pin(&mut owner, scope, original);
    assert_eq!(
        owner.check_committed_peer(scope, original),
        Err(LoginError::UncommittedRegistration)
    );
    assert_eq!(
        owner.unlock_profile(scope, original),
        Err(LoginError::UncommittedRegistration)
    );
    port.0.borrow_mut().inventory.push((scope.identity, id(3)));
    assert_eq!(owner.checkpoint(), Ok(id(1)));
    set_pin(&mut owner, scope, replacement);

    assert_eq!(
        owner.check_committed_peer(scope, original),
        Err(LoginError::Store(StoreError::ChangedPeer))
    );
    assert_eq!(
        owner.check_committed_peer(scope, replacement),
        Err(LoginError::UncommittedPin)
    );
    let other_server = Scope::new(id(4), scope.identity);
    set_pin(&mut owner, other_server, original);
    assert_eq!(
        owner.check_committed_peer(other_server, original),
        Err(LoginError::UncommittedPin)
    );
    assert_eq!(
        owner.unlock_profile(other_server, original),
        Err(LoginError::UncommittedPin)
    );
    port.0.borrow_mut().next_commit = Some(NextCommit::Fail);
    assert_eq!(owner.checkpoint(), Err(Commit(CommitError::Unavailable)));
    assert_eq!(
        owner.check_committed_peer(scope, replacement),
        Err(LoginError::UncommittedPin)
    );
    assert_eq!(owner.checkpoint(), Ok(id(3)));
    assert_eq!(owner.check_committed_peer(scope, replacement), Ok(()));
    assert_eq!(port.0.borrow().lookups.get(), 0);
}

#[test]
fn committed_peer_check_retires_owner_on_native_revalidation_failure() {
    for (handle, load_error, expected) in [
        (id(5), None, Metadata(MetadataError::Inventory)),
        (
            id(3),
            Some(LoadError::Authentication),
            Load(LoadError::Authentication),
        ),
        (
            id(3),
            Some(LoadError::RecoveryRequired),
            Load(LoadError::RecoveryRequired),
        ),
    ] {
        let port = seeded_port();
        let scope = Scope::new(id(1), id(2));
        let pin = PeerFingerprint::new([7; 32]);
        let mut owner = CheckpointOwner::open(port.clone()).unwrap();
        set_pin(&mut owner, scope, pin);
        assert_eq!(owner.checkpoint(), Ok(id(2)));
        let mut unlocker = CheckpointOwner::open(port.clone()).unwrap();
        {
            let mut state = port.0.borrow_mut();
            state.inventory[0].1 = handle;
            state.load_error = load_error;
        }

        assert_eq!(
            owner.check_committed_peer(scope, pin),
            Err(LoginError::Persistence(expected))
        );
        assert!(matches!(owner.edit_metadata(), Err(Retired)));
        assert_eq!(owner.checkpoint(), Err(Retired));
        assert_eq!(
            unlocker.unlock_profile(scope, pin),
            Err(LoginError::Persistence(expected))
        );
        assert_eq!(unlocker.checkpoint(), Err(Retired));
        assert_eq!(port.0.borrow().lookups.get(), 0);
        assert_eq!(port.0.borrow().reserved, Some(id(2)));
    }
}

#[test]
fn local_unlock_validates_native_handle_and_preserves_lock_failures() {
    let port = seeded_port();
    let scope = Scope::new(id(1), id(2));
    let pin = PeerFingerprint::new([7; 32]);
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    set_pin(&mut owner, scope, pin);
    assert_eq!(owner.checkpoint(), Ok(id(2)));
    port.0.borrow_mut().unlock_result = Some((scope, Ok(id(3))));

    assert_eq!(
        owner.lock_profile(id(5)),
        Err(LoginError::Store(StoreError::MissingProfile))
    );
    assert_eq!(owner.unlock_profile(scope, pin), Ok(()));
    assert!(matches!(
        owner.store.profile(scope.identity).unwrap().state,
        ProfileState::Unlocked
    ));
    assert_eq!(owner.lock_profile(scope.identity), Ok(()));
    assert!(matches!(
        owner.store.profile(scope.identity).unwrap().state,
        ProfileState::Locked
    ));
    assert_eq!(owner.unlock_profile(scope, pin), Ok(()));

    assert_eq!(
        owner.unlock_profile(scope, PeerFingerprint::new([8; 32])),
        Err(LoginError::Store(StoreError::ChangedPeer))
    );
    assert!(matches!(
        owner.store.profile(scope.identity).unwrap().state,
        ProfileState::Locked
    ));
    assert_eq!(port.0.borrow().lookups.get(), 2);

    assert_eq!(owner.unlock_profile(scope, pin), Ok(()));
    for (result, error) in [
        (Ok(id(5)), KeyError::KeyUnavailable),
        (Err(KeyError::Denied), KeyError::Denied),
    ] {
        port.0.borrow_mut().unlock_result = Some((scope, result));
        assert_eq!(
            owner.unlock_profile(scope, pin),
            Err(LoginError::Store(StoreError::KeyPort(error)))
        );
        assert!(matches!(
            owner.store.profile(scope.identity).unwrap().state,
            ProfileState::Locked
        ));
    }
    assert_eq!(port.0.borrow().lookups.get(), 5);
}

#[test]
fn reopened_store_publishes_the_same_metadata_at_a_fresh_generation() {
    let port = seeded_port();
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    assert_eq!(owner.checkpoint(), Ok(id(2)));
    let mut reopened = CheckpointOwner::open(port).unwrap();
    assert_eq!(reopened.committed, Some(id(2)));
    let profile = reopened.store.profile(id(2)).unwrap();
    assert_eq!(profile.instance.handle(), id(3));
    assert!(matches!(profile.state, ProfileState::Locked));
    let edit = reopened.edit_metadata().unwrap();
    let bookmark = edit
        .bookmark(Scope::new(id(1), id(2)), id(4))
        .unwrap()
        .unwrap();
    assert_eq!(bookmark.endpoint(), "voice.example.test");
}

#[test]
fn checkpoint_metadata_edits_keep_profiles_and_servers_isolated() {
    let port = MemoryPort::default();
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    let primary = Scope::new(id(1), id(2));
    let other_profile = Scope::new(id(1), id(5));
    let other_server = Scope::new(id(7), id(2));
    let bookmark = id(4);
    let original_pin = PeerFingerprint::new([7; 32]);
    let other_profile_pin = PeerFingerprint::new([8; 32]);
    let other_server_pin = PeerFingerprint::new([9; 32]);
    let replacement_pin = PeerFingerprint::new([10; 32]);
    let mut edit = owner.edit_metadata().unwrap();
    assert_eq!(edit.check_profile_capacity(primary.identity), Ok(()));
    port.0.borrow_mut().inventory = vec![(id(2), id(3)), (id(5), id(6))];
    edit.register_profile(primary.identity, id(3)).unwrap();
    assert_eq!(
        edit.register_profile(other_profile.identity, id(3)),
        Err(StoreError::DuplicateHandle)
    );
    edit.register_profile(other_profile.identity, id(6))
        .unwrap();
    assert_eq!(
        edit.register_profile(primary.identity, id(8)),
        Err(StoreError::DuplicateProfile)
    );
    for (scope, pin, endpoint) in [
        (primary, original_pin, "primary.example.test"),
        (other_profile, other_profile_pin, "profile.example.test"),
        (other_server, other_server_pin, "server.example.test"),
    ] {
        let review = edit.prepare_peer(scope, pin).unwrap();
        assert!(review.previous().is_none());
        edit.confirm_peer(review).unwrap();
        assert!(edit
            .put_bookmark(scope, Bookmark::new(bookmark, endpoint.into()))
            .unwrap()
            .is_none());
    }
    assert_eq!(owner.checkpoint(), Ok(id(1)));

    let mut edit = owner.edit_metadata().unwrap();
    let review = edit.prepare_peer(primary, replacement_pin).unwrap();
    assert!(review.previous() == Some(original_pin));
    edit.confirm_peer(review).unwrap();
    let previous = edit
        .put_bookmark(
            primary,
            Bookmark::new(bookmark, "updated.example.test".into()),
        )
        .unwrap()
        .unwrap();
    assert_eq!(previous.endpoint(), "primary.example.test");
    let removed = edit
        .remove_bookmark(other_server, bookmark)
        .unwrap()
        .unwrap();
    assert_eq!(removed.endpoint(), "server.example.test");
    assert_eq!(owner.checkpoint(), Ok(id(2)));

    let mut reopened = CheckpointOwner::open(owner.into_port()).unwrap();
    let edit = reopened.edit_metadata().unwrap();
    for (scope, pin, endpoint) in [
        (primary, replacement_pin, Some("updated.example.test")),
        (
            other_profile,
            other_profile_pin,
            Some("profile.example.test"),
        ),
        (other_server, other_server_pin, None),
    ] {
        assert!(edit.pinned_peer(scope) == Ok(Some(pin)));
        assert_eq!(
            edit.bookmark(scope, bookmark)
                .unwrap()
                .map(Bookmark::endpoint),
            endpoint
        );
    }
}

#[test]
fn checkpoint_recents_are_opt_in_and_isolated_by_profile() {
    let port = MemoryPort::default();
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    let primary = Scope::new(id(1), id(2));
    let other = Scope::new(id(4), id(5));
    let profiles = [(primary, id(3)), (other, id(6))];
    let pin = PeerFingerprint::new([7; 32]);
    for (scope, handle) in profiles {
        owner
            .edit_metadata()
            .unwrap()
            .register_profile(scope.identity, handle)
            .unwrap();
        port.0.borrow_mut().inventory.push((scope.identity, handle));
        set_pin(&mut owner, scope, pin);
    }
    owner.checkpoint().unwrap();

    // Seed rows through Store to exercise checkpoint metadata independently of the driver.
    for (scope, handle) in profiles {
        port.0.borrow_mut().unlock_result = Some((scope, Ok(handle)));
        owner.unlock_profile(scope, pin).unwrap();
        owner.store.record_recent(scope, Some(pin)).unwrap();
        let mut edit = owner.edit_metadata().unwrap();
        assert!(edit.recents(scope.identity).unwrap().is_empty());
        edit.set_recents_enabled(scope.identity, true).unwrap();
        owner.store.record_recent(scope, Some(pin)).unwrap();
    }
    let edit = owner.edit_metadata().unwrap();
    assert_eq!(edit.recents(primary.identity).unwrap(), &[primary.server]);
    assert_eq!(edit.recents(other.identity).unwrap(), &[other.server]);

    let mut reopened = CheckpointOwner::open(port.clone()).unwrap();
    let edit = reopened.edit_metadata().unwrap();
    assert!(edit.recents(primary.identity).unwrap().is_empty());
    assert!(edit.recents(other.identity).unwrap().is_empty());

    owner.checkpoint().unwrap();
    let mut reopened = CheckpointOwner::open(owner.into_port()).unwrap();
    let mut edit = reopened.edit_metadata().unwrap();
    assert_eq!(edit.recents(primary.identity).unwrap(), &[primary.server]);
    assert_eq!(edit.recents(other.identity).unwrap(), &[other.server]);
    edit.set_recents_enabled(primary.identity, false).unwrap();
    assert!(edit.recents(primary.identity).unwrap().is_empty());
    assert_eq!(edit.recents(other.identity).unwrap(), &[other.server]);

    reopened.checkpoint().unwrap();
    let mut reopened = CheckpointOwner::open(reopened.into_port()).unwrap();
    port.0.borrow_mut().unlock_result = Some((primary, Ok(id(3))));
    reopened.unlock_profile(primary, pin).unwrap();
    reopened.store.record_recent(primary, Some(pin)).unwrap();
    let edit = reopened.edit_metadata().unwrap();
    assert!(edit.recents(primary.identity).unwrap().is_empty());
    assert_eq!(edit.recents(other.identity).unwrap(), &[other.server]);
}

#[test]
fn peer_review_cannot_cross_owners_or_override_a_newer_decision() {
    let port = seeded_port();
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    let mut other = CheckpointOwner::open(port).unwrap();
    let scope = Scope::new(id(1), id(2));
    let original = PeerFingerprint::new([7; 32]);
    let replacement = PeerFingerprint::new([8; 32]);
    let foreign_review = owner
        .edit_metadata()
        .unwrap()
        .prepare_peer(scope, original)
        .unwrap();
    let mut edit = other.edit_metadata().unwrap();
    assert_eq!(
        edit.confirm_peer(foreign_review),
        Err(StoreError::TrustConflict)
    );
    assert!(edit.pinned_peer(scope) == Ok(None));

    let initial = edit.prepare_peer(scope, original).unwrap();
    edit.confirm_peer(initial).unwrap();
    let stale = edit.prepare_peer(scope, replacement).unwrap();
    let renewed = edit.prepare_peer(scope, original).unwrap();
    edit.confirm_peer(renewed).unwrap();
    assert_eq!(edit.confirm_peer(stale), Err(StoreError::TrustConflict));
    assert!(edit.pinned_peer(scope) == Ok(Some(original)));
}

#[test]
fn definite_failure_preserves_checkpoint_and_burns_the_reservation() {
    let port = seeded_port();
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    let scope = Scope::new(id(1), id(2));
    assert!(owner
        .edit_metadata()
        .unwrap()
        .remove_bookmark(scope, id(4))
        .unwrap()
        .is_some());
    let before = port.0.borrow().bytes.clone();
    port.0.borrow_mut().next_commit = Some(NextCommit::Fail);
    assert_eq!(owner.checkpoint(), Err(Commit(CommitError::Unavailable)));
    assert_eq!(port.0.borrow().committed, Some(id(1)));
    assert_eq!(port.0.borrow().bytes, before);
    assert_eq!(port.0.borrow().reserved, Some(id(2)));
    let edit = owner.edit_metadata().unwrap();
    assert!(edit.bookmark(scope, id(4)).unwrap().is_none());
    assert_eq!(owner.checkpoint(), Ok(id(3)));
    let mut reopened = CheckpointOwner::open(owner.into_port()).unwrap();
    let edit = reopened.edit_metadata().unwrap();
    assert!(edit.bookmark(scope, id(4)).unwrap().is_none());
}

#[test]
fn indeterminate_publication_requires_recovery_for_either_outcome() {
    for publish in [false, true] {
        let port = seeded_port();
        let mut owner = CheckpointOwner::open(port.clone()).unwrap();
        port.0.borrow_mut().next_commit = Some(NextCommit::LoseOutcome { publish });
        assert_eq!(owner.checkpoint(), Err(Commit(CommitError::Indeterminate)));
        assert_eq!(owner.checkpoint(), Err(Retired));
        assert!(matches!(owner.edit_metadata(), Err(Retired)));
        assert_eq!(open_error(&port), Load(LoadError::RecoveryRequired));
        port.0.borrow_mut().recovery_pending = false;
        let mut recovered = CheckpointOwner::open(owner.into_port()).unwrap();
        assert_eq!(recovered.committed, Some(id(if publish { 2 } else { 1 })));
        assert_eq!(recovered.checkpoint(), Ok(id(3)));
    }
}

#[test]
fn indeterminate_reservation_retires_before_publication() {
    let port = MemoryPort::default();
    port.0.borrow_mut().lose_next_reservation = true;
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    assert_eq!(
        owner.checkpoint(),
        Err(Reserve(ReserveError::Indeterminate))
    );
    assert_eq!(owner.checkpoint(), Err(Retired));
    assert!(matches!(owner.edit_metadata(), Err(Retired)));
    assert_eq!(port.0.borrow().commit_attempts, 0);
    assert_eq!(open_error(&port), Load(LoadError::RecoveryRequired));
    port.0.borrow_mut().recovery_pending = false;
    let mut recovered = CheckpointOwner::open(owner.into_port()).unwrap();
    assert_eq!(recovered.checkpoint(), Ok(id(2)));
}

#[test]
fn failed_final_reservation_stays_exhausted_after_reopen() {
    let port = MemoryPort::default();
    port.0.borrow_mut().reserved = Some(id(u64::MAX - 1));
    port.0.borrow_mut().next_commit = Some(NextCommit::Fail);
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    assert_eq!(owner.checkpoint(), Err(Commit(CommitError::Unavailable)));
    let mut reopened = CheckpointOwner::open(owner.into_port()).unwrap();
    assert_eq!(reopened.checkpoint(), Err(Reserve(ReserveError::Exhausted)));
    let state = port.0.borrow();
    assert_eq!(state.reserved, Some(id(u64::MAX)));
    assert_eq!(state.committed, None);
    assert_eq!(state.commit_attempts, 1);
}

#[test]
fn reopen_rejects_replayed_metadata_and_wrong_inventory() {
    let port = seeded_port();
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    let earlier = port.0.borrow().bytes.clone();
    assert_eq!(owner.checkpoint(), Ok(id(2)));
    for inventory in [
        vec![],
        vec![(id(2), id(5))],
        vec![(id(2), id(3)), (id(6), id(7))],
    ] {
        port.0.borrow_mut().inventory = inventory;
        assert_eq!(open_error(&port), Metadata(MetadataError::Inventory));
    }
    port.0.borrow_mut().inventory = vec![(id(2), id(3))];
    port.0.borrow_mut().bytes = earlier;
    assert_eq!(open_error(&port), Metadata(MetadataError::Stale));
    port.0.borrow_mut().load_error = Some(LoadError::Authentication);
    assert_eq!(open_error(&port), Load(LoadError::Authentication));
}

#[test]
fn reopen_rejects_inconsistent_native_state() {
    let port = seeded_port();
    port.0.borrow_mut().reserved = None;
    assert_eq!(open_error(&port), InvalidNativeState);
    port.0.borrow_mut().reserved = Some(id(1));
    port.0.borrow_mut().bytes = None;
    assert_eq!(open_error(&port), InvalidNativeState);
}

#[test]
fn publication_rejects_stale_head_or_changed_inventory() {
    let port = seeded_port();
    let mut old = CheckpointOwner::open(port.clone()).unwrap();
    let mut current = CheckpointOwner::open(port.clone()).unwrap();
    let scope = Scope::new(id(1), id(2));
    assert!(old
        .edit_metadata()
        .unwrap()
        .remove_bookmark(scope, id(4))
        .unwrap()
        .is_some());
    assert_eq!(current.checkpoint(), Ok(id(2)));
    let before = port.0.borrow().bytes.clone();
    assert_eq!(old.checkpoint(), Err(Commit(CommitError::Stale)));
    assert_eq!(old.checkpoint(), Err(Retired));
    assert!(matches!(old.edit_metadata(), Err(Retired)));

    port.0.borrow_mut().inventory = vec![(id(2), id(5))];
    assert_eq!(current.checkpoint(), Err(Commit(CommitError::Inventory)));
    assert_eq!(current.checkpoint(), Err(Retired));
    assert!(matches!(current.edit_metadata(), Err(Retired)));
    assert_eq!(port.0.borrow().committed, Some(id(2)));
    assert_eq!(port.0.borrow().reserved, Some(id(4)));
    assert_eq!(port.0.borrow().bytes, before);
}

#[test]
fn pending_recovery_blocks_publication_after_same_pair_replacement() {
    let port = seeded_port();
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    let before = port.0.borrow().bytes.clone();
    // The journal records a removal and addition for the same pair. The head
    // and numeric inventory remain as they were when the owner opened.
    port.0.borrow_mut().recovery_pending = true;
    assert_eq!(
        owner.checkpoint(),
        Err(Commit(CommitError::RecoveryRequired))
    );
    assert_eq!(owner.checkpoint(), Err(Retired));
    assert!(matches!(owner.edit_metadata(), Err(Retired)));
    assert_eq!(open_error(&port), Load(LoadError::RecoveryRequired));
    let state = port.0.borrow();
    assert_eq!(state.committed, Some(id(1)));
    assert_eq!(state.reserved, Some(id(2)));
    assert_eq!(state.bytes, before);
}

#[test]
fn reservation_must_exceed_the_loaded_high_water_mark() {
    let port = MemoryPort::default();
    port.0.borrow_mut().reserved = Some(id(3));
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    port.0.borrow_mut().reserved = Some(id(2));
    assert_eq!(owner.checkpoint(), Err(InvalidNativeState));
    assert_eq!(owner.checkpoint(), Err(Retired));
    assert!(matches!(owner.edit_metadata(), Err(Retired)));
    assert_eq!(port.0.borrow().commit_attempts, 0);
}
