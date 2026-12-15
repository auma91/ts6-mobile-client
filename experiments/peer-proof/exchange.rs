use crate::{check_license_signature, license, Error, ServerReply};
use curve25519_dalek::{
    edwards::EdwardsPoint,
    scalar::{clamp_integer, Scalar},
};
use sha2::{Digest, Sha512};
use std::ops::Range;
use zeroize::Zeroizing;

/// One offline attempt. Obtain both the pin and authorized Edwards root
/// independently of the reply. Alpha must belong to this exact Init1 attempt.
pub struct ExchangeInputs<'a> {
    pub pin: Option<&'a [u8]>,
    pub authorized_root: &'a [u8; 32],
    pub reply: ServerReply<'a>,
    pub alpha: &'a [u8; 10],
    pub beta: &'a [u8; 54],
}

/// Local experiment output only. A replay can produce this material.
pub struct SessionMaterial {
    public: [u8; 32],
    iv: Zeroizing<[u8; 64]>,
    valid: Range<u64>,
}

impl SessionMaterial {
    pub fn ephemeral_public(&self) -> &[u8; 32] {
        &self.public
    }

    pub fn session_iv(&self) -> &[u8; 64] {
        &self.iv
    }

    pub(super) fn check_window(&self, now: u64) -> Result<(), Error> {
        self.valid
            .contains(&now)
            .then_some(())
            .ok_or(Error::InvalidWindow)
    }
}

/// Check the original setup deadline, cancellation, attempt and endpoint
/// before work and again before releasing any result. The caller must return
/// current Unix seconds on each successful check or None on any uncertainty.
/// The signature covers neither this exchange nor beta.
pub fn derive_exchange(
    inputs: ExchangeInputs<'_>,
    check_setup: impl FnMut() -> Option<u64>,
) -> Result<SessionMaterial, Error> {
    derive_with(inputs, check_setup, |out| getrandom::getrandom(out).ok())
}

pub(super) fn derive_with(
    inputs: ExchangeInputs<'_>,
    mut check_setup: impl FnMut() -> Option<u64>,
    fill: impl FnOnce(&mut [u8; 32]) -> Option<()>,
) -> Result<SessionMaterial, Error> {
    let now = check_setup().ok_or(Error::SetupExpiredOrChanged)?;
    let result = (|| {
        let ServerReply::InitIvExpand2 { license, .. } = inputs.reply else {
            return Err(Error::Legacy);
        };
        check_license_signature(inputs.pin, inputs.reply)?;
        let key = license::derive(inputs.authorized_root, license, now)?;
        agree(key, inputs.alpha, inputs.beta, fill)
    })();
    let finished = check_setup().ok_or(Error::SetupExpiredOrChanged)?;
    let material = result?;
    material.check_window(finished)?;
    Ok(material)
}

fn agree(
    key: license::LicenseKey,
    alpha: &[u8; 10],
    beta: &[u8; 54],
    fill: impl FnOnce(&mut [u8; 32]) -> Option<()>,
) -> Result<SessionMaterial, Error> {
    let secret = {
        let mut random = Zeroizing::new([0; 32]);
        fill(&mut random).ok_or(Error::EntropyUnavailable)?;
        Zeroizing::new(Scalar::from_bytes_mod_order(clamp_integer(*random)))
    };
    // Clamping precludes zero modulo the prime order. The peer is a
    // nonidentity prime-order point, so the shared point cannot be identity.
    let scalar: &Scalar = &secret;
    let public = EdwardsPoint::mul_base(scalar).compress().to_bytes();
    let shared = Zeroizing::new(key.point * scalar);
    let compressed = Zeroizing::new(shared.compress());
    let mut iv = Zeroizing::new([0; 64]);
    Sha512::new_with_prefix(compressed.as_bytes()).finalize_into((&mut *iv).into());
    for (byte, mask) in iv.iter_mut().zip(alpha.iter().chain(beta)) {
        *byte ^= mask;
    }
    Ok(SessionMaterial {
        public,
        iv,
        valid: key.valid,
    })
}
