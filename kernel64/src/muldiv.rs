//! `x * mul / div` for the clock (K175, k175-4): a counter's steps in
//! nanoseconds and back, without 128-bit arithmetic where a CPU does
//! not have it.
//!
//! clock.rs worked in u128: the product overflows 64 bits after 18
//! seconds of a 1 GHz counter. On a 64-bit CPU that is a multiply and a
//! call to `__udivti3`; on a 32-bit one each of those is a long routine,
//! on every reading of the clock. `portable` gets the same answer from
//! u64 operations only: with `x = q * div + r`,
//!
//! ```text
//!   x * mul / div  =  q * mul  +  r * mul / div      (exactly, r < div)
//! ```
//!
//! `q * mul` is a 64x64 -> 128 multiply made of 32-bit halves; `r * mul`
//! fits 64 bits whenever `div * mul` does - for the clock, any counter
//! under 18 GHz - and otherwise is divided by a shift-and-subtract loop
//! whose quotient is known to fit (it is below `mul`).
//!
//! `NATIVE` (what clock.rs calls) is `wide` - the u128 formula, as it
//! always was - on 64-bit CPUs, and `portable` on 32-bit ones. The host
//! tests hold the two to the same answers, so the 64-bit kernels'
//! arithmetic is unchanged and the 32-bit one's is the same function.

/// The u128 formula clock.rs had.
pub mod wide {
    /// floor(x * mul / div), cut to its low 64 bits as `as u64` cuts.
    pub fn low(x: u64, mul: u64, div: u64) -> u64 {
        (u128::from(x) * u128::from(mul) / u128::from(div)) as u64
    }

    /// floor(x * mul / div), or u64::MAX if that does not fit.
    pub fn saturating(x: u64, mul: u64, div: u64) -> u64 {
        u64::try_from(u128::from(x) * u128::from(mul) / u128::from(div)).unwrap_or(u64::MAX)
    }
}

/// The same answers from 64-bit operations alone.
pub mod portable {
    const LOW: u64 = 0xFFFF_FFFF;

    /// a * b as (high, low) 64-bit halves, from four 32x32 -> 64
    /// multiplies.
    pub fn widening_mul(a: u64, b: u64) -> (u64, u64) {
        let (a1, a0) = (a >> 32, a & LOW);
        let (b1, b0) = (b >> 32, b & LOW);
        let (p00, p01, p10, p11) = (a0 * b0, a0 * b1, a1 * b0, a1 * b1);
        // At most 3 * (2^32 - 1): no overflow.
        let middle = (p00 >> 32) + (p01 & LOW) + (p10 & LOW);
        let low = (p00 & LOW) | (middle << 32);
        let high = p11 + (p01 >> 32) + (p10 >> 32) + (middle >> 32);
        (high, low)
    }

    /// (high:low) / div, for high < div (so the quotient fits 64 bits):
    /// one bit at a time.
    pub fn divide_narrow(high: u64, low: u64, div: u64) -> u64 {
        debug_assert!(high < div);
        let (mut rest, mut low, mut quotient) = (high, low, 0u64);
        for _ in 0..64 {
            // rest < div before the shift; after it, with the bit shifted
            // out (`over`), it is below 2 * div, so one subtraction does.
            let over = rest >> 63;
            rest = (rest << 1) | (low >> 63);
            low <<= 1;
            quotient <<= 1;
            if over == 1 || rest >= div {
                rest = rest.wrapping_sub(div);
                quotient |= 1;
            }
        }
        quotient
    }

    /// floor(x * mul / div) in full, as (high, low).
    pub fn quotient(x: u64, mul: u64, div: u64) -> (u64, u64) {
        let (q, r) = (x / div, x % div);
        let (high, low) = widening_mul(q, mul);
        // r * mul / div < mul: it fits.
        let part = match r.checked_mul(mul) {
            Some(product) => product / div,
            None => {
                let (h, l) = widening_mul(r, mul);
                divide_narrow(h, l, div)
            }
        };
        let (low, carry) = low.overflowing_add(part);
        (high.wrapping_add(u64::from(carry)), low)
    }

    /// floor(x * mul / div), cut to its low 64 bits.
    pub fn low(x: u64, mul: u64, div: u64) -> u64 {
        quotient(x, mul, div).1
    }

    /// floor(x * mul / div), or u64::MAX if that does not fit.
    pub fn saturating(x: u64, mul: u64, div: u64) -> u64 {
        match quotient(x, mul, div) {
            (0, low) => low,
            _ => u64::MAX,
        }
    }
}

#[cfg(target_pointer_width = "64")]
pub use wide as native;
#[cfg(target_pointer_width = "32")]
pub use portable as native;

#[cfg(test)]
mod tests {
    use super::*;

    /// xorshift64*: the same numbers every run.
    struct Numbers(u64);
    impl Numbers {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        /// Numbers of every size: a random number of low bits.
        fn sized(&mut self) -> u64 {
            let bits = self.next() % 65;
            if bits == 64 { self.next() } else { self.next() & ((1u64 << bits) - 1) }
        }
    }

    fn same(x: u64, mul: u64, div: u64) {
        assert_eq!(portable::low(x, mul, div), wide::low(x, mul, div), "low: {x} * {mul} / {div}");
        assert_eq!(portable::saturating(x, mul, div), wide::saturating(x, mul, div), "saturating: {x} * {mul} / {div}");
        let exact = u128::from(x) * u128::from(mul) / u128::from(div);
        assert_eq!(portable::quotient(x, mul, div), ((exact >> 64) as u64, exact as u64), "quotient: {x} * {mul} / {div}");
    }

    const NANOS: u64 = 1_000_000_000;
    /// Counter rates the kernels meet: AArch64's generic timer (24 MHz,
    /// 19.2 MHz, 1 GHz), RISC-V's (10 MHz), TSCs (2-5 GHz, odd ones),
    /// and past 18 GHz, where `r * mul` no longer fits.
    const RATES: [u64; 12] = [
        1,
        10_000_000,
        19_200_000,
        24_000_000,
        NANOS,
        2_400_000_000,
        2_904_123_457,
        4_999_999_999,
        18_446_744_073,
        18_446_744_074,
        100_000_000_000,
        u64::MAX,
    ];

    #[test]
    fn the_clocks_conversions_are_the_u128_ones() {
        let mut n = Numbers(0x9E37_79B9_7F4A_7C15);
        let edges = [0, 1, 2, NANOS - 1, NANOS, NANOS + 1, u64::from(u32::MAX), 1 << 32, (1 << 63) - 1, 1 << 63, u64::MAX - 1, u64::MAX];
        for &hz in &RATES {
            for &x in &edges {
                // monotonic: steps to nanoseconds; counter_at: back.
                same(x, NANOS, hz);
                same(x, hz, NANOS);
            }
            for _ in 0..20_000 {
                let x = n.sized();
                same(x, NANOS, hz);
                same(x, hz, NANOS);
            }
        }
    }

    #[test]
    fn any_numbers_give_the_u128_answer() {
        let mut n = Numbers(0x0123_4567_89AB_CDEF);
        let edges = [0, 1, 2, 3, 0xFFFF_FFFF, 1 << 32, (1 << 32) + 1, 1 << 63, u64::MAX - 1, u64::MAX];
        for &x in &edges {
            for &mul in &edges {
                for &div in edges.iter().filter(|&&d| d != 0) {
                    same(x, mul, div);
                }
            }
        }
        for _ in 0..300_000 {
            let (x, mul, div) = (n.sized(), n.sized(), n.sized().max(1));
            same(x, mul, div);
        }
    }

    #[test]
    fn the_pieces() {
        assert_eq!(portable::widening_mul(u64::MAX, u64::MAX), (u64::MAX - 1, 1));
        assert_eq!(portable::widening_mul(1 << 32, 1 << 32), (1, 0));
        assert_eq!(portable::widening_mul(0xFFFF_FFFF, 0xFFFF_FFFF), (0, 0xFFFF_FFFE_0000_0001));
        assert_eq!(portable::divide_narrow(1, 0, 2), 1 << 63);
        assert_eq!(portable::divide_narrow(u64::MAX - 1, u64::MAX, u64::MAX), u64::MAX);
        assert_eq!(portable::divide_narrow(0, 7, 2), 3);
        // A quotient past 64 bits: cut by `low`, saturated by `saturating`.
        assert_eq!(portable::quotient(u64::MAX, u64::MAX, 1), (u64::MAX - 1, 1));
        assert_eq!(portable::low(u64::MAX, 4, 2), u64::MAX - 1);
        assert_eq!(portable::saturating(u64::MAX, 4, 2), u64::MAX);
        assert_eq!(portable::saturating(u64::MAX, 2, 2), u64::MAX);
        assert_eq!(portable::saturating(u64::MAX / 2, 2, 1), u64::MAX - 1);
    }

    #[test]
    fn native_is_the_u128_formula_here() {
        // The host is 64-bit: clock.rs's arithmetic is the old one.
        assert_eq!(native::low(123_456_789_012, NANOS, 2_400_000_000), wide::low(123_456_789_012, NANOS, 2_400_000_000));
        assert_eq!(native::low as fn(u64, u64, u64) -> u64 as usize, wide::low as fn(u64, u64, u64) -> u64 as usize);
    }
}
