//! Operator-approved Windows configuration for one numeric destination.
//! The owner still checks deployment trust, DNS selection and foreground consent.

use crate::direct::{self, Trust};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use ts6_peer_proof::validate_trust_inputs;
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
}

pub struct Profile {
    endpoint: SocketAddr,
    version: String,
    revision: u32,
    identity_level: u8,
    signature: [u8; 64],
    pin: Vec<u8>,
    authorized_root: [u8; 32],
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
        let profile = Self::parse_fields(bytes, std::env::consts::OS)?;
        if profile.endpoint != destination {
            return Err(Error::Endpoint);
        }
        Ok(profile)
    }

    fn parse_for_host(bytes: &[u8], approved_digest: &[u8; 32], host: &str) -> Result<Self, Error> {
        check_size(bytes)?;
        if &Sha256::digest(bytes)[..] != approved_digest {
            return Err(Error::Approval);
        }
        Self::parse_fields(bytes, host)
    }

    fn parse_fields(bytes: &[u8], host: &str) -> Result<Self, Error> {
        if !bytes.is_ascii() {
            return Err(Error::Format);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| Error::Format)?;
        let mut lines = text.strip_suffix('\n').ok_or(Error::Format)?.split('\n');
        let level_requested = match lines.next() {
            Some("ts6-profile-v1") => false,
            Some("ts6-profile-v2") => true,
            _ => return Err(Error::Format),
        };
        let mut field = |prefix: &str| {
            lines
                .next()
                .and_then(|line| line.strip_prefix(prefix))
                .ok_or(Error::Format)
        };
        let address = field("endpoint=")?;
        if field("os=")? != "Windows" || host != "windows" {
            return Err(Error::Platform);
        }
        let version = field("version=")?;
        let revision = field("revision=")?;
        let signature = field("signature=")?;
        let pin = field("pin=")?;
        let root = field("authorized_root=")?;
        let identity_level = if level_requested {
            match field("identity_level=")?.as_bytes() {
                [digit @ b'0'..=b'8'] => digit - b'0',
                _ => return Err(Error::Format),
            }
        } else {
            0
        };
        if lines.next().is_some() {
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
        if version.trim() != version || version.contains('=') {
            return Err(Error::Build);
        }
        let number: u32 = revision.parse().map_err(|_| Error::Build)?;
        if number.to_string() != revision {
            return Err(Error::Build);
        }

        let profile = Self {
            endpoint,
            version: version.to_owned(),
            revision: number,
            identity_level,
            signature: hex(signature)?.try_into().map_err(|_| Error::Build)?,
            pin: hex(pin)?,
            authorized_root: hex(root)?.try_into().map_err(|_| Error::Trust)?,
        };
        profile.build()?;
        validate_trust_inputs(&profile.pin, &profile.authorized_root).map_err(|_| Error::Trust)?;
        Ok(profile)
    }

    pub(crate) fn identity_level(&self) -> u8 {
        self.identity_level
    }

    pub fn endpoint(&self) -> SocketAddr {
        self.endpoint
    }

    pub fn build(&self) -> Result<ClientBuild<'_>, Error> {
        ClientBuild::new(
            ClientPlatform::Windows,
            &self.version,
            &self.signature,
            self.revision,
        )
        .map_err(|_| Error::Build)
    }

    pub fn trust(&self) -> Trust<'_> {
        Trust {
            pin: &self.pin,
            authorized_root: &self.authorized_root,
        }
    }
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
