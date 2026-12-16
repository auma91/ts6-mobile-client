// Wire layout and Edwards key accumulation adapted from HoneyBBQ (MIT).
// See README.md for the pinned sources and conservative acceptance rules.
use crate::{Error, MAX_LICENSE_BYTES};
use curve25519_dalek::{
    edwards::{CompressedEdwardsY, EdwardsPoint},
    traits::IsIdentity,
};
use sha2::{Digest, Sha512};
use std::ops::Range;

const EPOCH: u64 = 0x50e2_2700;
const MAX_BLOCKS: usize = 8;
const EPHEMERAL: u8 = 32;

pub(super) struct LicenseKey {
    pub point: EdwardsPoint,
    pub valid: Range<u64>,
}

pub(super) fn decode(key: &[u8; 32]) -> Result<EdwardsPoint, Error> {
    let encoded = CompressedEdwardsY(*key);
    let point = encoded.decompress().ok_or(Error::InvalidPoint)?;
    if point.compress() != encoded || point.is_identity() || !point.is_torsion_free() {
        return Err(Error::InvalidPoint);
    }
    Ok(point)
}

fn take<const N: usize>(rest: &mut &[u8]) -> Result<[u8; N], Error> {
    let (field, suffix) = rest.split_first_chunk::<N>().ok_or(Error::InvalidLicense)?;
    *rest = suffix;
    Ok(*field)
}

// Return the untouched suffix. Issuers and properties are opaque but signed
// and included in the block hash, including delimiters and length bytes.
fn after_payload(kind: u8, payload: &[u8]) -> Option<&[u8]> {
    match kind {
        0 | 2 => {
            let prefix = if kind == 0 { 4 } else { 5 };
            let issuer = payload.get(prefix..)?;
            let end = issuer.iter().position(|&b| b == 0)?;
            issuer.get(end + 1..)
        }
        8 => {
            let ([_, count], mut rest) = payload.split_first_chunk::<2>()?;
            for _ in 0..*count {
                let (&len, data) = rest.split_first()?;
                rest = data.get(usize::from(len)..)?;
            }
            Some(rest)
        }
        EPHEMERAL => Some(payload),
        _ => None,
    }
}

#[test]
fn payloads_consume_exactly_their_own_bytes() {
    for (kind, payload) in [
        (0, &b"123\0issuer\0"[..]),
        (2, b"1234\0issuer\0"),
        (8, &[1, 2, 1, 0, 2, 3, 4]),
    ] {
        for end in 0..payload.len() {
            assert!(after_payload(kind, &payload[..end]).is_none());
        }
        let mut bytes = payload.to_vec();
        bytes.extend([0, 9]);
        assert_eq!(after_payload(kind, &bytes), Some(&[0, 9][..]));
    }
}

// Only called on the original, signature-checked bytes.
pub(super) fn derive(root: &[u8; 32], bytes: &[u8], now: u64) -> Result<LicenseKey, Error> {
    if bytes.len() > MAX_LICENSE_BYTES {
        return Err(Error::InvalidLicenseLength);
    }
    let rest = bytes.strip_prefix(&[1]).ok_or(Error::InvalidLicense)?;
    let mut point = decode(root)?;
    let valid = visit_blocks(rest, now, |block_key, signed| {
        let digest = Sha512::digest(signed);
        let mut scalar = [0; 32];
        scalar.copy_from_slice(&digest[..32]);
        // Inputs are in the prime subgroup. Reject cancellation at every step.
        point += block_key.mul_clamped(scalar);
        if point.is_identity() {
            return Err(Error::InvalidPoint);
        }
        Ok(())
    })?;
    Ok(LicenseKey { point, valid })
}

// No pin, root, agreement, or session material. Only test the supported
// format and current time bounds of the untrusted blocks.
pub(super) fn inspect_encoding(bytes: &[u8], now: u64) -> Result<(), Error> {
    if bytes.len() > MAX_LICENSE_BYTES {
        return Err(Error::InvalidLicenseLength);
    }
    let rest = bytes.strip_prefix(&[1]).ok_or(Error::InvalidLicense)?;
    visit_blocks(rest, now, |_, _| Ok(())).map(drop)
}

fn visit_blocks(
    mut rest: &[u8],
    now: u64,
    mut visit: impl FnMut(EdwardsPoint, &[u8]) -> Result<(), Error>,
) -> Result<Range<u64>, Error> {
    let mut valid = EPOCH..u64::MAX;
    for _ in 0..MAX_BLOCKS {
        let block = rest;
        // Fixed 42-byte header. Widen before adding the Unix epoch offset.
        if take::<1>(&mut rest)? != [0] {
            return Err(Error::InvalidLicense);
        }
        let key = take::<32>(&mut rest)?;
        let [kind] = take::<1>(&mut rest)?;
        let start = EPOCH + u64::from(u32::from_be_bytes(take(&mut rest)?));
        let end = EPOCH + u64::from(u32::from_be_bytes(take(&mut rest)?));
        valid.start = valid.start.max(start);
        valid.end = valid.end.min(end);
        if !valid.contains(&now) {
            return Err(Error::InvalidWindow);
        }
        rest = after_payload(kind, rest).ok_or(Error::InvalidLicense)?;
        if (kind == EPHEMERAL) != rest.is_empty() {
            return Err(Error::InvalidLicense);
        }

        let block_key = decode(&key)?;
        visit(block_key, &block[1..block.len() - rest.len()])?;
        if rest.is_empty() {
            return Ok(valid);
        }
    }
    Err(Error::InvalidLicense)
}
