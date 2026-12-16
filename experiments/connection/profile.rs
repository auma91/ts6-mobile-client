//! Operator-approved Windows configuration for one numeric destination.
//! The owner still checks deployment trust, DNS selection and foreground consent.

use crate::direct::{self, Trust};
use sha2::{Digest, Sha256};
use std::{net::SocketAddr, num::NonZeroU32};
use ts6_peer_proof::{validate_authorized_root, validate_server_pin};
use ts6_session::transport::init1::{ClientBuild, ClientPlatform};
use zeroize::Zeroizing;

/// Bound the manifest before reading its payload.
pub const MAX_MANIFEST_BYTES: usize = 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Size,
    Approval,
    Format,
    Platform,
    Endpoint,
    Build,
    Trust,
    Missing(RequiredField),
}

/// A required line omitted from the ordered local configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequiredField {
    Version,
    Revision,
    Signature,
    Pin,
    AuthorizedRoot,
}

pub struct Profile {
    endpoint: SocketAddr,
    identification: Option<(String, [u8; 64])>,
    revision: u32,
    identity_level: u8,
    pin: Vec<u8>,
    authorized_root: [u8; 32],
}

enum ParseMode<'a> {
    Signed,
    Preflight(SocketAddr),
    ClientEk(SocketAddr, Option<&'a str>),
}

impl Profile {
    /// Supply the SHA-256 receipt independently, after the operator has verified
    /// and permitted this exact build, destination and trust configuration.
    /// Never derive the approval from the incoming manifest. Equality binds
    /// the bytes only and cannot verify the issuer or authenticate a peer.
    ///
    /// Ordered ASCII lines, each terminated by one LF including the last.
    /// Binary fields use lowercase hex. Numbers use canonical decimal.
    /// Version 2 uses ts6-profile-v2 and requires a final identity_level
    /// line with one digit 0 through 8. Version 1 requests no work.
    ///
    /// ```text
    /// ts6-profile-v1
    /// endpoint=<IPv4:port or [IPv6]:port>
    /// os=Windows
    /// version=<1-256 printable ASCII bytes, no outer spaces or '='>
    /// revision=<nonzero u32>
    /// signature=<64 bytes>
    /// pin=<canonical TS3 public key DER>
    /// authorized_root=<32 bytes>
    /// ```
    pub fn parse(bytes: &[u8], approved_digest: &[u8; 32]) -> Result<Self, Error> {
        Self::parse_for_host(bytes, approved_digest, std::env::consts::OS)
    }

    /// Use only after the owner's explicit opt-in for one local operation.
    /// Supply the independently nominated destination and a trusted private
    /// launcher configuration in the format documented by [`Self::parse`].
    /// The launcher must supply an authentic, prevalidated Windows build and
    /// obtain the server pin and authorized license root independently of the
    /// peer from trusted configuration.
    ///
    /// Success establishes only structural validity and an exact destination
    /// match. The caller remains responsible for build authenticity, peer trust
    /// and authority to connect.
    pub fn from_local_config(bytes: &[u8], destination: SocketAddr) -> Result<Self, Error> {
        check_size(bytes)?;
        let profile = Self::parse_fields(bytes, std::env::consts::OS, ParseMode::Signed)?;
        if profile.endpoint != destination {
            return Err(Error::Endpoint);
        }
        Ok(profile)
    }

    /// Use only for one explicitly approved disposable proof. The launcher
    /// supplies the exact destination, independently obtained pin and root.
    /// Omit version and signature. An optional revision line must match the
    /// project's compiled revision.
    pub fn from_local_clientek(bytes: &[u8], destination: SocketAddr) -> Result<Self, Error> {
        check_size(bytes)?;
        Self::parse_fields(
            bytes,
            std::env::consts::OS,
            ParseMode::ClientEk(destination, option_env!("TS6_LOCAL_BUILD_EPOCH")),
        )
    }

    /// Check the trusted local configuration and return a redacted error on
    /// failure. After validating the layout, destination and every present field,
    /// report the first omitted build or trust field as [`Error::Missing`].
    pub fn preflight_local_config(bytes: &[u8], destination: SocketAddr) -> Result<(), Error> {
        check_size(bytes)?;
        Self::parse_fields(
            bytes,
            std::env::consts::OS,
            ParseMode::Preflight(destination),
        )
        .map(drop)
    }

    fn parse_for_host(bytes: &[u8], approved_digest: &[u8; 32], host: &str) -> Result<Self, Error> {
        check_size(bytes)?;
        if &Sha256::digest(bytes)[..] != approved_digest {
            return Err(Error::Approval);
        }
        Self::parse_fields(bytes, host, ParseMode::Signed)
    }

    fn parse_fields(bytes: &[u8], host: &str, mode: ParseMode<'_>) -> Result<Self, Error> {
        if !bytes.is_ascii() {
            return Err(Error::Format);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| Error::Format)?;
        let mut lines = text
            .strip_suffix('\n')
            .ok_or(Error::Format)?
            .split('\n')
            .peekable();
        let level_requested = match lines.next() {
            Some("ts6-profile-v1") => false,
            Some("ts6-profile-v2") => true,
            _ => return Err(Error::Format),
        };
        let mut field = |prefix: &str| {
            let value = lines.peek()?.strip_prefix(prefix)?;
            lines.next();
            Some(value)
        };
        let address = field("endpoint=").ok_or(Error::Format)?;
        if field("os=").ok_or(Error::Format)? != "Windows" || host != "windows" {
            return Err(Error::Platform);
        }
        let required = [
            (RequiredField::Version, field("version=")),
            (RequiredField::Revision, field("revision=")),
            (RequiredField::Signature, field("signature=")),
            (RequiredField::Pin, field("pin=")),
            (RequiredField::AuthorizedRoot, field("authorized_root=")),
        ];
        let identity_level = if level_requested {
            match field("identity_level=").ok_or(Error::Format)?.as_bytes() {
                [digit @ b'0'..=b'8'] => digit - b'0',
                _ => return Err(Error::Format),
            }
        } else {
            0
        };
        // Unconsumed lines invalidate the layout even if fields are absent.
        if lines.next().is_some() {
            return Err(Error::Format);
        }
        let missing = required
            .iter()
            .find_map(|&(name, value)| value.is_none().then_some(name));
        if matches!(mode, ParseMode::Signed) && missing.is_some() {
            return Err(Error::Format);
        }

        let parsed: SocketAddr = address.parse().map_err(|_| Error::Endpoint)?;
        // Match Direct's canonical route exactly. Rebuilding also strips IPv6
        // scopes so even an explicit %0 fails the byte-for-byte comparison.
        let endpoint = SocketAddr::new(parsed.ip().to_canonical(), parsed.port());
        if endpoint.port() == 0
            || !direct::valid_answer(endpoint.ip())
            || endpoint.to_string() != address
        {
            return Err(Error::Endpoint);
        }
        let [version, revision, signature, pin, root] = required.map(|(_, value)| value);
        if version.is_some_and(|value| value.trim() != value || value.contains('=')) {
            return Err(Error::Build);
        }
        let revision = revision.map(parse_revision).transpose()?;
        let signature = signature
            .map(|value| hex(value)?.try_into().map_err(|_| Error::Build))
            .transpose()?;
        let pin = pin.map(hex).transpose()?;
        let authorized_root = root
            .map(|value| hex(value)?.try_into().map_err(|_| Error::Trust))
            .transpose()?;
        if let (Some(version), Some(revision), Some(signature)) = (version, revision, &signature) {
            windows_build(version, signature, revision)?;
        } else if version.is_some_and(|value| {
            value.is_empty() || value.len() > 256 || value.chars().any(char::is_control)
        }) || revision == Some(0)
            || signature
                .as_ref()
                .is_some_and(|bytes| bytes.iter().all(|&byte| byte == 0))
        {
            return Err(Error::Build);
        }
        if let Some(pin) = &pin {
            validate_server_pin(pin).map_err(|_| Error::Trust)?;
        }
        if let Some(root) = &authorized_root {
            validate_authorized_root(root).map_err(|_| Error::Trust)?;
        }
        let destination = match mode {
            ParseMode::Signed => None,
            ParseMode::Preflight(destination) | ParseMode::ClientEk(destination, _) => {
                Some(destination)
            }
        };
        if destination.is_some_and(|destination| destination != endpoint) {
            return Err(Error::Endpoint);
        }
        let (revision, identification, pin, authorized_root) =
            if let ParseMode::ClientEk(_, compiled_revision) = mode {
                if version.is_some() || signature.is_some() {
                    return Err(Error::Build);
                }
                let compiled = parse_revision(
                    compiled_revision.ok_or(Error::Missing(RequiredField::Revision))?,
                )?;
                if compiled == 0 || revision.is_some_and(|value| value != compiled) {
                    return Err(Error::Build);
                }
                (
                    compiled,
                    None,
                    pin.ok_or(Error::Missing(RequiredField::Pin))?,
                    authorized_root.ok_or(Error::Missing(RequiredField::AuthorizedRoot))?,
                )
            } else {
                let (Some(version), Some(revision), Some(signature), Some(pin), Some(root)) =
                    (version, revision, signature, pin, authorized_root)
                else {
                    return Err(missing.map_or(Error::Format, Error::Missing));
                };
                (revision, Some((version.to_owned(), signature)), pin, root)
            };
        Ok(Self {
            endpoint,
            identification,
            revision,
            identity_level,
            pin,
            authorized_root,
        })
    }

    pub(crate) fn identity_level(&self) -> u8 {
        self.identity_level
    }

    pub fn endpoint(&self) -> SocketAddr {
        self.endpoint
    }

    pub fn build(&self) -> Result<ClientBuild<'_>, Error> {
        let (version, signature) = self.identification.as_ref().ok_or(Error::Build)?;
        windows_build(version, signature, self.revision)
    }

    pub(crate) fn clientek_revision(&self) -> Option<NonZeroU32> {
        if self.identification.is_some() {
            return None;
        }
        NonZeroU32::new(self.revision)
    }

    pub fn trust(&self) -> Trust<'_> {
        Trust {
            pin: &self.pin,
            authorized_root: &self.authorized_root,
        }
    }
}

fn windows_build<'a>(
    version: &'a str,
    signature: &'a [u8; 64],
    revision: u32,
) -> Result<ClientBuild<'a>, Error> {
    ClientBuild::new(ClientPlatform::Windows, version, signature, revision)
        .map_err(|_| Error::Build)
}

fn parse_revision(value: &str) -> Result<u32, Error> {
    let revision: u32 = value.parse().map_err(|_| Error::Build)?;
    if revision.to_string() != value {
        return Err(Error::Build);
    }
    Ok(revision)
}

fn check_size(bytes: &[u8]) -> Result<(), Error> {
    if !(1..=MAX_MANIFEST_BYTES).contains(&bytes.len()) {
        return Err(Error::Size);
    }
    Ok(())
}

fn hex(value: &str) -> Result<Vec<u8>, Error> {
    fn digit(byte: u8) -> Result<u8, Error> {
        match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            _ => Err(Error::Format),
        }
    }

    let (pairs, remainder) = value.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(Error::Format);
    }
    pairs
        .iter()
        .map(|&[hi, lo]| Ok(digit(hi)? << 4 | digit(lo)?))
        .collect()
}

/// One fresh opening nonce. Abort the attempt if OS entropy is unavailable.
pub fn os_nonce() -> Option<[u8; 4]> {
    let mut nonce = Zeroizing::new([0; 4]);
    getrandom::getrandom(&mut nonce[..]).ok()?;
    Some(*nonce)
}

#[cfg(test)]
mod tests;
