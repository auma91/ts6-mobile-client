//! Cooperative work on public, unauthenticated Init1 fields only.

use super::{Challenge, Clock, Failure, NonZeroU32, Opening};
use std::task::Poll;

mod arithmetic;
use arithmetic::Squares;

const MAX_ROUNDS_PER_POLL: u32 = 64;

/// Single-owner computation. Drop it to cancel between slices.
pub struct Puzzle<C> {
    pending: Option<(C, Challenge)>,
    revision: NonZeroU32,
    step3_flag: u8,
    remaining: u32,
    squares: Squares,
}

/// One answer bound to its original inputs. Carries no proof of peer identity.
pub struct SolvedChallenge<C> {
    pub(super) clock: C,
    pub(super) revision: NonZeroU32,
    pub(super) challenge: Challenge,
    pub(super) step3_flag: u8,
    pub(super) answer: [u8; 64],
}

#[cfg(test)]
impl<C> SolvedChallenge<C> {
    pub(super) fn into_parts(self) -> (Challenge, [u8; 64]) {
        (self.challenge, self.answer)
    }
}

impl<C: Clock> Opening<C> {
    /// Consume the exchange and its returned challenge, keeping the original
    /// clock. Recheck the public fields before accepting any work.
    pub fn into_puzzle(self, challenge: Challenge) -> Result<Puzzle<C>, Failure> {
        let (received, step3_flag) = self.received.ok_or(Failure::InvalidState)?;
        if challenge.attempt != self.attempt || challenge.deadline_ms != self.deadline_ms {
            return Err(Failure::Stale);
        }
        if challenge.endpoint != self.endpoint {
            return Err(Failure::Endpoint);
        }
        if self.clock.now_ms() >= self.deadline_ms {
            return Err(Failure::Timeout);
        }
        if challenge != received {
            return Err(Failure::Protocol);
        }
        Ok(Puzzle {
            revision: self.revision,
            step3_flag,
            remaining: challenge.level,
            squares: Squares::new(&challenge.x, &challenge.modulus),
            pending: Some((self.clock, received)),
        })
    }
}

impl<C: Clock> Puzzle<C> {
    /// Perform at most `min(budget, 64)` rounds. Poll again on a later owner
    /// turn after Pending. No waker or background work. Ready is terminal.
    pub fn poll(&mut self, budget: u32) -> Poll<Result<SolvedChallenge<C>, Failure>> {
        let Some((clock, challenge)) = self.pending.take() else {
            return Poll::Ready(Err(Failure::InvalidState));
        };
        if clock.now_ms() >= challenge.deadline_ms {
            return Poll::Ready(Err(Failure::Timeout));
        }
        let rounds = budget.min(MAX_ROUNDS_PER_POLL).min(self.remaining);
        for _ in 0..rounds {
            self.squares.square();
        }
        self.remaining -= rounds;
        if clock.now_ms() >= challenge.deadline_ms {
            return Poll::Ready(Err(Failure::Timeout));
        }
        if self.remaining == 0 {
            Poll::Ready(Ok(SolvedChallenge {
                clock,
                revision: self.revision,
                challenge,
                step3_flag: self.step3_flag,
                answer: self.squares.answer(),
            }))
        } else {
            self.pending = Some((clock, challenge));
            Poll::Pending
        }
    }
}
