//! In-memory identity references and peer trust for the portable session.
//!
//! Verify the peer through the protocol adapter and use [`Store::connection_keys`]
//! before authenticating. Supply the same scoped key port when handing that
//! synchronized connection to the session. Obtain fresh evidence for each attempt.
//! Message content stays in the session. This store keeps metadata in process memory.
//!
//! ```
//! use ts6_session::control::{Context, Control, Error};
//! use ts6_session::ports::{AudioSource, Clock, Transport};
//! use ts6_session::ChannelId;
//! use ts6_store::{KeyPort, PeerFingerprint, Scope, Store};
//!
//! fn ready<T: Transport, A: AudioSource, C: Clock>(
//!     context: Context,
//!     channel: ChannelId,
//!     store: &Store,
//!     verified_peer: Option<PeerFingerprint>,
//!     keys: &impl KeyPort,
//!     (transport, audio, clock): (T, A, C),
//! ) -> Result<Control<T, A, C>, Error> {
//!     let scope = Scope::new(context.server, context.identity);
//!     let keys = store.connection_keys(scope, verified_peer, keys);
//!     Control::ready(context, channel, &keys, transport, audio, clock)
//! }
//! ```

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::num::NonZeroU64 as Id;
use ts6_session::control::Error;

mod migration;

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
    handle: Id,
    unlocked: bool,
    peers: BTreeMap<Id, PeerFingerprint>,
    bookmarks: BTreeMap<(Id, Id), Bookmark>,
    recents_enabled: bool,
    recents: Vec<Id>,
}

impl Profile {
    fn check_peer(&self, server: Id, peer: Option<PeerFingerprint>) -> Result<(), StoreError> {
        match (self.peers.get(&server), peer) {
            (Some(pinned), Some(observed)) if *pinned == observed => Ok(()),
            (Some(_), Some(_)) => Err(StoreError::ChangedPeer),
            _ => Err(StoreError::UntrustedPeer),
        }
    }

    fn verify_handle(&self, scope: Scope, platform: &impl KeyPort) -> Result<Id, Error> {
        let resolved = platform.unlock(scope.server, scope.identity)?;
        if resolved != self.handle {
            return Err(Error::KeyUnavailable);
        }
        Ok(resolved)
    }
}

/// Process-local state. Profiles begin locked and the store holds only key references.
pub struct Store {
    records: Records,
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
        }
    }
}

impl Store {
    /// Register an identity and its reference from the platform key inventory.
    pub fn register_profile(&mut self, identity: Id, handle: Id) -> Result<(), StoreError> {
        let profiles = self.profiles_mut()?;
        if profiles.contains_key(&identity) {
            return Err(StoreError::DuplicateProfile);
        }
        if profiles.values().any(|profile| profile.handle == handle) {
            return Err(StoreError::DuplicateHandle);
        }
        profiles.insert(
            identity,
            Profile {
                handle,
                unlocked: false,
                peers: BTreeMap::new(),
                bookmarks: BTreeMap::new(),
                recents_enabled: false,
                recents: Vec::new(),
            },
        );
        Ok(())
    }

    fn profile(&self, identity: Id) -> Result<&Profile, StoreError> {
        let Records::V2(profiles) = &self.records else {
            return Err(StoreError::MigrationRequired);
        };
        profiles.get(&identity).ok_or(StoreError::MissingProfile)
    }

    fn profiles_mut(&mut self) -> Result<&mut Profiles, StoreError> {
        match &mut self.records {
            Records::V1(_) => Err(StoreError::MigrationRequired),
            Records::V2(profiles) => Ok(profiles),
        }
    }

    fn profile_mut(&mut self, identity: Id) -> Result<&mut Profile, StoreError> {
        self.profiles_mut()?
            .get_mut(&identity)
            .ok_or(StoreError::MissingProfile)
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
        let profile = self.profile_mut(scope.identity)?;
        profile.unlocked = false;
        profile.check_peer(scope.server, peer)?;
        profile
            .verify_handle(scope, platform)
            .map_err(StoreError::KeyPort)?;
        profile.unlocked = true;
        Ok(())
    }

    pub fn lock_profile(&mut self, identity: Id) -> Result<(), StoreError> {
        self.profile_mut(identity)?.unlocked = false;
        Ok(())
    }

    /// Remove local profile state. Platform key destruction and closing active
    /// transport are the platform and session owners' responsibility.
    pub fn delete_profile(&mut self, identity: Id) -> Result<(), StoreError> {
        self.profiles_mut()?
            .remove(&identity)
            .ok_or(StoreError::MissingProfile)?;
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
        if !profile.unlocked {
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

    /// Scope key access to one attempt's verified peer and local identity.
    /// The platform port resolves the handle for the supplied pair. The store
    /// releases it only after it matches the registered identity reference.
    pub fn connection_keys<'a, P: KeyPort>(
        &'a self,
        scope: Scope,
        peer: Option<PeerFingerprint>,
        platform: &'a P,
    ) -> impl KeyPort + 'a {
        ConnectionKeys {
            store: self,
            scope,
            peer,
            platform,
        }
    }
}

struct ConnectionKeys<'a, P> {
    store: &'a Store,
    scope: Scope,
    peer: Option<PeerFingerprint>,
    platform: &'a P,
}

impl<P: KeyPort> KeyPort for ConnectionKeys<'_, P> {
    fn unlock(&self, server: Id, identity: Id) -> Result<Id, Error> {
        if Scope::new(server, identity) != self.scope {
            return Err(Error::WrongTarget);
        }
        let profile = self
            .store
            .profile(identity)
            .map_err(|_| Error::KeyUnavailable)?;
        profile
            .check_peer(server, self.peer)
            .map_err(|_| Error::Unverified)?;
        if !profile.unlocked {
            return Err(Error::KeyUnavailable);
        }
        profile.verify_handle(self.scope, self.platform)
    }
}
