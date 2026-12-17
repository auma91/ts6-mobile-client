//! Own the lifetime of a store backed by a trusted native checkpoint port.
//! The native host provides authentication, encryption and rollback-resistant
//! storage. This module provides no platform storage or cryptography.

use std::num::NonZeroU64;

use ts6_session::control::Error as KeyError;

use crate::{
    Bookmark, MetadataError, PeerConfirmation, PeerFingerprint, Profile, ProfileState, Scope,
    Store, StoreError,
};

#[cfg(test)]
mod tests;

pub type Generation = NonZeroU64;

/// One logical view of the native store after recovery.
pub struct OpenState {
    /// Current head from trusted native state, independent of the snapshot.
    pub committed_generation: Option<Generation>,
    /// Highest durable reservation, including those that never committed.
    pub last_reserved_generation: Option<Generation>,
    /// Authenticated and decrypted metadata for the current head, in memory.
    pub authenticated_bytes: Option<Vec<u8>>,
    /// Complete current inventory of local identity IDs and native handles.
    pub inventory: Vec<(NonZeroU64, NonZeroU64)>,
}

impl OpenState {
    fn reopen_store(&self) -> Result<Store, PersistenceError> {
        if self.committed_generation > self.last_reserved_generation {
            return Err(PersistenceError::InvalidNativeState);
        }
        match (self.committed_generation, &self.authenticated_bytes) {
            (Some(generation), Some(bytes)) => Store::reopen(bytes, generation, &self.inventory)
                .map_err(PersistenceError::Metadata),
            (None, None) if self.inventory.is_empty() => Ok(Store::default()),
            _ => Err(PersistenceError::InvalidNativeState),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    Unavailable,
    Authentication,
    RecoveryRequired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReserveError {
    Unavailable,
    Exhausted,
    Indeterminate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitError {
    /// Known failure before publication. The reservation is still spent.
    Unavailable,
    /// The committed generation differs from the owner's expected head.
    Stale,
    /// The proposed registrations differ from the complete native inventory.
    Inventory,
    /// Pending recovery blocked publication even if the head and inventory match.
    RecoveryRequired,
    /// Publication may have happened. Resolve durable state before reopening.
    Indeterminate,
}

/// Sanitized outcomes contain no checkpoint contents or registration details.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistenceError {
    Load(LoadError),
    Reserve(ReserveError),
    Commit(CommitError),
    Metadata(MetadataError),
    InvalidNativeState,
    Retired,
}

/// Sanitized outcomes of checking committed trust and changing local lock state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginError {
    Persistence(PersistenceError),
    Store(StoreError),
    /// The selected identity and handle pair is absent from the checkpoint.
    UncommittedRegistration,
    /// The checkpoint lacks a matching pin for the selected identity and server.
    UncommittedPin,
}

/// Trusted synchronous operations for one local store. Implementations must
/// coordinate across writers and prevent either counter from rolling back after
/// restart. The native host owns inventory recovery and prevents handle rebinding.
pub trait CheckpointPort {
    /// Read the trusted head, reservation counter and complete current native
    /// inventory independently of the checkpoint bytes. Authenticate the
    /// snapshot for this store, head and inventory before returning plaintext.
    /// Bound input before decryption using the format's [crate::MAX_METADATA_BYTES]
    /// plaintext limit. Report an error for a missing or invalid committed
    /// checkpoint or unresolved native recovery. An absent head means this
    /// store has never committed a checkpoint.
    fn load(&mut self) -> Result<OpenState, LoadError>;

    /// Atomically advance the durable reservation counter and return the new
    /// generation, greater than every prior reservation and committed head.
    /// It is spent even if serialization or publication fails. Return
    /// [ReserveError::Exhausted] at the maximum and [ReserveError::Indeterminate]
    /// when the advance cannot be confirmed. Recovery must preserve the high
    /// water mark before allowing further reservations.
    fn reserve_generation(&mut self) -> Result<Generation, ReserveError>;

    /// Use this writer's fresh reservation for one publication attempt. In one atomic
    /// transaction, reject pending recovery with [CommitError::RecoveryRequired],
    /// compare `expected` to the head and `inventory` to all native registrations,
    /// then publish the head and protected checkpoint together. Serialize this with
    /// inventory changes and recovery. Keep the inventory journal until a fresh
    /// checkpoint of recovered state is durable. See [Store::recover_inventory].
    /// Encrypt and authenticate the borrowed plaintext for this store, generation
    /// and inventory before writing. Keep plaintext in memory and never log it.
    /// Return success only after durable publication. Errors other than indeterminate
    /// leave the committed head and checkpoint unchanged by this attempt.
    fn commit_checkpoint(
        &mut self,
        expected: Option<Generation>,
        generation: Generation,
        inventory: &[(NonZeroU64, NonZeroU64)],
        plaintext: &[u8],
    ) -> Result<(), CommitError>;
}

/// Native support for a serialized local profile unlock.
pub trait CheckpointUnlockPort: CheckpointPort {
    /// Serialize across all ports for this store with checkpoint publication,
    /// native inventory changes and recovery. Hold that boundary while loading
    /// a fresh view with the guarantees of [`CheckpointPort::load`] and running
    /// `operation`. Resolve the native handle for `scope` only on demand from
    /// the operation, under the same boundary. Return load or recovery errors
    /// without running the operation.
    fn with_unlock<T>(
        &mut self,
        scope: Scope,
        operation: impl FnOnce(OpenState, &dyn Fn() -> Result<NonZeroU64, KeyError>) -> T,
    ) -> Result<T, LoadError>;
}

/// Owns a private store opened against the committed generation.
///
/// ```compile_fail
/// use ts6_store::{persistence::{CheckpointOwner, CheckpointPort}, Store};
///
/// fn replace(owner: &mut CheckpointOwner<impl CheckpointPort>) -> Store {
///     std::mem::take(&mut owner.store)
/// }
/// ```
///
/// ```compile_fail
/// use ts6_session::transport::VerifiedPeer;
/// use ts6_store::{persistence::{CheckpointOwner, CheckpointPort}, KeyPort};
///
/// fn raw_keys(
///     owner: &CheckpointOwner<impl CheckpointPort>,
///     peer: VerifiedPeer,
///     keys: &impl KeyPort,
/// ) {
///     let _ = owner.store.connection_keys(peer, keys);
/// }
/// ```
pub struct CheckpointOwner<P> {
    port: P,
    store: Store,
    committed: Option<Generation>,
    last_reserved: Option<Generation>,
    retired: bool,
}

/// Staged metadata for one checkpoint owner. Publish changes with
/// [`CheckpointOwner::checkpoint`] after the edit borrow ends.
///
/// ```compile_fail
/// use ts6_store::{persistence::MetadataEdit, Store};
///
/// fn raw_store<'a>(edit: &'a MetadataEdit<'_>) -> &'a Store {
///     edit
/// }
/// ```
pub struct MetadataEdit<'a>(&'a mut Store);

impl MetadataEdit<'_> {
    /// See [`Store::check_profile_capacity`].
    pub fn check_profile_capacity(&self, identity: NonZeroU64) -> Result<(), StoreError> {
        self.0.check_profile_capacity(identity)
    }

    /// Stage a registration by its local identity and inventory handle.
    /// The native port checks the complete inventory at publication.
    pub fn register_profile(
        &mut self,
        identity: NonZeroU64,
        handle: NonZeroU64,
    ) -> Result<(), StoreError> {
        self.0.register_profile(identity, handle)
    }

    /// See [`Store::prepare_peer`].
    pub fn prepare_peer(
        &self,
        scope: Scope,
        verified: PeerFingerprint,
    ) -> Result<PeerConfirmation, StoreError> {
        self.0.prepare_peer(scope, verified)
    }

    /// See [`Store::confirm_peer`].
    pub fn confirm_peer(&mut self, review: PeerConfirmation) -> Result<(), StoreError> {
        self.0.confirm_peer(review)
    }

    /// See [`Store::pinned_peer`].
    pub fn pinned_peer(&self, scope: Scope) -> Result<Option<PeerFingerprint>, StoreError> {
        self.0.pinned_peer(scope)
    }

    /// See [`Store::put_bookmark`].
    pub fn put_bookmark(
        &mut self,
        scope: Scope,
        bookmark: Bookmark,
    ) -> Result<Option<Bookmark>, StoreError> {
        self.0.put_bookmark(scope, bookmark)
    }

    /// Return the staged bookmark for this profile and server, if present.
    pub fn bookmark(
        &self,
        scope: Scope,
        bookmark: NonZeroU64,
    ) -> Result<Option<&Bookmark>, StoreError> {
        self.0.bookmark(scope, bookmark)
    }

    /// Remove a bookmark within the specified profile and server.
    pub fn remove_bookmark(
        &mut self,
        scope: Scope,
        bookmark: NonZeroU64,
    ) -> Result<Option<Bookmark>, StoreError> {
        self.0.remove_bookmark(scope, bookmark)
    }
}

impl<P: CheckpointPort> CheckpointOwner<P> {
    /// Open an empty native store or an authenticated checkpoint. After a conflict
    /// or uncertain result, open a fresh owner once the port supplies recovered state.
    pub fn open(mut port: P) -> Result<Self, PersistenceError> {
        let state = port.load().map_err(PersistenceError::Load)?;
        Ok(Self {
            store: state.reopen_store()?,
            port,
            committed: state.committed_generation,
            last_reserved: state.last_reserved_generation,
            retired: false,
        })
    }

    /// Check that the staged registration and scoped peer pin agree with the
    /// current authenticated checkpoint. A native revalidation failure retires
    /// this owner. Local trust errors allow edits and publication before retrying.
    /// Success describes the loaded view. Authentication and admission still
    /// require connection-bound authorization.
    pub fn check_committed_peer(
        &mut self,
        scope: Scope,
        fingerprint: PeerFingerprint,
    ) -> Result<(), LoginError> {
        if self.retired {
            return Err(LoginError::Persistence(PersistenceError::Retired));
        }
        // Leave the owner retired if the native load fails or unwinds.
        self.retired = true;
        let state = self
            .port
            .load()
            .map_err(PersistenceError::Load)
            .map_err(LoginError::Persistence)?;
        let committed =
            Self::revalidate_checkpoint(&state, self.committed, &mut self.last_reserved)
                .map_err(LoginError::Persistence)?;
        self.retired = false;
        Self::check_checkpoint_peer(&self.store, &committed, scope, fingerprint)?;
        Ok(())
    }

    /// Lock one local profile without accessing native keys.
    pub fn lock_profile(&mut self, identity: NonZeroU64) -> Result<(), LoginError> {
        if self.retired {
            return Err(LoginError::Persistence(PersistenceError::Retired));
        }
        self.store.lock_profile(identity).map_err(LoginError::Store)
    }

    fn check_checkpoint_peer<'a>(
        store: &'a Store,
        committed: &Store,
        scope: Scope,
        fingerprint: PeerFingerprint,
    ) -> Result<&'a Profile, LoginError> {
        let local = store.profile(scope.identity).map_err(LoginError::Store)?;
        let durable = committed
            .profile(scope.identity)
            .map_err(|_| LoginError::UncommittedRegistration)?;
        if durable.instance.handle() != local.instance.handle() {
            return Err(LoginError::UncommittedRegistration);
        }
        local
            .check_peer(scope.server, Some(fingerprint))
            .map_err(LoginError::Store)?;
        durable
            .check_peer(scope.server, Some(fingerprint))
            .map_err(|_| LoginError::UncommittedPin)?;
        Ok(local)
    }

    fn revalidate_checkpoint(
        state: &OpenState,
        expected: Option<Generation>,
        last_reserved: &mut Option<Generation>,
    ) -> Result<Store, PersistenceError> {
        if state.committed_generation < expected || state.last_reserved_generation < *last_reserved
        {
            return Err(PersistenceError::InvalidNativeState);
        }
        if state.committed_generation != expected {
            return Err(PersistenceError::Metadata(MetadataError::Stale));
        }
        let committed = state.reopen_store()?;
        *last_reserved = state.last_reserved_generation;
        Ok(committed)
    }

    /// Discard process-local state and return the port for native recovery.
    pub fn into_port(self) -> P {
        self.port
    }

    /// Borrow staged metadata while this owner is active.
    /// After retirement, open a fresh owner with the recovered port state.
    pub fn edit_metadata(&mut self) -> Result<MetadataEdit<'_>, PersistenceError> {
        if self.retired {
            return Err(PersistenceError::Retired);
        }
        Ok(MetadataEdit(&mut self.store))
    }

    /// Reserve a new generation and attempt publication once. A known storage
    /// failure can be retried with a fresh reservation. A conflict, pending
    /// recovery or uncertain result retires this owner.
    pub fn checkpoint(&mut self) -> Result<Generation, PersistenceError> {
        if self.retired {
            return Err(PersistenceError::Retired);
        }
        let profiles = self
            .store
            .profiles()
            .map_err(|_| PersistenceError::Metadata(MetadataError::Busy))?;

        // Leave the owner retired if a native call unwinds with no outcome.
        self.retired = true;
        let generation = match self.port.reserve_generation() {
            Ok(generation) => generation,
            Err(error) => {
                self.retired = error == ReserveError::Indeterminate;
                return Err(PersistenceError::Reserve(error));
            }
        };
        if Some(generation) <= self.last_reserved {
            return Err(PersistenceError::InvalidNativeState);
        }
        self.last_reserved = Some(generation);

        let mut publication = Ok(());
        let result = self.store.checkpoint(generation, |bytes| {
            let inventory: Vec<_> = profiles
                .iter()
                .map(|(&identity, profile)| (identity, profile.instance.handle()))
                .collect();
            publication =
                self.port
                    .commit_checkpoint(self.committed, generation, &inventory, bytes);
            publication.is_ok()
        });
        if let Err(error) = publication {
            self.retired = error != CommitError::Unavailable;
            return Err(PersistenceError::Commit(error));
        }

        self.retired = false;
        result.map_err(PersistenceError::Metadata)?;
        self.committed = Some(generation);
        Ok(generation)
    }
}

impl<P: CheckpointUnlockPort> CheckpointOwner<P> {
    /// Unlock one local profile using the committed registration and scoped pin.
    /// Failed unlocks leave an available profile locked. Native revalidation
    /// failures retire the owner. Authentication and admission require their
    /// own connection-bound authorization.
    pub fn unlock_profile(
        &mut self,
        scope: Scope,
        fingerprint: PeerFingerprint,
    ) -> Result<(), LoginError> {
        if self.retired {
            return Err(LoginError::Persistence(PersistenceError::Retired));
        }
        let locked = self.store.lock_profile(scope.identity);
        self.retired = true;
        let result = self
            .port
            .with_unlock(scope, |state, lookup| {
                let committed =
                    Self::revalidate_checkpoint(&state, self.committed, &mut self.last_reserved)
                        .map_err(LoginError::Persistence)?;
                locked.map_err(LoginError::Store)?;
                let local =
                    Self::check_checkpoint_peer(&self.store, &committed, scope, fingerprint)?;
                local
                    .verify_handle(lookup())
                    .map_err(|error| LoginError::Store(StoreError::KeyPort(error)))?;
                Ok(())
            })
            .map_err(|error| LoginError::Persistence(PersistenceError::Load(error)))
            .and_then(|result| result);
        self.retired = matches!(result, Err(LoginError::Persistence(_)));
        result?;
        self.store
            .profile_mut(scope.identity)
            .map_err(LoginError::Store)?
            .state = ProfileState::Unlocked;
        Ok(())
    }
}
