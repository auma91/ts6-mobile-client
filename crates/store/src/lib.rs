//! In-memory identity references and peer trust for the portable session.
//!
//! Take the driver's verified peer once per connection. Use the same
//! [`Store::connection_keys`] port for authentication and admission. The
//! immutable borrow holds the profile and pin stable through both checks.
//! Each check resolves the registered handle anew. A matching number cannot
//! detect platform key substitution behind a reused handle. The platform
//! must prevent rebinding and enforce revocation when using a key.
//! The backend must prove possession of the fingerprinted key and keep the
//! same connection through quit. The host must retire setup and active work
//! for a deleted registration, and close its Control on a synchronous
//! terminal authentication error. Only explicit user action starts a new
//! driver after a trust change. These bindings do not survive process exit.
//! Message content stays in the session. A native owner can protect the local
//! metadata from [Store::checkpoint] and restore it with [Store::reopen].
//! Treat the entire snapshot as private. Never write its plaintext to disk.
//!
//! Profile deletion coordinates session retirement and material destruction
//! through portable ports. The store retains pending state only for its own
//! lifetime. Native owners must provide durable recovery and platform erasure.
//!
//! Identity backup moves only identity material through a native [`BackupPort`].
//! The store authorizes one operation at a time using a [`BackupReference`].
//! The host owns consent, reauthentication, passphrase entry, the authenticated
//! encrypted format, bounded parsing, secure staging and atomic publication.
//! It also owns key protection, exclusion from ordinary device backups and
//! durable rollback and recovery across process death. The store receives only
//! sanitized outcomes, references and a verified restore's local key handle.
//! Restored profiles start locked with empty local metadata.
//!
//! ```
//! use ts6_session::control::Context;
//! use ts6_session::ports::Clock;
//! use ts6_session::transport::{Backend, Driver, Failure};
//! use ts6_store::{KeyPort, Store};
//!
//! fn authenticate<'a, B: Backend, C: Clock>(
//!     driver: &mut Driver<B, C>,
//!     candidate: Context,
//!     store: &'a Store,
//!     platform: &'a impl KeyPort,
//! ) -> Result<impl KeyPort + 'a, Failure> {
//!     let peer = driver.take_verified_peer(candidate)?;
//!     let keys = store.connection_keys(peer, platform);
//!     driver.authenticate(candidate, &keys)?;
//!     // Pass these keys to Driver::ready or Driver::reconnect after sync.
//!     Ok(keys)
//! }
//! ```

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::num::NonZeroU64 as Id;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use ts6_session::control::Error;
use ts6_session::transport::resolver::ServerAddress;
use ts6_session::transport::{Failure, KeyRequest, KeyUse, SetupToken, VerifiedPeer};

mod backup;
mod deletion;
mod metadata;
mod migration;

pub use backup::{
    BackupError, BackupPort, BackupPortError, BackupReference, BackupTarget, VerifiedBackup,
};
pub use deletion::{
    DeletionConfirmation, ProfileDestructionPort, ProfileInstance, SessionRetirementPort,
};
pub use metadata::{MetadataError, MAX_METADATA_BYTES};
pub use migration::{LegacyRecords, MigrationError, SchemaVersion};
pub use ts6_session::ports::KeyPort;
pub use ts6_session::transport::PeerFingerprint;

const RECENTS_LIMIT: usize = 8;

/// A local identity and a logical server, independent of connection epochs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Scope {
    pub server: Id,
    pub identity: Id,
}

impl Scope {
    pub fn new(server: Id, identity: Id) -> Self {
        Self { server, identity }
    }
}

/// One explicit decision about a particular registration, server and pin revision.
pub struct PeerConfirmation {
    instance: ProfileInstance,
    server: Id,
    previous: Option<Arc<PeerFingerprint>>,
    verified: PeerFingerprint,
}

impl PeerConfirmation {
    pub fn previous(&self) -> Option<PeerFingerprint> {
        self.previous.as_deref().copied()
    }
}

/// Reason codes contain no identity references or peer data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreError {
    MetadataFull,
    MigrationRequired,
    MissingProfile,
    DuplicateProfile,
    DuplicateHandle,
    DuplicateBookmark,
    InvalidEndpoint,
    ProfileLocked,
    DeletionPending,
    BackupCleanupPending,
    StaleDeletionConfirmation,
    SessionRetirement(Error),
    MaterialDestruction(Error),
    UntrustedPeer,
    ChangedPeer,
    TrustConflict,
    KeyPort(Error),
}

/// A proposed destination. New saves require direct address syntax.
/// Never include passwords or invite links.
pub struct Bookmark {
    id: Id,
    endpoint: String,
}

impl Bookmark {
    pub fn new(id: Id, endpoint: String) -> Self {
        Self { id, endpoint }
    }

    pub fn id(&self) -> Id {
        self.id
    }

    /// Original text for editing, including unsupported legacy syntax.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Validate the saved destination before starting a direct connection.
    pub fn address(&self) -> Result<ServerAddress, StoreError> {
        self.endpoint
            .parse()
            .map_err(|_| StoreError::InvalidEndpoint)
    }
}

struct Profile {
    instance: ProfileInstance,
    state: ProfileState,
    peers: BTreeMap<Id, Arc<PeerFingerprint>>,
    bookmarks: BTreeMap<(Id, Id), Bookmark>,
    endpoint_bytes: usize,
    recents_enabled: bool,
    recents: Vec<Id>,
}

#[derive(Clone, Copy)]
enum ProfileState {
    Locked,
    Unlocked,
    RetiringSessions,
    DestroyingMaterial,
}

impl Profile {
    fn locked(instance: ProfileInstance) -> Self {
        Self {
            instance,
            state: ProfileState::Locked,
            peers: BTreeMap::new(),
            bookmarks: BTreeMap::new(),
            endpoint_bytes: 0,
            recents_enabled: false,
            recents: Vec::new(),
        }
    }

    fn insert_bookmark(&mut self, server: Id, row: Bookmark) -> Option<Bookmark> {
        self.endpoint_bytes += row.endpoint.len();
        let old = self.bookmarks.insert((server, row.id), row);
        if let Some(previous) = &old {
            self.endpoint_bytes -= previous.endpoint.len();
        }
        old
    }

    fn check_available(&self) -> Result<(), StoreError> {
        match self.state {
            ProfileState::Locked | ProfileState::Unlocked => Ok(()),
            ProfileState::RetiringSessions | ProfileState::DestroyingMaterial => {
                Err(StoreError::DeletionPending)
            }
        }
    }

    fn check_peer(&self, server: Id, peer: Option<PeerFingerprint>) -> Result<(), StoreError> {
        match (self.peers.get(&server), peer) {
            (Some(pinned), Some(observed)) if **pinned == observed => Ok(()),
            (Some(_), Some(_)) => Err(StoreError::ChangedPeer),
            _ => Err(StoreError::UntrustedPeer),
        }
    }

    fn verify_handle(&self, resolved: Result<Id, Error>) -> Result<Id, Error> {
        let resolved = resolved?;
        if resolved != self.instance.handle() {
            return Err(Error::KeyUnavailable);
        }
        Ok(resolved)
    }
}

/// Process-local state. Profiles begin locked and the store holds only key references.
pub struct Store {
    records: Records,
    registration_owner: Arc<()>,
    backup: backup::BackupState,
}

type Profiles = BTreeMap<Id, Profile>;

enum Records {
    V1(LegacyRecords),
    V2(Profiles),
}

impl Default for Store {
    fn default() -> Self {
        Self {
            records: Records::V2(Profiles::new()),
            registration_owner: Arc::new(()),
            backup: backup::BackupState::default(),
        }
    }
}

impl Store {
    /// Check the local slot and snapshot budget before staging a native key.
    /// This does not reserve space. Serialize registration with store updates
    /// and roll back staged material if registration or publication fails.
    pub fn check_profile_capacity(&self, identity: Id) -> Result<(), StoreError> {
        let profiles = self.profiles()?;
        if profiles.contains_key(&identity) {
            return Err(StoreError::DuplicateProfile);
        }
        metadata::reserve(profiles, metadata::MIN_PROFILE_BYTES)
    }

    /// Register an identity and its reference from the platform key inventory.
    pub fn register_profile(&mut self, identity: Id, handle: Id) -> Result<(), StoreError> {
        self.backup.check_registration(identity, handle)?;
        let owner = Arc::clone(&self.registration_owner);
        let profiles = self.profiles_mut()?;
        Self::check_registration(profiles, identity, handle)?;
        let instance = ProfileInstance::new(owner, identity, handle);
        profiles.insert(identity, Profile::locked(instance));
        self.backup.invalidate_restore(identity);
        Ok(())
    }

    fn check_registration(profiles: &Profiles, identity: Id, handle: Id) -> Result<(), StoreError> {
        if profiles.contains_key(&identity) {
            return Err(StoreError::DuplicateProfile);
        }
        if profiles
            .values()
            .any(|profile| profile.instance.handle() == handle)
        {
            return Err(StoreError::DuplicateHandle);
        }
        metadata::reserve(profiles, metadata::MIN_PROFILE_BYTES)
    }

    fn profiles(&self) -> Result<&Profiles, StoreError> {
        let Records::V2(profiles) = &self.records else {
            return Err(StoreError::MigrationRequired);
        };
        Ok(profiles)
    }

    fn profile(&self, identity: Id) -> Result<&Profile, StoreError> {
        let profile = self
            .profiles()?
            .get(&identity)
            .ok_or(StoreError::MissingProfile)?;
        profile.check_available()?;
        Ok(profile)
    }

    fn profiles_mut(&mut self) -> Result<&mut Profiles, StoreError> {
        match &mut self.records {
            Records::V1(_) => Err(StoreError::MigrationRequired),
            Records::V2(profiles) => Ok(profiles),
        }
    }

    fn profile_mut(&mut self, identity: Id) -> Result<&mut Profile, StoreError> {
        let profile = self
            .profiles_mut()?
            .get_mut(&identity)
            .ok_or(StoreError::MissingProfile)?;
        profile.check_available()?;
        Ok(profile)
    }

    /// Capture before presenting consent. Use the previous pin from this review.
    pub fn prepare_peer(
        &self,
        scope: Scope,
        verified: PeerFingerprint,
    ) -> Result<PeerConfirmation, StoreError> {
        let profile = self.profile(scope.identity)?;
        Ok(PeerConfirmation {
            instance: profile.instance.clone(),
            server: scope.server,
            previous: profile.peers.get(&scope.server).cloned(),
            verified,
        })
    }

    /// Reject a replaced profile or an intervening decision, even A -> B -> A.
    pub fn confirm_peer(&mut self, review: PeerConfirmation) -> Result<(), StoreError> {
        let profile = self.profile(review.instance.identity())?;
        let unchanged = match (profile.peers.get(&review.server), review.previous) {
            (None, None) => true,
            (Some(current), Some(previous)) => Arc::ptr_eq(current, &previous),
            _ => false,
        };
        if profile.instance != review.instance || !unchanged {
            return Err(StoreError::TrustConflict);
        }
        if !profile.peers.contains_key(&review.server) {
            metadata::reserve(self.profiles()?, metadata::PIN_BYTES)?;
        }
        let profile = self.profile_mut(review.instance.identity())?;
        profile
            .peers
            .insert(review.server, Arc::new(review.verified));
        Ok(())
    }

    pub fn check_peer(
        &self,
        scope: Scope,
        peer: Option<PeerFingerprint>,
    ) -> Result<(), StoreError> {
        self.profile(scope.identity)?.check_peer(scope.server, peer)
    }

    /// Return the current pin for an explicit trust review.
    pub fn pinned_peer(&self, scope: Scope) -> Result<Option<PeerFingerprint>, StoreError> {
        Ok(self
            .profile(scope.identity)?
            .peers
            .get(&scope.server)
            .map(|pin| **pin))
    }

    /// Explicit local profile unlock. Any failure leaves the profile locked.
    /// This does not authorize a driver or replace its connection checks.
    pub fn unlock_profile(
        &mut self,
        scope: Scope,
        peer: Option<PeerFingerprint>,
        platform: &impl KeyPort,
    ) -> Result<(), StoreError> {
        self.backup.invalidate_export(scope.identity);
        let profile = self.profile_mut(scope.identity)?;
        profile.state = ProfileState::Locked;
        profile.check_peer(scope.server, peer)?;
        profile
            .verify_handle(platform.unlock(scope.server, scope.identity))
            .map_err(StoreError::KeyPort)?;
        profile.state = ProfileState::Unlocked;
        Ok(())
    }

    pub fn lock_profile(&mut self, identity: Id) -> Result<(), StoreError> {
        self.profile_mut(identity)?.state = ProfileState::Locked;
        self.backup.invalidate_export(identity);
        Ok(())
    }

    /// Save a destination within the specified profile and logical server.
    /// Peer trust is checked independently on each connection.
    pub fn put_bookmark(
        &mut self,
        scope: Scope,
        bookmark: Bookmark,
    ) -> Result<Option<Bookmark>, StoreError> {
        let profile = self.profile(scope.identity)?;
        bookmark.address()?;
        let growth = match profile.bookmarks.get(&(scope.server, bookmark.id)) {
            Some(old) => bookmark.endpoint.len().saturating_sub(old.endpoint.len()),
            None => metadata::BOOKMARK_BYTES + bookmark.endpoint.len(),
        };
        metadata::reserve(self.profiles()?, growth)?;
        Ok(self
            .profile_mut(scope.identity)?
            .insert_bookmark(scope.server, bookmark))
    }

    pub fn bookmark(&self, scope: Scope, bookmark: Id) -> Result<Option<&Bookmark>, StoreError> {
        let profile = self.profile(scope.identity)?;
        Ok(profile.bookmarks.get(&(scope.server, bookmark)))
    }

    pub fn remove_bookmark(
        &mut self,
        scope: Scope,
        bookmark: Id,
    ) -> Result<Option<Bookmark>, StoreError> {
        let profile = self.profile_mut(scope.identity)?;
        let old = profile.bookmarks.remove(&(scope.server, bookmark));
        if let Some(row) = &old {
            profile.endpoint_bytes -= row.endpoint.len();
        }
        Ok(old)
    }

    /// Recents start disabled. Disabling them clears the profile's list.
    pub fn set_recents_enabled(&mut self, identity: Id, enabled: bool) -> Result<(), StoreError> {
        let profile = self.profile_mut(identity)?;
        profile.recents_enabled = enabled;
        if !enabled {
            profile.recents.clear();
        }
        Ok(())
    }

    /// Call after session admission with the peer evidence from that connection.
    pub fn record_recent(
        &mut self,
        scope: Scope,
        peer: Option<PeerFingerprint>,
    ) -> Result<(), StoreError> {
        let profile = self.profile(scope.identity)?;
        profile.check_peer(scope.server, peer)?;
        if !matches!(profile.state, ProfileState::Unlocked) {
            return Err(StoreError::ProfileLocked);
        }
        if profile.recents_enabled {
            if profile.recents.len() < RECENTS_LIMIT && !profile.recents.contains(&scope.server) {
                metadata::reserve(self.profiles()?, metadata::ID_BYTES)?;
            }
            let profile = self.profile_mut(scope.identity)?;
            profile.recents.retain(|server| *server != scope.server);
            profile.recents.truncate(RECENTS_LIMIT - 1);
            profile.recents.insert(0, scope.server);
        }
        Ok(())
    }

    /// At most eight logical server IDs, most recent first, for this profile.
    pub fn recents(&self, identity: Id) -> Result<&[Id], StoreError> {
        Ok(&self.profile(identity)?.recents)
    }

    fn connection_profile(
        &self,
        scope: Scope,
        peer: PeerFingerprint,
    ) -> Result<&Profile, StoreError> {
        let profile = self.profile(scope.identity)?;
        profile.check_peer(scope.server, Some(peer))?;
        if !matches!(profile.state, ProfileState::Unlocked) {
            return Err(StoreError::ProfileLocked);
        }
        Ok(profile)
    }

    /// Bind the platform lookup to evidence taken from one verified driver.
    /// Raw pair and candidate lookups cannot consume this capability.
    pub fn connection_keys<'a, P: KeyPort>(
        &'a self,
        peer: VerifiedPeer,
        platform: &'a P,
    ) -> impl KeyPort + 'a {
        let context = peer.context();
        ConnectionKeys {
            profile: self.connection_profile(
                Scope::new(context.server, context.identity),
                peer.fingerprint(),
            ),
            peer,
            platform,
            authentication_used: AtomicBool::new(false),
            admission_used: AtomicBool::new(false),
        }
    }
}

struct ConnectionKeys<'a, P> {
    profile: Result<&'a Profile, StoreError>,
    peer: VerifiedPeer,
    platform: &'a P,
    authentication_used: AtomicBool,
    admission_used: AtomicBool,
}

impl<P: KeyPort> KeyPort for ConnectionKeys<'_, P> {
    fn unlock(&self, _: Id, _: Id) -> Result<Id, Error> {
        Err(Error::Unverified)
    }

    fn verify_peer(&self, token: SetupToken) -> Result<(), Failure> {
        if !self.peer.matches(token) {
            return Err(Failure::Stale);
        }
        self.profile.map(|_| ()).map_err(|error| match error {
            StoreError::ChangedPeer => Failure::TrustChanged,
            _ => Failure::Authentication,
        })
    }

    fn unlock_for_connection(&self, request: &KeyRequest) -> Result<Id, Error> {
        let used = match request.purpose() {
            KeyUse::Authentication => &self.authentication_used,
            KeyUse::Admission => &self.admission_used,
        };
        if !request.matches(&self.peer) || used.swap(true, Ordering::Relaxed) {
            return Err(Error::Stale);
        }
        let profile = self.profile.map_err(|_| Error::KeyUnavailable)?;
        profile.verify_handle(self.platform.unlock_for_attempt(request.context()))
    }
}
