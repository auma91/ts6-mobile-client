//! HoneyBBQ bbf22d8 identity.ts compatibility for the public step-4 point.
//! SHA-1 here measures work only. It supplies no authentication or trust.

use super::{
    base64, Attempt, DisposableClientEk, Error, Failure, Poll, ResponseOrigin, SocketAddr,
};
use crate::handshake::check_scope;
use sha1::{Digest, Sha1};
use std::fmt::Write;

const MAX_TARGET: u8 = 8;
const PER_POLL: u64 = 64;
const MAX_TRIALS: u64 = 2048;

/// One serialized search. Cancel by dropping the work or calling cancel.
pub struct IdentityLevelWork {
    pending: Option<Search>,
}

struct Search {
    client: DisposableClientEk,
    prefix: Sha1,
    target: u8,
    next: u64,
}

impl DisposableClientEk {
    /// After issuing step 4, request the user's minimum level (0 through 8)
    /// once. Invalid targets and repeat requests consume the key.
    pub fn begin_identity_level(self, target: u8) -> Result<IdentityLevelWork, Error> {
        if target > MAX_TARGET || self.identity_offset.is_some() {
            return Err(Error::Init1(Failure::InvalidState));
        }
        let prefix = Sha1::new().chain_update(self.public_identity()?);
        Ok(IdentityLevelWork {
            pending: Some(Search {
                client: self,
                prefix,
                target,
                next: 0,
            }),
        })
    }

    // Match Init1 response.rs omega exactly, before command escaping.
    pub(super) fn public_identity(&self) -> Result<Vec<u8>, Error> {
        let point = self.key.verifying_key().to_encoded_point(false);
        let mut der = Vec::with_capacity(79);
        der.extend([0x30, 0, 3, 2, 7, 0, 2, 1, 32]);
        for field in [point.x(), point.y()] {
            let mut integer = &field.ok_or(Error::InvalidKey)?[..];
            while let [0, _, ..] = integer {
                integer = &integer[1..];
            }
            let pad = integer[0] >= 0x80;
            der.extend([2, integer.len() as u8 + u8::from(pad)]);
            if pad {
                der.push(0);
            }
            der.extend_from_slice(integer);
        }
        der[1] = (der.len() - 2) as u8;
        let mut encoded = Vec::with_capacity(108);
        base64(&mut encoded, &der, false);
        Ok(encoded)
    }

    #[cfg(test)]
    pub(crate) fn fixture_offset(&self) -> Option<u64> {
        self.identity_offset
    }
}

impl IdentityLevelWork {
    pub fn cancel(&mut self) {
        self.pending = None;
    }

    /// The caller must check live scope and the original deadline before
    /// and after each poll. Supply the origin of the issued response.
    /// Only Pending permits another poll.
    /// Try at most 64 offsets per turn, 2048 total. Exhaustion is terminal.
    /// Success returns the original key with its first qualifying offset.
    pub fn poll(
        &mut self,
        attempt: Attempt,
        endpoint: SocketAddr,
        origin: &ResponseOrigin,
    ) -> Poll<Result<DisposableClientEk, Error>> {
        let mut search = self
            .pending
            .take()
            .ok_or(Error::Init1(Failure::InvalidState))?;
        let client = &mut search.client;
        check_scope(client.attempt, client.endpoint, attempt, endpoint)?;
        if !client.origin.matches(origin) {
            return Poll::Ready(Err(Error::Init1(Failure::InvalidState)));
        }

        let mut decimal = String::with_capacity(4);
        let end = (search.next + PER_POLL).min(MAX_TRIALS);
        for offset in search.next..end {
            decimal.clear();
            write!(decimal, "{offset}").expect("writing to a String cannot fail");
            let digest = search
                .prefix
                .clone()
                .chain_update(decimal.as_bytes())
                .finalize();
            if level(digest.into()) >= search.target {
                client.identity_offset = Some(offset);
                return Poll::Ready(Ok(search.client));
            }
        }
        if end == MAX_TRIALS {
            return Poll::Ready(Err(Error::Init1(Failure::InvalidState)));
        }
        search.next = end;
        self.pending = Some(search);
        Poll::Pending
    }
}

fn level(digest: [u8; 20]) -> u8 {
    let mut bits = 0;
    for byte in digest {
        bits += byte.trailing_zeros() as u8;
        if byte != 0 {
            break;
        }
    }
    bits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_bits_start_at_the_low_bit_of_the_first_byte() {
        let mut digest = [0u8; 20];
        assert_eq!(level(digest), 160);
        for bit in (0..160u8).rev() {
            digest[usize::from(bit / 8)] |= 1 << (bit % 8);
            assert_eq!(level(digest), bit);
        }
    }
}
