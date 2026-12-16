//! Offline Init1 inputs, replayable license signatures and local key agreement.
//! None authenticates a peer. See README.md for scope and sources.

#![forbid(unsafe_code)]

use p256::ecdsa::{signature::Verifier, Signature, VerifyingKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{EncodedPoint, FieldBytes, SecretKey};
use ts6_session::transport::{
    init1::{DisposableProvider, DisposablePublic},
    Failure,
};
use zeroize::Zeroizing;

mod exchange;
mod handshake;
mod license;
pub use exchange::{derive_exchange, ExchangeInputs, SessionMaterial};
pub use handshake::{
    derive_candidate, ActiveSetup, CandidateSession, DisposableClientEk, IdentityLevelWork,
    Ts6Self, UdpClientEk,
};

/// Stateless. No identity input, cached secret or fallback entropy source.
pub struct OsDisposable;

impl DisposableProvider for OsDisposable {
    fn fresh(&mut self) -> Option<DisposablePublic> {
        let (point, alpha) = draw_public(|out| getrandom::getrandom(out).ok())?;
        Some(DisposablePublic::new(
            (*point.x()?).into(),
            (*point.y()?).into(),
            alpha,
        ))
    }
}

const MAX_DRAWS: usize = 8;

fn draw_public(mut fill: impl FnMut(&mut [u8]) -> Option<()>) -> Option<(EncodedPoint, [u8; 10])> {
    for _ in 0..MAX_DRAWS {
        let public = {
            let mut candidate = Zeroizing::new(FieldBytes::default());
            fill(&mut candidate[..])?;
            // Reject zero and out-of-range integers without reducing modulo n.
            let Ok(secret) = SecretKey::from_bytes(&candidate) else {
                continue;
            };
            secret.public_key()
        };
        let mut alpha = [0; 10];
        fill(&mut alpha)?;
        return Some((public.to_encoded_point(false), alpha));
    }
    None
}

/// Decoded fields only. Missing modern fields must be rejected or left empty.
pub enum ServerReply<'a> {
    Legacy,
    InitIvExpand2 {
        omega: &'a [u8],
        license: &'a [u8],
        proof: &'a [u8],
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Init1(Failure),
    Legacy,
    InvalidKey,
    MissingPin,
    PinMismatch,
    InvalidLicenseLength,
    InvalidSignature,
    InvalidLicense,
    InvalidWindow,
    InvalidPoint,
    SetupExpiredOrChanged,
    EntropyUnavailable,
}

/// Local work limit on decoded bytes. No license semantics are inferred.
pub const MAX_LICENSE_BYTES: usize = 4096;

/// Validate the encodings of independently configured public inputs before
/// opening. This proves neither the source of a pin nor current key possession.
/// Agreement must still verify the reply against these same inputs.
pub fn validate_trust_inputs(pin: &[u8], authorized_root: &[u8; 32]) -> Result<(), Error> {
    validate_server_pin(pin)?;
    validate_authorized_root(authorized_root)
}

/// Validate the encoding and point of an independently configured TS3 pin.
pub fn validate_server_pin(pin: &[u8]) -> Result<(), Error> {
    parse_omega(pin).map(drop).ok_or(Error::InvalidKey)
}

/// Validate the encoding and point of an independently configured license root.
pub fn validate_authorized_root(authorized_root: &[u8; 32]) -> Result<(), Error> {
    license::decode(authorized_root).map(drop)
}

/// Structural diagnostic only. Check the encoded fields and time windows
/// before operator trust inputs exist. This never verifies a signature,
/// authenticates a peer, or authorizes a subsequent exchange.
pub fn inspect_untrusted_encoding(
    omega: &[u8],
    proof: &[u8],
    license: &[u8],
    now: u64,
) -> Result<(), Error> {
    parse_omega(omega).ok_or(Error::InvalidKey)?;
    if !(8..=72).contains(&proof.len()) {
        return Err(Error::InvalidSignature);
    }
    canonical_signature(proof)?;
    license::inspect_encoding(license, now)
}

/// Require a canonical TS3 key supplied independently of the reply. Success
/// covers only the license bytes. Anyone can replay them with a different beta.
pub fn check_license_signature(pin: Option<&[u8]>, reply: ServerReply<'_>) -> Result<(), Error> {
    let ServerReply::InitIvExpand2 {
        omega,
        license,
        proof,
    } = reply
    else {
        return Err(Error::Legacy);
    };
    let pin = pin.ok_or(Error::MissingPin)?;
    if !(1..=MAX_LICENSE_BYTES).contains(&license.len()) {
        return Err(Error::InvalidLicenseLength);
    }
    if !(8..=72).contains(&proof.len()) {
        return Err(Error::InvalidSignature);
    }
    // Parse once. Exact equality extends all canonicality checks to the pin.
    let key = parse_omega(omega).ok_or(Error::InvalidKey)?;
    if omega != pin {
        return Err(Error::PinMismatch);
    }
    let signature = canonical_signature(proof)?;
    // P-256's message verifier applies SHA-256 once.
    key.verify(license, &signature)
        .map_err(|_| Error::InvalidSignature)
}

fn canonical_signature(proof: &[u8]) -> Result<Signature, Error> {
    let signature = Signature::from_der(proof).map_err(|_| Error::InvalidSignature)?;
    if signature.to_der().as_bytes() != proof {
        return Err(Error::InvalidSignature);
    }
    Ok(signature)
}

// Inverse of ts6-session's Init1 omega encoder. Even two sign-padded
// coordinates fit a short-form SEQUENCE (7 + 2 * 35 bytes).
fn parse_omega(der: &[u8]) -> Option<VerifyingKey> {
    let [0x30, len, 3, 2, 7, 0, 2, 1, 32, coordinates @ ..] = der else {
        return None;
    };
    if *len > 77 || usize::from(*len) != der.len() - 2 {
        return None;
    }
    let (x, rest) = coordinate(coordinates)?;
    let (y, rest) = coordinate(rest)?;
    if !rest.is_empty() {
        return None;
    }
    let point = EncodedPoint::from_affine_coordinates(&x, &y, false);
    VerifyingKey::from_encoded_point(&point).ok()
}

fn coordinate(input: &[u8]) -> Option<(FieldBytes, &[u8])> {
    let [2, len @ 1..=33, body @ ..] = input else {
        return None;
    };
    let (integer, rest) = body.split_at_checked(usize::from(*len))?;
    let magnitude = match integer {
        [0, 0x80..=0xff, ..] => &integer[1..],
        [0, _, ..] => return None, // Redundant sign byte.
        [0..=0x7f, ..] => integer,
        _ => return None, // Negative.
    };
    let mut value = FieldBytes::default();
    let start = value.len().checked_sub(magnitude.len())?;
    value[start..].copy_from_slice(magnitude);
    Some((value, rest))
}

#[cfg(test)]
mod tests;
