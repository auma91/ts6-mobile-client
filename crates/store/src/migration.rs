use super::{Bookmark, Id, PeerFingerprint, Records, Scope, Store, StoreError};

/// In-memory input for exercising the flat V1 record layout.
/// Profile rows contain a local identity ID and its platform key handle.
#[derive(Default)]
pub struct LegacyRecords {
    pub profiles: Vec<(Id, Id)>,
    pub peers: Vec<(Scope, PeerFingerprint)>,
    pub bookmarks: Vec<(Scope, Bookmark)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaVersion {
    V1,
    V2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrationError {
    InvalidRecords(StoreError),
    CommitAborted,
}

impl Store {
    /// Hold legacy rows until migration succeeds. Normal store operations
    /// require the current schema.
    pub fn from_v1(records: LegacyRecords) -> Self {
        Self {
            records: Records::V1(records),
            ..Self::default()
        }
    }

    /// Recover the original V1 input for explicit repair after a failed
    /// migration. Keep the original protected until migration commits. A
    /// current store is returned intact and never downgraded.
    pub fn into_legacy_records(self) -> Result<LegacyRecords, Box<Self>> {
        match self.records {
            Records::V1(rows) => Ok(rows),
            Records::V2(_) => Err(Box::new(self)),
        }
    }

    pub fn schema_version(&self) -> SchemaVersion {
        match self.records {
            Records::V1(_) => SchemaVersion::V1,
            Records::V2(_) => SchemaVersion::V2,
        }
    }

    /// Stage and validate all rows before replacing the in-memory state.
    /// `allow_commit` models interruption at the commit boundary. Returning
    /// false leaves the original V1 rows available for a retry.
    pub fn migrate(&mut self, allow_commit: impl FnOnce() -> bool) -> Result<(), MigrationError> {
        let Records::V1(legacy) = &self.records else {
            return Ok(());
        };
        let candidate = legacy.stage().map_err(MigrationError::InvalidRecords)?;
        if !allow_commit() {
            return Err(MigrationError::CommitAborted);
        }
        *self = candidate;
        Ok(())
    }
}

impl LegacyRecords {
    fn stage(&self) -> Result<Store, StoreError> {
        let mut candidate = Store::default();
        for &(identity, handle) in &self.profiles {
            candidate.register_profile(identity, handle)?;
        }
        for &(scope, fingerprint) in &self.peers {
            let review = candidate.prepare_peer(scope, fingerprint)?;
            if review.previous().is_some() {
                return Err(StoreError::TrustConflict);
            }
            candidate.confirm_peer(review)?;
        }
        for (scope, bookmark) in &self.bookmarks {
            // Preserve V1 text for repair. Migration neither opens a connection
            // nor authorizes an endpoint. Bookmark::address checks it on use.
            super::metadata::reserve(
                candidate.profiles()?,
                super::metadata::BOOKMARK_BYTES + bookmark.endpoint.len(),
            )?;
            let profile = candidate.profile_mut(scope.identity)?;
            let row = Bookmark::new(bookmark.id, bookmark.endpoint.clone());
            if profile.insert_bookmark(scope.server, row).is_some() {
                return Err(StoreError::DuplicateBookmark);
            }
        }
        Ok(candidate)
    }
}
