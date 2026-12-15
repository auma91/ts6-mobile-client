//! In-memory identity references and peer trust for the portable session.
//!
//! Authenticate the peer through the protocol adapter for each connection
//! attempt. Use [`Store::connection_keys`] with that attempt's context and
//! verified peer when handing the synchronized connection to the session.
//! Message content stays in the session. This store keeps metadata in process memory.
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
//! use ts6_session::control::{Context, Control, ReadyError};
//! use ts6_session::ports::{AudioSource, Clock, Transport};
//! use ts6_session::ChannelId;
//! use ts6_store::{KeyPort, PeerFingerprint, Store};
//!
//! fn ready<T: Transport, A: AudioSource, C: Clock>(
//!     context: Context,
//!     channel: ChannelId,
//!     store: &Store,
//!     verified_peer: Option<PeerFingerprint>,
//!     keys: &impl KeyPort,
//!     (transport, audio, clock): (T, A, C),
//! ) -> Result<Control<T, A, C>, ReadyError<T>> {
//!     let keys = store.connection_keys(context, verified_peer, keys);
//!     // On rejection the caller retains the transport to drain any pending quit.
//!     Control::ready(context, channel, &keys, transport, audio, clock)
//! }
//! ```

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::num::NonZeroU64 as Id;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use ts6_session::control::{Context, Error};

mod backup;
mod deletion;
mod migration;

pub use backup::{
    BackupError, BackupPort, BackupPortError, BackupReference, BackupTarget, VerifiedBackup,
};
pub use deletion::{
    DeletionConfirmation, ProfileDestructionPort, ProfileInstance, SessionRetirementPort,
};
pub use migration::{LegacyRecords, MigrationError, SchemaVersion};
pub use ts6_session::ports::KeyPort;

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

/// An opaque fingerprint from a peer whose key the protocol adapter verified.
/// The store compares fingerprints. The adapter verifies proof of possession.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PeerFingerprint([u8; 32]);

impl PeerFingerprint {
    pub fn new(verified_fingerprint: [u8; 32]) -> Self {
        Self(verified_fingerprint)
    }
}

/// Reason codes contain no identity references or peer data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreError {
    MigrationRequired,
    MissingProfile,
    DuplicateProfile,
    DuplicateHandle,
    DuplicateBookmark,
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

/// A saved destination. Callers supply a credential-free endpoint.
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

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

struct Profile {
    instance: ProfileInstance,
    state: ProfileState,
    peers: BTreeMap<Id, PeerFingerprint>,
    bookmarks: BTreeMap<(Id, Id), Bookmark>,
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
            recents_enabled: false,
            recents: Vec::new(),
        }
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
            (Some(pinned), Some(observed)) if *pinned == observed => Ok(()),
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
        Ok(())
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

    /// Record an explicit trust decision. Use `None` as the expectation for a
    /// new pin, or the previously reviewed fingerprint to replace a pin.
    pub fn confirm_peer(
        &mut self,
        scope: Scope,
        expected: Option<PeerFingerprint>,
        verified: PeerFingerprint,
    ) -> Result<(), StoreError> {
        let peers = &mut self.profile_mut(scope.identity)?.peers;
        if peers.get(&scope.server).copied() != expected {
            return Err(StoreError::TrustConflict);
        }
        peers.insert(scope.server, verified);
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
            .copied())
    }

    /// Explicitly unlock a profile. Any failure leaves the profile locked.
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
        let profile = self.profile_mut(scope.identity)?;
        Ok(profile
            .bookmarks
            .insert((scope.server, bookmark.id), bookmark))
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
        Ok(profile.bookmarks.remove(&(scope.server, bookmark)))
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
        let profile = self.profile_mut(scope.identity)?;
        profile.check_peer(scope.server, peer)?;
        if !matches!(profile.state, ProfileState::Unlocked) {
            return Err(StoreError::ProfileLocked);
        }
        if profile.recents_enabled {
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

    /// Bind key access to a setup candidate and its authenticated peer.
    /// Issued snapshot contexts cannot authorize a new attempt.
    /// Supply the fingerprint verified on that attempt, or `None` if peer
    /// evidence is unavailable. Use [`KeyPort::unlock_for_attempt`] with the
    /// matching context. The first matching call consumes the capability even
    /// if unlocking fails. Each new attempt requires fresh peer evidence.
    pub fn connection_keys<'a, P: KeyPort>(
        &'a self,
        context: Context,
        peer: Option<PeerFingerprint>,
        platform: &'a P,
    ) -> impl KeyPort + 'a {
        ConnectionKeys {
            store: self,
            context,
            peer,
            platform,
            used: AtomicBool::new(false),
        }
    }
}

struct ConnectionKeys<'a, P> {
    store: &'a Store,
    context: Context,
    peer: Option<PeerFingerprint>,
    platform: &'a P,
    used: AtomicBool,
}

impl<P: KeyPort> KeyPort for ConnectionKeys<'_, P> {
    fn unlock(&self, _: Id, _: Id) -> Result<Id, Error> {
        Err(Error::Unverified)
    }

    fn unlock_for_attempt(&self, context: Context) -> Result<Id, Error> {
        if (context.server, context.identity) != (self.context.server, self.context.identity) {
            return Err(Error::WrongTarget);
        }
        if context != self.context
            || context != Context::new(context.server, context.identity, context.epoch)
            || self.used.swap(true, Ordering::Relaxed)
        {
            return Err(Error::Stale);
        }
        let profile = self
            .store
            .profile(context.identity)
            .map_err(|_| Error::KeyUnavailable)?;
        profile
            .check_peer(context.server, self.peer)
            .map_err(|_| Error::Unverified)?;
        if !matches!(profile.state, ProfileState::Unlocked) {
            return Err(Error::KeyUnavailable);
        }
        profile.verify_handle(self.platform.unlock_for_attempt(context))
    }
}
