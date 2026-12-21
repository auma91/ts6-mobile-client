//! Own the lifetime of a store backed by a trusted native checkpoint port.
//! The native host provides authentication, encryption and rollback-resistant
//! storage. This module provides no platform storage or cryptography.

use std::cell::{Cell, RefCell};
use std::num::NonZeroU64;

use ts6_session::control::{Context, Control, Error as KeyError};
use ts6_session::ports::{AudioSource, Clock};
use ts6_session::transport::{
    Backend, Driver, Failure, KeyRequest, KeyUse, Phase as DriverPhase, SetupToken, VerifiedPeer,
};

use crate::{
    Bookmark, KeyPort, MetadataError, PeerConfirmation, PeerFingerprint, Profile, ProfileState,
    Scope, Store, StoreError,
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

/// Sanitized outcomes of checkpoint login and its staged metadata changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginError {
    Persistence(PersistenceError),
    Store(StoreError),
    /// The selected identity and handle pair is absent from the checkpoint.
    UncommittedRegistration,
    /// The checkpoint lacks a matching pin for the selected identity and server.
    UncommittedPin,
    /// This login has not successfully admitted its connection.
    NotAdmitted,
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

/// Native support for serialized local unlock and connection key lookup.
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

    /// Stage this profile's recents preference. Disabling clears its list.
    pub fn set_recents_enabled(
        &mut self,
        identity: NonZeroU64,
        enabled: bool,
    ) -> Result<(), StoreError> {
        self.0.set_recents_enabled(identity, enabled)
    }

    /// Return this profile's staged logical server IDs, most recent first.
    pub fn recents(&self, identity: NonZeroU64) -> Result<&[NonZeroU64], StoreError> {
        self.0.recents(identity)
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
    /// Bind login to one driver's verified peer and an already unlocked profile.
    /// Use the login for authentication, then for admission after synchronization.
    pub fn connection_login(&mut self, peer: VerifiedPeer) -> CheckpointLogin<'_, P> {
        CheckpointLogin {
            owner: self,
            peer,
            authentication_used: Cell::new(false),
            authenticated: false,
            admission_used: Cell::new(false),
            admitted: false,
        }
    }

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
        self.with_revalidated_checkpoint(scope, |store, committed, lookup| {
            locked.map_err(LoginError::Store)?;
            Self::check_checkpoint_peer(store, committed, scope, fingerprint)?
                .verify_handle(lookup())
                .map_err(|error| LoginError::Store(StoreError::KeyPort(error)))?;
            Ok(())
        })?;
        self.store
            .profile_mut(scope.identity)
            .map_err(LoginError::Store)?
            .state = ProfileState::Unlocked;
        Ok(())
    }

    fn with_revalidated_checkpoint<T>(
        &mut self,
        scope: Scope,
        operation: impl FnOnce(
            &Store,
            &Store,
            &dyn Fn() -> Result<NonZeroU64, KeyError>,
        ) -> Result<T, LoginError>,
    ) -> Result<T, LoginError> {
        if self.retired {
            return Err(LoginError::Persistence(PersistenceError::Retired));
        }
        self.retired = true;
        let result = self
            .port
            .with_unlock(scope, |state, lookup| {
                let committed =
                    Self::revalidate_checkpoint(&state, self.committed, &mut self.last_reserved)
                        .map_err(LoginError::Persistence)?;
                operation(&self.store, &committed, lookup)
            })
            .map_err(|error| LoginError::Persistence(PersistenceError::Load(error)))
            .and_then(|result| result);
        self.retired = matches!(result, Err(LoginError::Persistence(_)));
        result
    }
}

/// Checkpoint authorization for one verified connection. Each key use compares
/// a fresh checkpoint and holds the native boundary through synchronous use.
/// Driver callbacks on this path must use the handle synchronously and avoid
/// reentering the checkpoint port for this store.
pub struct CheckpointLogin<'a, P> {
    owner: &'a mut CheckpointOwner<P>,
    peer: VerifiedPeer,
    authentication_used: Cell<bool>,
    authenticated: bool,
    admission_used: Cell<bool>,
    admitted: bool,
}

type DriverTransport<'a, B, C> = &'a RefCell<Driver<B, C>>;

impl<P: CheckpointUnlockPort> CheckpointLogin<'_, P> {
    /// Cancel this login's exact unbound setup without accessing the checkpoint.
    /// A foreign driver or a published connection returns `Failure::Stale`.
    /// The driver owner must poll through `Closing` and poll after cancellation
    /// to collect any retained denial.
    pub fn cancel_setup<B: Backend, C: Clock>(
        &self,
        driver: &mut Driver<B, C>,
    ) -> Result<DriverPhase, Failure> {
        if !driver.matches_verified_peer(&self.peer) {
            return Err(Failure::Stale);
        }
        driver.cancel_setup(self.peer.context())
    }

    /// Verify trust and authenticate on the exact connection that issued the peer.
    pub fn authenticate<B: Backend, C: Clock>(
        &mut self,
        driver: &mut Driver<B, C>,
    ) -> Result<(), Failure> {
        // Driver::authenticate can expire a candidate before it asks for keys.
        if !driver.matches_verified_peer(&self.peer) {
            return Err(Failure::Stale);
        }
        self.with_keys(KeyUse::Authentication, |context, keys| {
            driver.authenticate(context, keys)
        })?;
        self.authenticated = true;
        Ok(())
    }

    /// Use a fresh authorization to admit the connection authenticated by this login.
    pub fn ready<'d, B: Backend, C: Clock, A: AudioSource, K: Clock>(
        &mut self,
        driver: DriverTransport<'d, B, C>,
        audio: A,
        clock: K,
    ) -> Result<Control<DriverTransport<'d, B, C>, A, K>, KeyError> {
        self.with_admission(driver, |context, keys| {
            Driver::ready(driver, context, keys, audio, clock)
        })
    }

    /// Use the same admission stage when replacing an existing connection.
    pub fn reconnect<B: Backend, C: Clock, A: AudioSource, K: Clock>(
        &mut self,
        driver: &RefCell<Driver<B, C>>,
        control: &mut Control<DriverTransport<'_, B, C>, A, K>,
    ) -> Result<(), KeyError> {
        self.with_admission(driver, |context, keys| {
            Driver::reconnect(driver, context, keys, control)
        })
    }

    /// Stage this login's server if its profile opted in and this login's
    /// [`Self::ready`] or [`Self::reconnect`] succeeded. Publish with
    /// [`CheckpointOwner::checkpoint`] after the login borrow ends.
    pub fn stage_recent(&mut self) -> Result<(), LoginError> {
        if self.owner.retired {
            return Err(LoginError::Persistence(PersistenceError::Retired));
        }
        if !self.admitted {
            return Err(LoginError::NotAdmitted);
        }
        let context = self.peer.context();
        let scope = Scope::new(context.server, context.identity);
        let fingerprint = self.peer.fingerprint();
        self.owner.check_committed_peer(scope, fingerprint)?;
        self.owner
            .store
            .record_recent(scope, Some(fingerprint))
            .map_err(LoginError::Store)
    }

    fn with_admission<B: Backend, C: Clock, T>(
        &mut self,
        driver: DriverTransport<'_, B, C>,
        operation: impl FnOnce(Context, &DriverKeys<'_>) -> Result<T, KeyError>,
    ) -> Result<T, KeyError> {
        if !self.authenticated {
            return Err(KeyError::Unverified);
        }
        let admitted = self.with_keys(KeyUse::Admission, |context, keys| {
            // A rejected key request tears down the candidate. Check its exact
            // driver before admission can reach that cleanup path.
            let matches_peer = driver
                .try_borrow()
                .map_err(|_| KeyError::Busy)?
                .matches_verified_peer(keys.peer);
            if !matches_peer {
                return Err(KeyError::Stale);
            }
            operation(context, keys)
        })?;
        self.admitted = true;
        Ok(admitted)
    }

    fn with_keys<T>(
        &mut self,
        purpose: KeyUse,
        operation: impl FnOnce(Context, &DriverKeys<'_>) -> T,
    ) -> T {
        let peer = &self.peer;
        let context = peer.context();
        let scope = Scope::new(context.server, context.identity);
        let fingerprint = peer.fingerprint();
        let used = match purpose {
            KeyUse::Authentication => &self.authentication_used,
            KeyUse::Admission => &self.admission_used,
        };
        let mut operation = Some(operation);
        let mut run = |peer_check, resolve: &dyn Fn() -> Result<NonZeroU64, KeyError>| {
            let keys = DriverKeys {
                peer,
                purpose,
                used,
                peer_check,
                resolve,
            };
            operation.take().expect("one driver operation")(context, &keys)
        };
        let result = self
            .owner
            .with_revalidated_checkpoint(scope, |store, committed, lookup| {
                let peer_check = store
                    .connection_profile(scope, fingerprint)
                    .map(|_| ())
                    .map_err(|error| match error {
                        StoreError::ChangedPeer => Failure::TrustChanged,
                        _ => Failure::Authentication,
                    });
                let resolve = || {
                    let profile = CheckpointOwner::<P>::check_checkpoint_peer(
                        store,
                        committed,
                        scope,
                        fingerprint,
                    )
                    .map_err(|_| KeyError::KeyUnavailable)?;
                    if !matches!(profile.state, ProfileState::Unlocked) {
                        return Err(KeyError::KeyUnavailable);
                    }
                    profile.verify_handle(lookup())
                };
                Ok(run(peer_check, &resolve))
            });
        result.unwrap_or_else(|_| {
            // Let the driver run its normal denial and teardown path. The
            // native port reports load errors before calling the operation.
            run(Err(Failure::Authentication), &|| {
                Err(KeyError::KeyUnavailable)
            })
        })
    }
}

struct DriverKeys<'a> {
    peer: &'a VerifiedPeer,
    purpose: KeyUse,
    used: &'a Cell<bool>,
    peer_check: Result<(), Failure>,
    resolve: &'a dyn Fn() -> Result<NonZeroU64, KeyError>,
}

impl KeyPort for DriverKeys<'_> {
    fn unlock(&self, _: NonZeroU64, _: NonZeroU64) -> Result<NonZeroU64, KeyError> {
        Err(KeyError::Unverified)
    }

    fn verify_peer(&self, token: SetupToken) -> Result<(), Failure> {
        if !self.peer.matches(token) {
            return Err(Failure::Stale);
        }
        self.peer_check
    }

    fn unlock_for_connection(&self, request: &KeyRequest) -> Result<NonZeroU64, KeyError> {
        if request.purpose() != self.purpose
            || !request.matches(self.peer)
            || self.used.replace(true)
        {
            return Err(KeyError::Stale);
        }
        (self.resolve)()
    }
}
