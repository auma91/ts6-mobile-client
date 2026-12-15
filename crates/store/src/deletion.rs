use std::fmt;
use std::sync::Arc;

use super::{Error, Id, ProfileState, Store, StoreError};

#[cfg(test)]
mod tests;

/// A process-local registration shared with the session and platform owners.
/// Compare instances to distinguish registrations that reuse numeric IDs.
#[derive(Clone)]
pub struct ProfileInstance(Arc<Registration>);

struct Registration {
    owner: Arc<()>,
    identity: Id,
    handle: Id,
}

impl ProfileInstance {
    pub(super) fn new(owner: Arc<()>, identity: Id, handle: Id) -> Self {
        Self(Arc::new(Registration {
            owner,
            identity,
            handle,
        }))
    }

    pub fn identity(&self) -> Id {
        self.0.identity
    }

    pub fn handle(&self) -> Id {
        self.0.handle
    }
}

impl PartialEq for ProfileInstance {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ProfileInstance {}

impl fmt::Debug for ProfileInstance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProfileInstance")
            .finish_non_exhaustive()
    }
}

/// Opaque reference to the exact profile presented for deletion review.
/// The caller records the user's decision by passing it to
/// [`Store::confirm_profile_deletion`].
pub struct DeletionConfirmation(ProfileInstance);

impl fmt::Debug for DeletionConfirmation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DeletionConfirmation")
            .finish_non_exhaustive()
    }
}

/// Session owner's portable deletion boundary.
pub trait SessionRetirementPort {
    /// Retire all sessions and in-flight work for this instance across servers,
    /// including reconnects, pending media and cached key access. Return `Ok`
    /// once these have been quiesced and further work for this instance is fenced
    /// off. The call must tolerate retries after partial or uncertain retirement.
    fn retire_sessions(&mut self, profile: &ProfileInstance) -> Result<(), Error>;
}

/// Platform owner's portable deletion boundary.
pub trait ProfileDestructionPort {
    /// Destroy all platform-owned material for this registration. Use the
    /// association recorded when the material was assigned to this instance.
    /// A numeric handle alone cannot identify material after handle reuse.
    /// Return `Ok` only after all of the instance's material is gone. A retry
    /// must safely handle material already destroyed, including after an
    /// uncertain result. Return an error if the association or outcome is unknown.
    fn destroy_material(&mut self, profile: &ProfileInstance) -> Result<(), Error>;
}

impl Store {
    /// Obtain the live registration for the host to associate with its session
    /// work and platform material. Bind that association on registration or
    /// after migration, before the profile can be used or presented for deletion.
    pub fn profile_instance(&self, identity: Id) -> Result<ProfileInstance, StoreError> {
        Ok(self.profile(identity)?.instance.clone())
    }

    /// Capture the instance before presenting the deletion confirmation.
    /// A pending deletion can be prepared again if the original was lost.
    /// Preparing a confirmation leaves the profile state as it was.
    pub fn prepare_profile_deletion(
        &self,
        identity: Id,
    ) -> Result<DeletionConfirmation, StoreError> {
        let profile = self
            .profiles()?
            .get(&identity)
            .ok_or(StoreError::MissingProfile)?;
        Ok(DeletionConfirmation(profile.instance.clone()))
    }

    /// Invoke after explicit confirmation for the prepared instance. A valid
    /// confirmation blocks profile access before calling either port. A failure
    /// keeps the profile pending with its metadata retained and inaccessible.
    /// Retry with the same confirmation to resume from the unfinished step.
    /// Repeating a completed deletion succeeds without calling the ports while
    /// the identity is vacant. A replacement requires its own confirmation.
    pub fn confirm_profile_deletion(
        &mut self,
        confirmation: &DeletionConfirmation,
        sessions: &mut impl SessionRetirementPort,
        platform: &mut impl ProfileDestructionPort,
    ) -> Result<(), StoreError> {
        let instance = &confirmation.0;
        if !Arc::ptr_eq(&self.registration_owner, &instance.0.owner) {
            return Err(StoreError::StaleDeletionConfirmation);
        }

        let profiles = self.profiles_mut()?;
        let identity = instance.identity();
        let Some(profile) = profiles.get_mut(&identity) else {
            return Ok(());
        };
        if profile.instance != *instance {
            return Err(StoreError::StaleDeletionConfirmation);
        }

        if !matches!(profile.state, ProfileState::DestroyingMaterial) {
            profile.state = ProfileState::RetiringSessions;
            sessions
                .retire_sessions(instance)
                .map_err(StoreError::SessionRetirement)?;
            profile.state = ProfileState::DestroyingMaterial;
        }

        platform
            .destroy_material(instance)
            .map_err(StoreError::MaterialDestruction)?;
        profiles.remove(&identity);
        Ok(())
    }
}
