//! Variable-time arithmetic for public puzzle data only. Little-endian words
//! internally, with a double-width product and one extra normalization word.

const WORDS: usize = 8;
type Field = [u64; WORDS];

fn decode(bytes: &[u8; 64]) -> Field {
    let mut words = [0; WORDS];
    for (word, chunk) in words.iter_mut().zip(bytes.rchunks_exact(8)) {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(chunk);
        *word = u64::from_be_bytes(bytes);
    }
    words
}

fn shift_left(words: &mut [u64], shift: u32) {
    let mut carry = 0;
    for word in words {
        let wide = (u128::from(*word) << shift) | carry;
        *word = wide as u64;
        carry = wide >> 64;
    }
    debug_assert_eq!(carry, 0);
}

pub(super) struct Squares {
    value: Field,
    used: usize,
    divisor: Field,
    width: usize,
    shift: u32,
}

impl Squares {
    pub(super) fn new(x: &[u8; 64], modulus: &[u8; 64]) -> Self {
        let mut divisor = decode(modulus);
        let top = divisor
            .iter()
            .rposition(|&w| w != 0)
            .expect("validated modulus");
        let shift = divisor[top].leading_zeros();
        shift_left(&mut divisor, shift);
        Self {
            value: decode(x),
            used: WORDS, // The first input may be wider than the modulus.
            divisor,
            width: top + 1,
            shift,
        }
    }

    pub(super) fn answer(&self) -> [u8; 64] {
        let mut bytes = [0; 64];
        for (chunk, word) in bytes.rchunks_exact_mut(8).zip(self.value) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        bytes
    }

    pub(super) fn square(&mut self) {
        let mut product = [0; 2 * WORDS + 1];
        let value = &self.value[..self.used];
        for (i, &a) in value.iter().enumerate() {
            let mut carry = 0;
            for (j, &b) in value.iter().enumerate() {
                // (B-1)^2 + 2(B-1) = B^2-1, with B = 2^64.
                let wide = u128::from(a) * u128::from(b) + u128::from(product[i + j]) + carry;
                product[i + j] = wide as u64;
                carry = wide >> 64;
            }
            product[i + self.used] = carry as u64;
        }

        // Normalize both operands equally. Each window leaves a remainder
        // smaller than the divisor for the next lower quotient digit.
        let product = &mut product[..=2 * self.used];
        if self.shift != 0 {
            shift_left(product, self.shift);
        }
        let divisor = &self.divisor[..self.width];
        for i in (self.width..product.len()).rev() {
            reduce_digit(&mut product[i - self.width..=i], divisor);
        }

        self.used = self.width;
        self.value = [0; WORDS];
        for (i, word) in self.value[..self.width].iter_mut().enumerate() {
            let pair = u128::from(product[i + 1]) << 64 | u128::from(product[i]);
            *word = (pair >> self.shift) as u64;
        }
    }
}

// One normalized long-division step. The top two dividend words divided
// by the top divisor word estimate the digit from above. With the divisor's
// high bit set the estimate is at most two too large (Knuth, Algorithm D).
fn reduce_digit(window: &mut [u64], divisor: &[u64]) {
    let n = divisor.len();
    let leading = u128::from(window[n]) << 64 | u128::from(window[n - 1]);
    let digit = (leading / u128::from(divisor[n - 1])).min(u128::from(u64::MAX));
    let mut borrow = 0;
    for (word, &d) in window.iter_mut().zip(divisor) {
        let product = digit * u128::from(d) + borrow;
        let (low, underflow) = word.overflowing_sub(product as u64);
        *word = low;
        borrow = (product >> 64) + u128::from(underflow);
    }
    let mut high = i128::from(window[n]) - borrow as i128;
    for _ in 0..2 {
        if high == 0 {
            break;
        }
        let mut carry = 0;
        for (word, &d) in window.iter_mut().zip(divisor) {
            let sum = u128::from(*word) + u128::from(d) + carry;
            *word = sum as u64;
            carry = sum >> 64;
        }
        high += carry as i128;
    }
    debug_assert_eq!(high, 0);
    window[n] = 0;
}
