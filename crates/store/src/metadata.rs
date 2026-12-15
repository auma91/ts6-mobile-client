//! Private, local metadata only. No identity material, unlock state, session
//! identifiers, grants, pending operations or message bodies cross this boundary.
//!
//! Layout v1 uses big-endian nonzero u64 IDs and u32 counts. Each profile
//! groups pins, bookmarks and opt-in recents under one identity and handle.
//! All lengths are checked against the enclosing snapshot before copying.

use super::{
    backup::BackupState, Bookmark, Id, PeerFingerprint, Profile, ProfileInstance, Store,
    RECENTS_LIMIT,
};
use std::collections::BTreeSet;
use std::sync::Arc;

/// Limit registrations independently of bookmark, pin and recent edits.
/// Recovery may have to replay native registrations against older details.
pub const MAX_PROFILES: usize = 4096;
const DETAIL_BYTES: usize = 1024 * 1024;
/// The native owner must bound input before decryption. Allow one MiB for
/// details plus the version, generation, count and fixed registration rows.
pub const MAX_METADATA_BYTES: usize =
    FORMAT.len() + ID_BYTES + 4 + MAX_PROFILES * MIN_PROFILE_BYTES + DETAIL_BYTES;
const FORMAT: &[u8; 5] = b"TS6M\x01";
// Two IDs, three counts and the recents flag, even in an empty profile.
const MIN_PROFILE_BYTES: usize = 29;
pub(super) const ID_BYTES: usize = 8;
pub(super) const PIN_BYTES: usize = ID_BYTES + 32;
pub(super) const BOOKMARK_BYTES: usize = 2 * ID_BYTES + 4;

pub(super) fn reserve_profile(
    profiles: &super::Profiles,
) -> std::result::Result<(), super::StoreError> {
    if profiles.len() >= MAX_PROFILES {
        return Err(super::StoreError::MetadataFull);
    }
    Ok(())
}

// Check before mutation or native publication, including backup restore.
// Aggregate endpoint lengths so saving a bookmark never scans every address.
pub(super) fn reserve(
    profiles: &super::Profiles,
    growth: usize,
) -> std::result::Result<(), super::StoreError> {
    let used = profiles.values().fold(0, |total, p| {
        total
            + PIN_BYTES * p.peers.len()
            + BOOKMARK_BYTES * p.bookmarks.len()
            + p.endpoint_bytes
            + ID_BYTES * p.recents.len()
    });
    if used.saturating_add(growth) > DETAIL_BYTES {
        return Err(super::StoreError::MetadataFull);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetadataError {
    Busy,
    Commit,
    Format,
    Inventory,
    Stale,
    TooLarge,
}

type Result<T> = std::result::Result<T, MetadataError>;

fn validate_inventory(rows: &[(Id, Id)]) -> Result<()> {
    let mut identities = BTreeSet::new();
    let mut handles = BTreeSet::new();
    for &(identity, handle) in rows {
        if !identities.insert(identity) || !handles.insert(handle) {
            return Err(MetadataError::Inventory);
        }
    }
    Ok(())
}

#[derive(Default)]
struct Writer(Vec<u8>);

impl Writer {
    fn put(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.len() > MAX_METADATA_BYTES - self.0.len() {
            return Err(MetadataError::TooLarge);
        }
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    fn id(&mut self, value: Id) -> Result<()> {
        self.put(&value.get().to_be_bytes())
    }

    fn count(&mut self, value: usize) -> Result<()> {
        let count = u32::try_from(value).map_err(|_| MetadataError::TooLarge)?;
        self.put(&count.to_be_bytes())
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (bytes, remaining) = self.0.split_at_checked(n).ok_or(MetadataError::Format)?;
        self.0 = remaining;
        Ok(bytes)
    }

    fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| MetadataError::Format)
    }

    fn id(&mut self) -> Result<Id> {
        Id::new(u64::from_be_bytes(self.fixed()?)).ok_or(MetadataError::Format)
    }

    fn count(&mut self) -> Result<usize> {
        Ok(u32::from_be_bytes(self.fixed()?) as usize)
    }
}

impl Store {
    /// Hand a complete plaintext snapshot to a trusted native storage owner.
    /// The host must authenticate and encrypt it, bind it to the local key
    /// inventory and a fresh generation, and commit atomically. Return true
    /// only on durable success. On failure keep the last committed generation.
    /// Never reuse generations, including after deletion or handle replacement.
    /// Quiesce backup, migration and deletion first. The host must journal
    /// pending operations separately and complete recovery before reopening.
    pub fn checkpoint(&self, generation: Id, commit: impl FnOnce(&[u8]) -> bool) -> Result<()> {
        let profiles = self.profiles().map_err(|_| MetadataError::Busy)?;
        if !matches!(self.backup, BackupState::Idle) {
            return Err(MetadataError::Busy);
        }
        let mut out = Writer::default();
        out.put(FORMAT)?;
        out.id(generation)?;
        out.count(profiles.len())?;
        for (&identity, p) in profiles {
            p.check_available().map_err(|_| MetadataError::Busy)?;
            out.id(identity)?;
            out.id(p.instance.handle())?;
            out.count(p.peers.len())?;
            for (&server, pin) in &p.peers {
                out.id(server)?;
                out.put(pin.as_bytes())?;
            }
            out.count(p.bookmarks.len())?;
            for (&(server, key), row) in &p.bookmarks {
                out.id(server)?;
                out.id(key)?;
                out.count(row.endpoint.len())?;
                out.put(row.endpoint.as_bytes())?;
            }
            out.put(&[u8::from(p.recents_enabled)])?;
            out.count(p.recents.len())?;
            for &server in &p.recents {
                out.id(server)?;
            }
        }
        commit(&out.0).then_some(()).ok_or(MetadataError::Commit)
    }

    /// Rebuild a fresh locked store from authenticated local plaintext only.
    /// Obtain the current generation and complete identity/handle inventory
    /// independently from protected platform state. The host must reject
    /// rollback and key rebinding. Matching numbers cannot establish provenance.
    /// Never use this for backup import or an untrusted file.
    pub fn reopen(bytes: &[u8], generation: Id, inventory: &[(Id, Id)]) -> Result<Self> {
        if bytes.len() > MAX_METADATA_BYTES {
            return Err(MetadataError::TooLarge);
        }
        let mut input = Reader(bytes);
        if input.take(FORMAT.len())? != FORMAT {
            return Err(MetadataError::Format);
        }
        if input.id()? != generation {
            return Err(MetadataError::Stale);
        }
        let count = input.count()?;
        if count > input.0.len() / MIN_PROFILE_BYTES {
            return Err(MetadataError::Format);
        }
        if count > MAX_PROFILES || input.0.len() - count * MIN_PROFILE_BYTES > DETAIL_BYTES {
            return Err(MetadataError::TooLarge);
        }
        if count != inventory.len() {
            return Err(MetadataError::Inventory);
        }
        validate_inventory(inventory)?;
        let mut expected: BTreeSet<_> = inventory.iter().copied().collect();
        let mut store = Store::default();
        for _ in 0..count {
            let identity = input.id()?;
            let handle = input.id()?;
            if !expected.remove(&(identity, handle)) {
                return Err(MetadataError::Inventory);
            }
            // The inventory already established unique identities and handles.
            let instance =
                ProfileInstance::new(Arc::clone(&store.registration_owner), identity, handle);
            let mut profile = Profile::locked(instance);
            for _ in 0..input.count()? {
                let server = input.id()?;
                let pin = PeerFingerprint::new(input.fixed()?);
                if profile.peers.insert(server, Arc::new(pin)).is_some() {
                    return Err(MetadataError::Format);
                }
            }
            for _ in 0..input.count()? {
                let server = input.id()?;
                let key = input.id()?;
                let length = input.count()?;
                let text =
                    std::str::from_utf8(input.take(length)?).map_err(|_| MetadataError::Format)?;
                // Preserve legacy text for repair. Opening still requires Bookmark::address.
                let row = Bookmark::new(key, text.to_owned());
                if profile.insert_bookmark(server, row).is_some() {
                    return Err(MetadataError::Format);
                }
            }
            profile.recents_enabled = match input.fixed()? {
                [0] => false,
                [1] => true,
                _ => return Err(MetadataError::Format),
            };
            let n = input.count()?;
            if n > RECENTS_LIMIT || (!profile.recents_enabled && n != 0) {
                return Err(MetadataError::Format);
            }
            for _ in 0..n {
                let server = input.id()?;
                if !profile.peers.contains_key(&server) || profile.recents.contains(&server) {
                    return Err(MetadataError::Format);
                }
                profile.recents.push(server);
            }
            store
                .profiles_mut()
                .map_err(|_| MetadataError::Inventory)?
                .insert(identity, profile);
        }
        if !input.0.is_empty() {
            return Err(MetadataError::Format);
        }
        Ok(store)
    }

    /// Recover after native inventory changes committed but checkpoint failed.
    /// All inputs require the same protection as [Self::reopen]. The native
    /// journal must supply the exact net removals from the committed generation
    /// and additions to the current inventory. Include a reused pair in both
    /// lists when its registration changed. Never infer these lists from an
    /// inventory mismatch. Resolve incomplete destruction or restore first.
    /// Retain the journal until a fresh checkpoint commits successfully.
    pub fn recover_inventory(
        bytes: &[u8],
        generation: Id,
        current: &[(Id, Id)],
        removed: &[(Id, Id)],
        added: &[(Id, Id)],
    ) -> Result<Self> {
        if bytes.len() > MAX_METADATA_BYTES {
            return Err(MetadataError::TooLarge);
        }
        if current.len() > MAX_PROFILES || removed.len() > MAX_PROFILES {
            return Err(MetadataError::TooLarge);
        }
        if removed.len() > bytes.len() / MIN_PROFILE_BYTES || added.len() > current.len() {
            return Err(MetadataError::Inventory);
        }
        validate_inventory(current)?;
        let mut previous: BTreeSet<_> = current.iter().copied().collect();
        for pair in added {
            if !previous.remove(pair) {
                return Err(MetadataError::Inventory);
            }
        }
        for &pair in removed {
            if !previous.insert(pair) {
                return Err(MetadataError::Inventory);
            }
        }
        let previous: Vec<_> = previous.into_iter().collect();
        let mut store = Self::reopen(bytes, generation, &previous)?;
        let owner = Arc::clone(&store.registration_owner);
        let profiles = store.profiles_mut().map_err(|_| MetadataError::Inventory)?;
        for (identity, _) in removed {
            profiles.remove(identity);
        }
        for &(identity, handle) in added {
            let instance = ProfileInstance::new(Arc::clone(&owner), identity, handle);
            profiles.insert(identity, Profile::locked(instance));
        }
        Ok(store)
    }
}
