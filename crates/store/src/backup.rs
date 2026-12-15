use std::fmt;
use std::sync::Arc;

use super::{Id, Profile, ProfileInstance, ProfileState, Store, StoreError};

#[cfg(test)]
mod tests;

/// A process-local, fixed-size reference to one reviewed platform operation.
/// Clones identify the same operation and share its single confirmation.
#[derive(Clone)]
pub struct BackupReference(Arc<BackupTarget>);

impl BackupReference {
    pub fn target(&self) -> &BackupTarget {
        &self.0
    }
}

impl PartialEq for BackupReference {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for BackupReference {}

impl fmt::Debug for BackupReference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BackupReference")
            .finish_non_exhaustive()
    }
}

pub enum BackupTarget {
    Export(ProfileInstance),
    /// A vacant local slot. The platform verifies the portable identity that
    /// the user chose to restore into this slot.
    Restore(Id),
}

/// Successful native verification of the complete, staged operation.
pub enum VerifiedBackup {
    Export(BackupReference),
    Restore {
        reference: BackupReference,
        handle: Id,
    },
}

/// Stable, sanitized outcomes from the platform. Never include raw errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupPortError {
    Unconfirmed,
    AuthenticationFailed,
    WrongPassphrase,
    VerificationFailed,
    Interrupted,
    Conflict,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupError {
    Store(StoreError),
    StaleReference,
    InvalidVerification,
    Platform(BackupPortError),
    /// The platform could not confirm rollback. Retry cleanup before starting
    /// another backup operation.
    CleanupRequired(BackupPortError),
}

impl From<StoreError> for BackupError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// Offline platform boundary. Bind the native selection and consent to the
/// exact reference before confirmation. Resolve every call against that same
/// platform operation. Keep user input, credentials, passphrases, key bytes,
/// backup bytes and paths in native code. All outcomes must be sanitized.
/// The host discards unused native selections when review is cancelled or
/// superseded, and must finish durable recovery before exposing its inventory.
pub trait BackupPort {
    /// Require fresh platform reauthentication for this operation, independent
    /// of any store or session unlock. Reject missing consent or a stale native
    /// selection. A returned error guarantees that no grant or staged material
    /// remains. If this call unwinds, cleanup must resolve any grant issued for
    /// the reference.
    fn reauthenticate(&mut self, reference: &BackupReference) -> Result<(), BackupPortError>;

    /// Stage under the exact reference using its one-use authentication grant.
    /// Export resolves the exact registration's material and stages it as a
    /// complete authenticated, encrypted portable identity.
    /// Restore authenticates the full backup, verifies the recovered key matches
    /// the reviewed identity, and stages it under a fresh, exclusive local handle.
    /// Keep staged material private and any restore handle reserved through
    /// commit or cleanup, even if staging unwinds before returning the handle.
    /// On error or unwind, partial work remains addressable by this reference
    /// for cleanup.
    fn stage_verified(
        &mut self,
        reference: &BackupReference,
    ) -> Result<VerifiedBackup, BackupPortError>;

    /// Publish only the verified stage, atomically and with overwrite disabled.
    /// Reject expired or revoked authorization. Associate restored material with
    /// the exact new registration for later access and deletion. On error or
    /// unwind, cleanup must be able to roll back any uncertain outcome.
    fn commit(
        &mut self,
        reference: &BackupReference,
        restored: Option<&ProfileInstance>,
    ) -> Result<(), BackupPortError>;

    /// Idempotently revoke the grant and roll back all partial or uncertain work
    /// belonging to the exact operation, including a partially published result.
    /// Preserve all pre-existing material. Allow retries after an unwind even
    /// if rollback already completed. Return an error if the reference is unknown
    /// or if complete rollback cannot be established.
    fn cleanup(&mut self, reference: &BackupReference) -> Result<(), BackupPortError>;
}

#[derive(Default)]
pub(super) enum BackupState {
    #[default]
    Idle,
    Prepared(BackupReference),
    Cleanup {
        reference: BackupReference,
        handle: Option<Id>,
    },
}

impl BackupState {
    pub(super) fn check_registration(&self, identity: Id, handle: Id) -> Result<(), StoreError> {
        if let Self::Cleanup {
            reference,
            handle: reserved,
        } = self
        {
            if *reserved == Some(handle)
                || matches!(reference.target(), BackupTarget::Restore(target) if *target == identity)
            {
                return Err(StoreError::BackupCleanupPending);
            }
        }
        Ok(())
    }

    pub(super) fn invalidate_restore(&mut self, identity: Id) {
        if matches!(self, Self::Prepared(reference)
            if matches!(reference.target(), BackupTarget::Restore(target) if *target == identity))
        {
            *self = Self::Idle;
        }
    }

    pub(super) fn invalidate_export(&mut self, identity: Id) {
        if matches!(self, Self::Prepared(reference)
            if matches!(reference.target(), BackupTarget::Export(profile) if profile.identity() == identity))
        {
            *self = Self::Idle;
        }
    }
}

impl Store {
    /// Capture the unlocked registration before presenting export for review.
    /// Preparing a new operation supersedes the previous unconfirmed reference.
    pub fn prepare_identity_export(
        &mut self,
        identity: Id,
    ) -> Result<BackupReference, BackupError> {
        let profile = self.profile(identity)?;
        if !matches!(profile.state, ProfileState::Unlocked) {
            return Err(StoreError::ProfileLocked.into());
        }
        self.prepare_backup(BackupTarget::Export(profile.instance.clone()))
    }

    /// Prepare review of a restore into a new local slot. Existing profiles,
    /// including locked profiles and those pending deletion, cannot be replaced.
    pub fn prepare_identity_restore(
        &mut self,
        identity: Id,
    ) -> Result<BackupReference, BackupError> {
        if self.profiles()?.contains_key(&identity) {
            return Err(StoreError::DuplicateProfile.into());
        }
        self.prepare_backup(BackupTarget::Restore(identity))
    }

    fn prepare_backup(&mut self, target: BackupTarget) -> Result<BackupReference, BackupError> {
        if matches!(self.backup, BackupState::Cleanup { .. }) {
            return Err(StoreError::BackupCleanupPending.into());
        }
        let reference = BackupReference(Arc::new(target));
        self.backup = BackupState::Prepared(reference.clone());
        Ok(reference)
    }

    /// Discard a reference when the user cancels before confirmation.
    pub fn cancel_backup(&mut self, reference: &BackupReference) -> Result<(), BackupError> {
        self.consume_backup_confirmation(reference)
    }

    fn consume_backup_confirmation(
        &mut self,
        reference: &BackupReference,
    ) -> Result<(), BackupError> {
        if !matches!(&self.backup, BackupState::Prepared(prepared) if prepared == reference) {
            return Err(BackupError::StaleReference);
        }
        self.backup = BackupState::Idle;
        Ok(())
    }

    /// Call only after explicit confirmation of this reference. It is consumed
    /// even on failure. A restore is published to the store only after native
    /// commit, with its own locked registration and empty local metadata.
    /// If a platform call unwinds, the host can recover the reference with
    /// [`Store::pending_backup_cleanup`] and retry rollback.
    pub fn confirm_backup(
        &mut self,
        reference: &BackupReference,
        platform: &mut impl BackupPort,
    ) -> Result<(), BackupError> {
        self.consume_backup_confirmation(reference)?;
        match reference.target() {
            BackupTarget::Export(expected) => {
                let profile = self.profile(expected.identity())?;
                if profile.instance != *expected {
                    return Err(BackupError::StaleReference);
                }
                if !matches!(profile.state, ProfileState::Unlocked) {
                    return Err(StoreError::ProfileLocked.into());
                }
            }
            BackupTarget::Restore(identity) => {
                if self.profiles()?.contains_key(identity) {
                    return Err(StoreError::DuplicateProfile.into());
                }
            }
        }

        // Reauthentication can issue a grant before it returns.
        self.backup = BackupState::Cleanup {
            reference: reference.clone(),
            handle: None,
        };
        if let Err(error) = platform.reauthenticate(reference) {
            self.backup = BackupState::Idle;
            return Err(BackupError::Platform(error));
        }

        let result = (|| {
            let verified = platform
                .stage_verified(reference)
                .map_err(BackupError::Platform)?;
            match (reference.target(), verified) {
                (BackupTarget::Export(_), VerifiedBackup::Export(verified))
                    if verified == *reference =>
                {
                    platform
                        .commit(reference, None)
                        .map_err(BackupError::Platform)
                }
                (
                    BackupTarget::Restore(identity),
                    VerifiedBackup::Restore {
                        reference: verified,
                        handle,
                    },
                ) if verified == *reference => {
                    self.backup = BackupState::Cleanup {
                        reference: reference.clone(),
                        handle: Some(handle),
                    };
                    let owner = Arc::clone(&self.registration_owner);
                    let profiles = self.profiles_mut()?;
                    Self::check_registration(profiles, *identity, handle)?;
                    let instance = ProfileInstance::new(owner, *identity, handle);
                    platform
                        .commit(reference, Some(&instance))
                        .map_err(BackupError::Platform)?;
                    profiles.insert(*identity, Profile::locked(instance));
                    Ok(())
                }
                _ => Err(BackupError::InvalidVerification),
            }
        })();

        match result {
            Ok(()) => self.backup = BackupState::Idle,
            Err(_) => self.retry_backup_cleanup(reference, platform)?,
        }
        result
    }

    /// Recover the reference if the original caller lost it. Native code owns
    /// durable recovery after the store is dropped.
    pub fn pending_backup_cleanup(&self) -> Option<&BackupReference> {
        match &self.backup {
            BackupState::Cleanup { reference, .. } => Some(reference),
            _ => None,
        }
    }

    /// Retry rollback of this failed operation without repeating backup work.
    pub fn retry_backup_cleanup(
        &mut self,
        reference: &BackupReference,
        platform: &mut impl BackupPort,
    ) -> Result<(), BackupError> {
        if self.pending_backup_cleanup() != Some(reference) {
            return Err(BackupError::StaleReference);
        }
        platform
            .cleanup(reference)
            .map_err(BackupError::CleanupRequired)?;
        self.backup = BackupState::Idle;
        Ok(())
    }
}
