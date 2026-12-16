//! Offline only. A disposable signature cannot establish server trust.
//! Wire behavior from HoneyBBQ handshake.ts and crypto/primitives.ts, see README.

use super::CandidateSession;
use crate::{Error, MAX_DRAWS};
use p256::ecdsa::{
    signature::{Signer, Verifier},
    Signature, SigningKey,
};
use p256::elliptic_curve::subtle::ConstantTimeEq;
use p256::EncodedPoint;
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::task::Poll;
use ts6_session::transport::init1::udp::{UdpIssuedResponse, UdpStep4};
use ts6_session::{
    ports::Clock,
    transport::{
        init1::{DisposableProvider, DisposablePublic, Response, ResponseOrigin, SolvedChallenge},
        Attempt, Failure,
    },
};
use zeroize::Zeroizing;

mod level;
pub use level::IdentityLevelWork;

/// Match the disposable self UID from one successfully staged TS6 exchange.
pub struct Ts6Self(Zeroizing<Vec<u8>>);

impl Ts6Self {
    /// Require the exact standard padded Base64 UID.
    pub fn matches(&self, uid: &str) -> bool {
        self.0.as_slice().ct_eq(uid.as_bytes()).into()
    }
}

/// Local counterpart to one step-4 response. Drop both on any setup failure
/// or cancellation. No persisted identity, key export or arbitrary signing.
pub struct DisposableClientEk {
    origin: ResponseOrigin,
    attempt: Attempt,
    endpoint: SocketAddr,
    key: SigningKey,
    alpha: [u8; 10],
    identity_offset: Option<u64>,
}

struct GenerateOnce<F> {
    fill: Option<F>,
    generated: Result<(SigningKey, [u8; 10]), Error>,
}

impl<F: FnMut(&mut [u8]) -> Option<()>> DisposableProvider for GenerateOnce<F> {
    fn fresh(&mut self) -> Option<DisposablePublic> {
        self.generated = draw(self.fill.take()?);
        let (key, alpha) = self.generated.as_ref().ok()?;
        let point = key.verifying_key().to_encoded_point(false);
        let (Some(x), Some(y)) = (point.x(), point.y()) else {
            self.generated = Err(Error::InvalidKey);
            return None;
        };
        Some(DisposablePublic::new((*x).into(), (*y).into(), *alpha))
    }
}

type OsDraw = fn(&mut [u8]) -> Option<()>;

/// Own step 4 and the disposable signing key together across pending sends.
/// Drop immediately on cancellation. Only the loopback transport can create
/// a step-4 exchange. This does not enable sending a proof.
pub struct UdpClientEk<C> {
    step: UdpStep4<C>,
    provider: GenerateOnce<OsDraw>,
}

impl<C: Clock + Clone> UdpClientEk<C> {
    pub fn new(step: UdpStep4<C>) -> Self {
        Self {
            step,
            provider: GenerateOnce {
                fill: Some(|out| getrandom::getrandom(out).ok()),
                generated: Err(Error::Init1(Failure::InvalidState)),
            },
        }
    }

    /// Supply the currently approved attempt and endpoint on each turn.
    /// Only Pending permits another turn. Keep the two outputs together.
    pub fn poll(
        &mut self,
        attempt: Attempt,
        endpoint: SocketAddr,
        budget: u32,
    ) -> Poll<Result<(UdpIssuedResponse<C>, DisposableClientEk), Error>> {
        let response = match self
            .step
            .poll(attempt, endpoint, budget, &mut self.provider)
        {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(result) => result,
        };
        let generated = std::mem::replace(
            &mut self.provider.generated,
            Err(Error::Init1(Failure::InvalidState)),
        );
        Poll::Ready(DisposableClientEk::finish(
            response,
            generated,
            attempt,
            endpoint,
            UdpIssuedResponse::origin,
        ))
    }
}

impl DisposableClientEk {
    /// Prepare a fresh step 4. Issue locally with Response::first and pass
    /// that response through derive_candidate on the original setup owner.
    pub fn prepare<C: Clock>(
        solved: SolvedChallenge<C>,
        attempt: Attempt,
        endpoint: SocketAddr,
    ) -> Result<(Response<C>, Self), Error> {
        Self::prepare_with(solved, attempt, endpoint, |out| {
            getrandom::getrandom(out).ok()
        })
    }

    fn prepare_with<C: Clock>(
        solved: SolvedChallenge<C>,
        attempt: Attempt,
        endpoint: SocketAddr,
        fill: impl FnMut(&mut [u8]) -> Option<()>,
    ) -> Result<(Response<C>, Self), Error> {
        let mut provider = GenerateOnce {
            fill: Some(fill),
            generated: Err(Error::Init1(Failure::InvalidState)),
        };
        let response = solved.into_response(attempt, endpoint, &mut provider);
        Self::finish(response, provider.generated, attempt, endpoint, |r| {
            Ok(r.origin())
        })
    }

    fn finish<T>(
        response: Result<T, Failure>,
        generated: Result<(SigningKey, [u8; 10]), Error>,
        attempt: Attempt,
        endpoint: SocketAddr,
        origin: impl FnOnce(&T) -> Result<ResponseOrigin, Failure>,
    ) -> Result<(T, Self), Error> {
        // Only InvalidState represents a provider returning None. The session's
        // deadline check after fresh takes precedence even when entropy failed.
        let (response, (key, alpha)) = match (response, generated) {
            (Err(Failure::InvalidState), Err(error)) => return Err(error),
            (response, generated) => (response.map_err(Error::Init1)?, generated?),
        };
        let origin = origin(&response).map_err(Error::Init1)?;
        Ok((
            response,
            Self {
                origin,
                attempt,
                endpoint,
                key,
                alpha,
                identity_offset: None,
            },
        ))
    }

    #[cfg(test)]
    pub(crate) fn prepare_fixture<C: Clock>(
        solved: SolvedChallenge<C>,
        attempt: Attempt,
        endpoint: SocketAddr,
        fill: impl FnMut(&mut [u8]) -> Option<()>,
    ) -> Result<(Response<C>, Self), Error> {
        Self::prepare_with(solved, attempt, endpoint, fill)
    }

    /// Consume both values even on failure. Only a local self-check result
    /// leaves the lab. Success grants no trust or permission to send.
    pub fn inspect(self, candidate: CandidateSession<'_>) -> Result<(), Error> {
        self.inspect_with(candidate, |_| {})
    }

    #[cfg(test)]
    pub(crate) fn inspect_fixture(
        self,
        candidate: CandidateSession<'_>,
        inspect: impl FnOnce(&[u8], &[u8; 32]),
    ) -> Result<(), Error> {
        let public = *candidate.material.ephemeral_public();
        self.inspect_with(candidate, |bytes| inspect(bytes, &public))
    }

    /// Stage a disposable proof for an explicit TS6 exchange on the original
    /// setup owner. The bounded local framing callback must have no external
    /// effects and must never log or persist its input. It runs only after
    /// self-verification. A final live check discards the result if the setup
    /// changed. Retain the candidate, frame, identity offset and self UID
    /// matcher together for this exchange. This grants neither transmission
    /// approval nor evidence of peer possession.
    pub fn stage_exchange<'a, T>(
        self,
        candidate: CandidateSession<'a>,
        frame: impl FnOnce(&[u8]) -> T,
    ) -> Result<(CandidateSession<'a>, T, u64, Ts6Self), Error> {
        let offset = self
            .identity_offset
            .ok_or(Error::Init1(Failure::InvalidState))?;
        // HoneyBBQ bbf22d8's identity.ts uidFromPublicKey hashes the ASCII
        // publicIdentity string with SHA-256 for TS6.
        let digest = Zeroizing::new(<[u8; 32]>::from(Sha256::digest(self.public_identity()?)));
        let mut uid = Zeroizing::new(Vec::with_capacity(44));
        base64(&mut uid, &digest[..], false);
        let (candidate, packet) = self.sign_checked(candidate, frame)?;
        Ok((candidate, packet, offset, Ts6Self(uid)))
    }

    fn inspect_with(
        self,
        candidate: CandidateSession<'_>,
        inspect: impl FnOnce(&[u8]),
    ) -> Result<(), Error> {
        self.sign_checked(candidate, inspect).map(|_| ())
    }

    fn sign_checked<'a, T>(
        self,
        mut candidate: CandidateSession<'a>,
        inspect: impl FnOnce(&[u8]) -> T,
    ) -> Result<(CandidateSession<'a>, T), Error> {
        let Self {
            origin,
            attempt,
            endpoint,
            key,
            alpha,
            identity_offset: _,
        } = self;
        if !origin.matches(&candidate.origin) {
            return Err(Error::Init1(Failure::InvalidState));
        }
        let verifier = *key.verifying_key();
        let (x, y) = &candidate.client_point;
        let issued = EncodedPoint::from_affine_coordinates(x.into(), y.into(), false);
        if verifier.to_encoded_point(false) != issued || candidate.alpha != alpha {
            return Err(Error::Init1(Failure::InvalidState));
        }

        let mut message = [0; 86];
        message[..32].copy_from_slice(candidate.material.ephemeral_public());
        message[32..].copy_from_slice(&candidate.beta);
        candidate.recheck(attempt, endpoint)?;
        // P-256's message signer hashes the exact 32 + 54 bytes with SHA-256.
        let signed: Result<Signature, _> = key.try_sign(&message);
        drop(key);
        candidate.recheck(attempt, endpoint)?;
        let der = signed.map_err(|_| Error::InvalidSignature)?.to_der();

        // At most two wire bytes per Base64 digit, including slash escapes.
        let mut command = Zeroizing::new(Vec::with_capacity(12 + 2 * 44 + 7 + 2 * 96));
        command.extend_from_slice(b"clientek ek=");
        escaped_base64(&mut command, candidate.material.ephemeral_public());
        command.extend_from_slice(b" proof=");
        escaped_base64(&mut command, der.as_bytes());

        candidate.recheck(attempt, endpoint)?;
        let verified = Signature::from_der(der.as_bytes())
            .and_then(|signature| verifier.verify(&message, &signature));
        let output = verified.map(|_| inspect(&command));
        candidate.recheck(attempt, endpoint)?;
        Ok((candidate, output.map_err(|_| Error::InvalidSignature)?))
    }
}

fn draw(mut fill: impl FnMut(&mut [u8]) -> Option<()>) -> Result<(SigningKey, [u8; 10]), Error> {
    for _ in 0..MAX_DRAWS {
        let key = {
            let mut bytes = Zeroizing::new([0; 32]);
            fill(&mut bytes[..]).ok_or(Error::EntropyUnavailable)?;
            let Ok(key) = SigningKey::from_bytes((&*bytes).into()) else {
                continue;
            };
            key
        };
        let mut alpha = [0; 10];
        fill(&mut alpha).ok_or(Error::EntropyUnavailable)?;
        return Ok((key, alpha));
    }
    Err(Error::EntropyUnavailable)
}

fn escaped_base64(out: &mut Vec<u8>, bytes: &[u8]) {
    base64(out, bytes, true);
}

fn base64(out: &mut Vec<u8>, bytes: &[u8], escape_slashes: bool) {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in bytes.chunks(3) {
        let mut block = [0; 3];
        block[..chunk.len()].copy_from_slice(chunk);
        let [a, b, c] = block;
        let digits = [
            a >> 2,
            (a & 3) << 4 | b >> 4,
            (b & 15) << 2 | c >> 6,
            c & 63,
        ];
        for index in &digits[..=chunk.len()] {
            let byte = DIGITS[usize::from(*index)];
            if escape_slashes && byte == b'/' {
                out.push(b'\\');
            }
            out.push(byte);
        }
        out.extend(std::iter::repeat_n(b'=', 3 - chunk.len()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_consumes_the_draw_source_on_success_or_failure() {
        for available in [false, true] {
            let mut calls = 0;
            let mut provider = GenerateOnce {
                fill: Some(|out: &mut [u8]| {
                    calls += 1;
                    out.fill(13);
                    available.then_some(())
                }),
                generated: Err(Error::Init1(Failure::InvalidState)),
            };
            assert_eq!(provider.fresh().is_some(), available);
            assert!(provider.fresh().is_none());
            drop(provider);
            assert_eq!(calls, if available { 2 } else { 1 });
        }
    }

    #[test]
    fn reject_invalid_keys_and_stop_on_entropy_failure() {
        let mut sizes = Vec::new();
        let (_, alpha) = draw(|out| {
            sizes.push(out.len());
            out.fill(match sizes.len() {
                1 => 0,
                2 => 0xff,
                3 => 13,
                4 => 21,
                _ => panic!("unexpected entropy request"),
            });
            Some(())
        })
        .expect("valid third draw");
        assert_eq!(sizes, [32, 32, 32, 10]);
        assert!(alpha == [21; 10]);

        for fail_at in [1, 2, MAX_DRAWS + 1] {
            let mut calls = 0;
            let result = draw(|out| {
                calls += 1;
                out.fill(if fail_at > MAX_DRAWS { 0 } else { 13 });
                (calls != fail_at).then_some(())
            });
            assert_eq!(result.err(), Some(Error::EntropyUnavailable));
            assert_eq!(calls, fail_at.min(MAX_DRAWS));
        }
    }

    #[test]
    fn canonical_padding_and_worst_case_slash_expansion() {
        for (input, expected) in [
            (&[0xff][..], &br"\/w=="[..]),
            (&[0xfb, 0xff], br"+\/8="),
            (&[0xff; 3], br"\/\/\/\/"),
        ] {
            let mut wire = Vec::new();
            escaped_base64(&mut wire, input);
            assert_eq!(wire, expected);
        }
        let mut wire = Vec::new();
        escaped_base64(&mut wire, &[0xff; 72]);
        assert_eq!(wire.len(), 2 * 96);
    }
}
