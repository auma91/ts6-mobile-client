//! Private, local metadata only. No identity material, unlock state, session
//! identifiers, grants, pending operations or message bodies cross this boundary.
//!
//! Layout v1 uses big-endian nonzero u64 IDs and u32 counts. Each profile
//! groups pins, bookmarks and opt-in recents under one identity and handle.
//! All lengths are checked against the enclosing snapshot before copying.

use super::{backup::BackupState, Bookmark, Id, PeerFingerprint, Store, RECENTS_LIMIT};
use std::collections::BTreeSet;
use std::sync::Arc;

/// Bounds for the local handoff. The platform must bound input before decryption.
pub const MAX_METADATA_BYTES: usize = 1024 * 1024;
const MAX_PROFILES: usize = 256;
const FORMAT: &[u8; 5] = b"TS6M\x01";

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
        if profiles.len() > MAX_PROFILES {
            return Err(MetadataError::TooLarge);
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
        if count > MAX_PROFILES {
            return Err(MetadataError::TooLarge);
        }
        if count != inventory.len() {
            return Err(MetadataError::Inventory);
        }
        let mut expected: BTreeSet<_> = inventory.iter().copied().collect();
        let mut store = Store::default();
        for _ in 0..count {
            let identity = input.id()?;
            let handle = input.id()?;
            if !expected.remove(&(identity, handle)) {
                return Err(MetadataError::Inventory);
            }
            store
                .register_profile(identity, handle)
                .map_err(|_| MetadataError::Inventory)?;
            let profile = store
                .profile_mut(identity)
                .map_err(|_| MetadataError::Inventory)?;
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
                if profile.bookmarks.insert((server, key), row).is_some() {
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
        }
        if !input.0.is_empty() {
            return Err(MetadataError::Format);
        }
        Ok(store)
    }
}
