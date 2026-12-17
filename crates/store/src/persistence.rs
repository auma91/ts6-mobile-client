//! Own the lifetime of a store backed by a trusted native checkpoint port.
//! The native host provides authentication, encryption and rollback-resistant
//! storage. This module provides no platform storage or cryptography.

use std::num::NonZeroU64;

use crate::{Bookmark, MetadataError, PeerConfirmation, PeerFingerprint, Scope, Store, StoreError};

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
