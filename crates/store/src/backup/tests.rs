use std::panic::{catch_unwind, AssertUnwindSafe};

use super::*;
use crate::{Bookmark, KeyPort, LegacyRecords, PeerFingerprint, ProfileDestructionPort, Scope};
use crate::{MigrationError, SessionRetirementPort};
use ts6_session::control::Error;

fn id(value: u64) -> Id {
    Id::new(value).unwrap()
}

struct Keys(Id);

impl KeyPort for Keys {
    fn unlock(&self, _: Id, _: Id) -> Result<Id, Error> {
        Ok(self.0)
    }
}

struct Sessions(bool);

impl SessionRetirementPort for Sessions {
    fn retire_sessions(&mut self, _: &ProfileInstance) -> Result<(), Error> {
        if self.0 {
            Ok(())
        } else {
            Err(Error::Busy)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Authenticate,
    Stage,
    Commit,
    Cleanup,
}

#[derive(Default)]
struct Platform {
    selected: Option<BackupReference>,
    authenticated: bool,
    artifact: Option<u8>,
    staged: Option<u8>,
    material: Vec<(ProfileInstance, u8)>,
    restored_handle: Option<Id>,
    authentication_error: Option<BackupPortError>,
    stage_error: Option<BackupPortError>,
    wrong_reference: Option<BackupReference>,
    interrupted_commit: Option<ProfileInstance>,
    interrupt_commit: bool,
    fail_cleanup: bool,
    panic_at: Option<Step>,
    calls: Vec<Step>,
}

impl BackupPort for Platform {
    fn reauthenticate(&mut self, reference: &BackupReference) -> Result<(), BackupPortError> {
        self.calls.push(Step::Authenticate);
        if self.selected.as_ref() != Some(reference) {
            return Err(BackupPortError::Unconfirmed);
        }
        if let Some(error) = self.authentication_error {
            return Err(error);
        }
        self.authenticated = true;
        assert_ne!(self.panic_at, Some(Step::Authenticate), "synthetic panic");
        Ok(())
    }

    fn stage_verified(
        &mut self,
        reference: &BackupReference,
    ) -> Result<VerifiedBackup, BackupPortError> {
        self.calls.push(Step::Stage);
        assert_eq!(self.selected.as_ref(), Some(reference));
        assert!(std::mem::take(&mut self.authenticated));
        let selected_identity = match reference.target() {
            BackupTarget::Export(source) => self
                .material
                .iter()
                .find(|(profile, _)| profile == source)
                .map(|(_, marker)| *marker),
            BackupTarget::Restore(_) => self.artifact,
        };
        if self.stage_error == Some(BackupPortError::WrongPassphrase) {
            return Err(BackupPortError::WrongPassphrase);
        }
        self.staged = selected_identity;
        assert_ne!(self.panic_at, Some(Step::Stage), "synthetic panic");
        if let Some(error) = self.stage_error {
            return Err(error);
        }
        assert!(self.staged.is_some());
        let verified = self
            .wrong_reference
            .take()
            .unwrap_or_else(|| reference.clone());
        Ok(match reference.target() {
            BackupTarget::Export(_) => VerifiedBackup::Export(verified),
            BackupTarget::Restore(_) => VerifiedBackup::Restore {
                reference: verified,
                handle: self.restored_handle.unwrap(),
            },
        })
    }

    fn commit(
        &mut self,
        reference: &BackupReference,
        restored: Option<&ProfileInstance>,
    ) -> Result<(), BackupPortError> {
        self.calls.push(Step::Commit);
        assert_eq!(self.selected.as_ref(), Some(reference));
        let marker = self.staged.unwrap();
        match (reference.target(), restored) {
            (BackupTarget::Export(_), None) => {
                if self.artifact.is_some() {
                    return Err(BackupPortError::Conflict);
                }
                self.artifact = Some(marker);
            }
            (BackupTarget::Restore(identity), Some(profile)) => {
                assert_eq!(profile.identity(), *identity);
                assert_eq!(Some(profile.handle()), self.restored_handle);
                self.material.push((profile.clone(), marker));
                if self.interrupt_commit || self.panic_at == Some(Step::Commit) {
                    self.interrupted_commit = Some(profile.clone());
                    assert_ne!(self.panic_at, Some(Step::Commit), "synthetic panic");
                    return Err(BackupPortError::Interrupted);
                }
            }
            _ => panic!("commit does not match the confirmed operation kind"),
        }
        self.staged = None;
        self.selected = None;
        Ok(())
    }

    fn cleanup(&mut self, reference: &BackupReference) -> Result<(), BackupPortError> {
        self.calls.push(Step::Cleanup);
        if self.fail_cleanup || self.selected.as_ref() != Some(reference) {
            return Err(BackupPortError::Unavailable);
        }
        if let Some(profile) = self.interrupted_commit.take() {
            self.destroy_material(&profile).unwrap();
        }
        self.authenticated = false;
        self.staged = None;
        assert_ne!(self.panic_at, Some(Step::Cleanup), "synthetic panic");
        self.selected = None;
        Ok(())
    }
}

impl ProfileDestructionPort for Platform {
    fn destroy_material(&mut self, profile: &ProfileInstance) -> Result<(), Error> {
        self.material.retain(|(existing, _)| existing != profile);
        Ok(())
    }
}

fn unlocked_profile(store: &mut Store) -> (Scope, PeerFingerprint) {
    let scope = Scope::new(id(1), id(2));
    let peer = PeerFingerprint::new([3; 32]);
    store.register_profile(scope.identity, id(4)).unwrap();
    store
        .confirm_peer(store.prepare_peer(scope, peer).unwrap())
        .unwrap();
    store
        .unlock_profile(scope, Some(peer), &Keys(id(4)))
        .unwrap();
    (scope, peer)
}

#[test]
fn first_use_review_does_not_follow_a_reused_or_restored_slot() {
    for restore in [false, true] {
        let mut store = Store::default();
        let scope = Scope::new(id(1), id(2));
        let peer = PeerFingerprint::new([3; 32]);
        store.register_profile(scope.identity, id(4)).unwrap();
        let review = store.prepare_peer(scope, peer).unwrap();
        let deletion = store.prepare_profile_deletion(scope.identity).unwrap();
        let mut platform = Platform::default();
        store
            .confirm_profile_deletion(&deletion, &mut Sessions(true), &mut platform)
            .unwrap();
        if restore {
            let reference = store.prepare_identity_restore(scope.identity).unwrap();
            platform.selected = Some(reference.clone());
            platform.artifact = Some(9);
            platform.restored_handle = Some(id(4));
            store.confirm_backup(&reference, &mut platform).unwrap();
        } else {
            store.register_profile(scope.identity, id(4)).unwrap();
        }
        assert_eq!(store.confirm_peer(review), Err(StoreError::TrustConflict));
        assert!(store.pinned_peer(scope).unwrap().is_none());
    }
}

#[test]
fn portable_round_trip_preserves_identity_and_isolates_profile_data_and_unlocks() {
    let mut store = Store::default();
    let (source, peer) = unlocked_profile(&mut store);
    store
        .put_bookmark(source, Bookmark::new(id(5), "synthetic.invalid".into()))
        .unwrap();
    store.set_recents_enabled(source.identity, true).unwrap();
    store.record_recent(source, Some(peer)).unwrap();

    let exported = store.prepare_identity_export(source.identity).unwrap();
    let original = store.profile_instance(source.identity).unwrap();
    let mut platform = Platform {
        selected: Some(exported.clone()),
        material: vec![(original.clone(), 9)],
        ..Platform::default()
    };
    assert_eq!(format!("{exported:?}"), "BackupReference { .. }");
    store.confirm_backup(&exported, &mut platform).unwrap();
    assert_eq!(platform.artifact, Some(9));
    assert_eq!(
        store.confirm_backup(&exported, &mut platform),
        Err(BackupError::StaleReference)
    );

    let target = Scope::new(source.server, id(6));
    let restored = store.prepare_identity_restore(target.identity).unwrap();
    platform.selected = Some(restored.clone());
    platform.restored_handle = Some(id(7));
    store.confirm_backup(&restored, &mut platform).unwrap();
    assert_eq!(
        platform.calls,
        [
            Step::Authenticate,
            Step::Stage,
            Step::Commit,
            Step::Authenticate,
            Step::Stage,
            Step::Commit
        ]
    );
    let new_profile = store.profile_instance(target.identity).unwrap();
    assert_ne!(original, new_profile);
    assert_eq!(platform.material, [(original.clone(), 9), (new_profile, 9)]);
    assert!(store.pinned_peer(target).unwrap().is_none());
    assert!(store.bookmark(target, id(5)).unwrap().is_none());
    store
        .confirm_peer(store.prepare_peer(target, peer).unwrap())
        .unwrap();
    assert_eq!(
        store
            .connection_profile(target, peer)
            .map(|profile| profile.instance.handle()),
        Err(StoreError::ProfileLocked)
    );
    assert_eq!(
        store.record_recent(target, Some(peer)),
        Err(StoreError::ProfileLocked)
    );
    store
        .unlock_profile(target, Some(peer), &Keys(id(7)))
        .unwrap();
    store.record_recent(target, Some(peer)).unwrap();
    assert!(store.recents(target.identity).unwrap().is_empty());
    assert!(store.bookmark(source, id(5)).unwrap().is_some());
    store.record_recent(source, Some(peer)).unwrap();
    assert_eq!(store.recents(source.identity).unwrap(), [source.server]);
    assert_eq!(
        store
            .connection_profile(source, peer)
            .map(|profile| profile.instance.handle()),
        Ok(id(4))
    );

    let deletion = store.prepare_profile_deletion(target.identity).unwrap();
    store
        .confirm_profile_deletion(&deletion, &mut Sessions(true), &mut platform)
        .unwrap();
    assert_eq!(platform.material, [(original, 9)]);
    assert_eq!(platform.artifact, Some(9));
}

#[test]
fn restore_failures_are_cleaned_and_require_fresh_confirmation_and_authentication() {
    for error in [
        BackupPortError::WrongPassphrase,
        BackupPortError::Interrupted,
        BackupPortError::VerificationFailed,
    ] {
        let mut store = Store::default();
        let reference = store.prepare_identity_restore(id(1)).unwrap();
        let mut platform = Platform {
            selected: Some(reference.clone()),
            stage_error: Some(error),
            artifact: Some(9),
            restored_handle: Some(id(2)),
            ..Platform::default()
        };

        assert_eq!(
            store.confirm_backup(&reference, &mut platform),
            Err(BackupError::Platform(error))
        );
        assert_eq!(
            platform.calls,
            [Step::Authenticate, Step::Stage, Step::Cleanup]
        );
        assert!(platform.staged.is_none());
        assert!(platform.material.is_empty());
        assert_eq!(platform.artifact, Some(9));
        assert!(store.pending_backup_cleanup().is_none());
        assert_eq!(
            store.profile_instance(id(1)),
            Err(StoreError::MissingProfile)
        );
        assert_eq!(
            store.confirm_backup(&reference, &mut platform),
            Err(BackupError::StaleReference)
        );

        let retry = store.prepare_identity_restore(id(1)).unwrap();
        platform.selected = Some(retry.clone());
        platform.stage_error = None;
        platform.calls.clear();
        store.confirm_backup(&retry, &mut platform).unwrap();
        assert_eq!(
            platform.calls,
            [Step::Authenticate, Step::Stage, Step::Commit]
        );
    }
}

#[test]
fn failed_commit_reserves_the_restore_until_scoped_cleanup_succeeds() {
    let mut store = Store::default();
    let reference = store.prepare_identity_restore(id(1)).unwrap();
    let mut platform = Platform {
        selected: Some(reference.clone()),
        artifact: Some(9),
        restored_handle: Some(id(2)),
        interrupt_commit: true,
        fail_cleanup: true,
        ..Platform::default()
    };
    assert_eq!(
        store.confirm_backup(&reference, &mut platform),
        Err(BackupError::CleanupRequired(BackupPortError::Unavailable))
    );
    assert_eq!(
        platform.calls,
        [Step::Authenticate, Step::Stage, Step::Commit, Step::Cleanup]
    );
    assert_eq!(platform.material.len(), 1);
    assert_eq!(
        store.profile_instance(id(1)),
        Err(StoreError::MissingProfile)
    );
    assert_eq!(
        store.register_profile(id(1), id(3)),
        Err(StoreError::BackupCleanupPending)
    );
    assert_eq!(
        store.register_profile(id(3), id(2)),
        Err(StoreError::BackupCleanupPending)
    );
    store.register_profile(id(3), id(4)).unwrap();
    assert_eq!(
        store.prepare_identity_restore(id(5)),
        Err(StoreError::BackupCleanupPending.into())
    );
    store.migrate(|| panic!("already migrated")).unwrap();
    let recovery = store.pending_backup_cleanup().unwrap().clone();
    assert_eq!(recovery, reference);
    assert_eq!(
        store.checkpoint(id(7), |_| panic!()),
        Err(crate::MetadataError::Busy)
    );

    let other = Store::default().prepare_identity_restore(id(1)).unwrap();
    platform.calls.clear();
    assert_eq!(
        store.retry_backup_cleanup(&other, &mut platform),
        Err(BackupError::StaleReference)
    );
    assert!(platform.calls.is_empty());
    assert_eq!(
        store.retry_backup_cleanup(&recovery, &mut Platform::default()),
        Err(BackupError::CleanupRequired(BackupPortError::Unavailable))
    );
    assert_eq!(store.pending_backup_cleanup(), Some(&reference));

    platform.fail_cleanup = false;
    store
        .retry_backup_cleanup(&recovery, &mut platform)
        .unwrap();
    assert_eq!(platform.calls, [Step::Cleanup]);
    assert!(platform.material.is_empty());
    assert!(platform.staged.is_none());
    assert!(store.pending_backup_cleanup().is_none());
    assert_eq!(
        store.retry_backup_cleanup(&recovery, &mut platform),
        Err(BackupError::StaleReference)
    );
    store.register_profile(id(1), id(2)).unwrap();
}

#[test]
fn restore_keeps_recovery_when_authentication_panics() {
    check_early_restore_panic(Step::Authenticate, &[Step::Authenticate]);
}

#[test]
fn restore_keeps_recovery_when_verification_panics() {
    check_early_restore_panic(Step::Stage, &[Step::Authenticate, Step::Stage]);
}

fn check_early_restore_panic(step: Step, expected_calls: &[Step]) {
    let mut store = Store::default();
    let reference = store.prepare_identity_restore(id(1)).unwrap();
    let mut platform = Platform {
        selected: Some(reference.clone()),
        artifact: Some(9),
        restored_handle: Some(id(2)),
        panic_at: Some(step),
        ..Platform::default()
    };

    assert!(catch_unwind(AssertUnwindSafe(|| {
        store.confirm_backup(&reference, &mut platform)
    }))
    .is_err());
    assert_eq!(platform.calls, expected_calls);
    assert!(platform.authenticated || platform.staged == Some(9));
    assert_eq!(store.pending_backup_cleanup(), Some(&reference));
    assert_eq!(
        store.prepare_identity_restore(id(3)),
        Err(StoreError::BackupCleanupPending.into())
    );
    assert_eq!(
        store.register_profile(id(1), id(3)),
        Err(StoreError::BackupCleanupPending)
    );
    assert_eq!(
        store.confirm_backup(&reference, &mut platform),
        Err(BackupError::StaleReference)
    );

    platform.calls.clear();
    platform.panic_at = None;
    store
        .retry_backup_cleanup(&reference, &mut platform)
        .unwrap();
    assert_eq!(platform.calls, [Step::Cleanup]);
    assert!(!platform.authenticated);
    assert!(platform.staged.is_none());
    assert!(platform.material.is_empty());
    assert!(store.pending_backup_cleanup().is_none());
    store.register_profile(id(1), id(2)).unwrap();
}

#[test]
fn restore_reservations_survive_commit_and_cleanup_panics_without_republication() {
    let mut store = Store::default();
    store.register_profile(id(3), id(4)).unwrap();
    let existing = store.profile_instance(id(3)).unwrap();
    let reference = store.prepare_identity_restore(id(1)).unwrap();
    let mut platform = Platform {
        selected: Some(reference.clone()),
        artifact: Some(9),
        restored_handle: Some(id(2)),
        material: vec![(existing.clone(), 8)],
        panic_at: Some(Step::Commit),
        ..Platform::default()
    };

    assert!(catch_unwind(AssertUnwindSafe(|| {
        store.confirm_backup(&reference, &mut platform)
    }))
    .is_err());
    assert_eq!(
        platform.calls,
        [Step::Authenticate, Step::Stage, Step::Commit]
    );
    let partial = platform.interrupted_commit.clone().unwrap();
    assert_eq!(
        platform.material,
        [(existing.clone(), 8), (partial.clone(), 9)]
    );
    let recovery = store.pending_backup_cleanup().cloned().unwrap();
    assert_eq!(recovery, reference);
    assert_eq!(
        store.register_profile(id(5), id(2)),
        Err(StoreError::BackupCleanupPending)
    );

    platform.panic_at = Some(Step::Cleanup);
    assert!(catch_unwind(AssertUnwindSafe(|| {
        store.retry_backup_cleanup(&recovery, &mut platform)
    }))
    .is_err());
    assert_eq!(platform.material, [(existing.clone(), 8)]);
    assert_eq!(store.pending_backup_cleanup(), Some(&reference));
    assert_eq!(
        store.profile_instance(id(1)),
        Err(StoreError::MissingProfile)
    );
    assert_eq!(
        store.register_profile(id(1), id(5)),
        Err(StoreError::BackupCleanupPending)
    );
    assert_eq!(
        store.register_profile(id(5), id(2)),
        Err(StoreError::BackupCleanupPending)
    );
    store.register_profile(id(5), id(6)).unwrap();
    let foreign = Store::default().prepare_identity_restore(id(1)).unwrap();
    assert_eq!(
        store.retry_backup_cleanup(&foreign, &mut platform),
        Err(BackupError::StaleReference)
    );
    assert_eq!(
        store.confirm_backup(&reference, &mut platform),
        Err(BackupError::StaleReference)
    );

    platform.panic_at = None;
    store
        .retry_backup_cleanup(&recovery, &mut platform)
        .unwrap();
    assert!(store.pending_backup_cleanup().is_none());
    let retry = store.prepare_identity_restore(id(1)).unwrap();
    platform.selected = Some(retry.clone());
    store.confirm_backup(&retry, &mut platform).unwrap();
    assert!(store.pending_backup_cleanup().is_none());
    assert_eq!(
        store.confirm_backup(&retry, &mut platform),
        Err(BackupError::StaleReference)
    );
    let restored = store.profile_instance(id(1)).unwrap();
    assert_ne!(restored, partial);
    assert_eq!(platform.material, [(existing, 8), (restored, 9)]);
    assert_eq!(
        platform.calls,
        [
            Step::Authenticate,
            Step::Stage,
            Step::Commit,
            Step::Cleanup,
            Step::Cleanup,
            Step::Authenticate,
            Step::Stage,
            Step::Commit,
        ]
    );
}

#[test]
fn export_rejects_locked_foreign_cancelled_and_replaced_registrations() {
    let mut store = Store::default();
    let (scope, peer) = unlocked_profile(&mut store);
    let mut other = Store::default();
    unlocked_profile(&mut other);
    let mut platform = Platform::default();
    let reference = store.prepare_identity_export(scope.identity).unwrap();
    assert_eq!(
        other.confirm_backup(&reference, &mut platform),
        Err(BackupError::StaleReference)
    );

    store.lock_profile(scope.identity).unwrap();
    assert_eq!(
        store.prepare_identity_export(scope.identity),
        Err(StoreError::ProfileLocked.into())
    );
    store
        .unlock_profile(scope, Some(peer), &Keys(id(4)))
        .unwrap();
    assert_eq!(
        store.confirm_backup(&reference, &mut platform),
        Err(BackupError::StaleReference)
    );

    let superseded = store.prepare_identity_export(scope.identity).unwrap();
    let cancelled = store.prepare_identity_export(scope.identity).unwrap();
    store.cancel_backup(&cancelled).unwrap();
    for stale in [superseded, cancelled] {
        assert_eq!(
            store.confirm_backup(&stale, &mut platform),
            Err(BackupError::StaleReference)
        );
    }

    let reference = store.prepare_identity_export(scope.identity).unwrap();
    let deletion = store.prepare_profile_deletion(scope.identity).unwrap();
    let mut sessions = Sessions(false);
    assert_eq!(
        store.confirm_profile_deletion(&deletion, &mut sessions, &mut platform),
        Err(StoreError::SessionRetirement(Error::Busy))
    );
    assert_eq!(
        store.prepare_identity_export(scope.identity),
        Err(StoreError::DeletionPending.into())
    );
    sessions.0 = true;
    store
        .confirm_profile_deletion(&deletion, &mut sessions, &mut platform)
        .unwrap();
    unlocked_profile(&mut store);
    assert_eq!(
        store.confirm_backup(&reference, &mut platform),
        Err(BackupError::StaleReference)
    );
    assert!(platform.calls.is_empty());
}

#[test]
fn mismatched_verification_and_duplicate_handles_cannot_commit() {
    let mut store = Store::default();
    let foreign = store.prepare_identity_restore(id(1)).unwrap();
    let reference = store.prepare_identity_restore(id(2)).unwrap();
    store.register_profile(id(3), id(4)).unwrap();
    let existing = store.profile_instance(id(3)).unwrap();
    assert_eq!(
        store.prepare_identity_restore(id(3)),
        Err(StoreError::DuplicateProfile.into())
    );
    let mut platform = Platform {
        selected: Some(reference.clone()),
        wrong_reference: Some(foreign),
        artifact: Some(9),
        restored_handle: Some(id(4)),
        material: vec![(existing.clone(), 8)],
        ..Platform::default()
    };
    assert_eq!(
        store.confirm_backup(&reference, &mut platform),
        Err(BackupError::InvalidVerification)
    );
    assert_eq!(
        platform.calls,
        [Step::Authenticate, Step::Stage, Step::Cleanup]
    );

    let deletion = store.prepare_profile_deletion(id(3)).unwrap();
    assert_eq!(
        store.confirm_profile_deletion(&deletion, &mut Sessions(false), &mut platform),
        Err(StoreError::SessionRetirement(Error::Busy))
    );
    assert_eq!(
        store.prepare_identity_restore(id(3)),
        Err(StoreError::DuplicateProfile.into())
    );
    let reference = store.prepare_identity_restore(id(2)).unwrap();
    platform.selected = Some(reference.clone());
    platform.calls.clear();
    assert_eq!(
        store.confirm_backup(&reference, &mut platform),
        Err(StoreError::DuplicateHandle.into())
    );
    assert_eq!(
        platform.calls,
        [Step::Authenticate, Step::Stage, Step::Cleanup]
    );
    assert_eq!(platform.material, [(existing, 8)]);
    assert_eq!(
        store.profile_instance(id(2)),
        Err(StoreError::MissingProfile)
    );

    let reference = store.prepare_identity_restore(id(2)).unwrap();
    store.register_profile(id(2), id(5)).unwrap();
    platform.calls.clear();
    assert_eq!(
        store.confirm_backup(&reference, &mut platform),
        Err(BackupError::StaleReference)
    );
    assert!(platform.calls.is_empty());
}

#[test]
fn migration_and_native_consent_gate_export_and_commit_never_overwrites() {
    let scope = Scope::new(id(1), id(2));
    let peer = PeerFingerprint::new([3; 32]);
    let mut store = Store::from_v1(LegacyRecords {
        profiles: vec![(scope.identity, id(4))],
        peers: vec![(scope, peer)],
        ..LegacyRecords::default()
    });
    assert_eq!(
        store.prepare_identity_export(scope.identity),
        Err(StoreError::MigrationRequired.into())
    );
    assert_eq!(store.migrate(|| false), Err(MigrationError::CommitAborted));
    assert_eq!(
        store.prepare_identity_restore(id(5)),
        Err(StoreError::MigrationRequired.into())
    );
    store.migrate(|| true).unwrap();
    assert_eq!(
        store.prepare_identity_export(scope.identity),
        Err(StoreError::ProfileLocked.into())
    );
    store
        .unlock_profile(scope, Some(peer), &Keys(id(4)))
        .unwrap();

    let mut platform = Platform {
        artifact: Some(8),
        material: vec![(store.profile_instance(scope.identity).unwrap(), 9)],
        ..Platform::default()
    };
    for error in [
        BackupPortError::Unconfirmed,
        BackupPortError::AuthenticationFailed,
    ] {
        let reference = store.prepare_identity_export(scope.identity).unwrap();
        if error == BackupPortError::AuthenticationFailed {
            platform.selected = Some(reference.clone());
            platform.authentication_error = Some(error);
        }
        platform.calls.clear();
        assert_eq!(
            store.confirm_backup(&reference, &mut platform),
            Err(BackupError::Platform(error))
        );
        assert_eq!(platform.calls, [Step::Authenticate]);
        assert!(store.pending_backup_cleanup().is_none());
        assert!(!platform.authenticated);
        assert_eq!(
            store.confirm_backup(&reference, &mut platform),
            Err(BackupError::StaleReference)
        );
    }

    let reference = store.prepare_identity_export(scope.identity).unwrap();
    platform.selected = Some(reference.clone());
    platform.authentication_error = None;
    platform.calls.clear();
    assert_eq!(
        store.confirm_backup(&reference, &mut platform),
        Err(BackupError::Platform(BackupPortError::Conflict))
    );
    assert_eq!(
        platform.calls,
        [Step::Authenticate, Step::Stage, Step::Commit, Step::Cleanup]
    );
    assert_eq!(platform.artifact, Some(8));
    assert!(platform.staged.is_none());
    store.record_recent(scope, Some(peer)).unwrap();
}
