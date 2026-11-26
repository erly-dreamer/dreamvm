//! Arbitrary-precision integer, wire-compatible with `num-bigint`'s
//! `BigInt` serde representation.
//!
//! Gleam stores integer literals and bit-array sizes as `num_bigint::BigInt`.
//! That crate's serde impl is a documented-stable two-element tuple:
//!
//! ```text
//! (sign: i8, magnitude: Vec<u32>)
//! ```
//!
//! where `sign` is `-1`, `0`, or `1` and `magnitude` holds base-2^32 digits
//! least-significant first (`num-bigint`'s `src/bigint/serde.rs` and
//! `src/biguint/serde.rs`, both carrying an explicit "do not change the
//! serialization format" comment). Mirroring the tuple rather than depending
//! on `num-bigint` keeps this crate's dependency set to serde + bitcode +
//! thiserror.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Sign of a [`BigInt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Sign {
    /// The value is negative.
    Minus,
    /// The value is exactly zero.
    NoSign,
    /// The value is positive.
    Plus,
}

/// An arbitrary-precision signed integer.
///
/// Held as a sign plus base-2^32 magnitude digits, least-significant first,
/// exactly as `num-bigint` writes them. This is a *wire mirror*: the sign
/// and magnitude surface as written, so a hand-built non-canonical state
/// (say `NoSign` over a nonzero magnitude) is preserved byte for byte
/// rather than silently rewritten the way `num_bigint::BigInt::from_biguint`
/// rewrites it. Real Gleam caches only ever carry the canonical form, where
/// zero is `(NoSign, [])`.
///
/// Numeric views are sign-driven, so every state answers consistently:
/// a `NoSign` value is zero for [`Display`](std::fmt::Display) and
/// [`BigInt::to_i64`] regardless of what magnitude digits ride along.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BigInt {
    sign: Sign,
    magnitude: Vec<u32>,
}

impl BigInt {
    /// Construct from a sign and base-2^32 magnitude digits (least
    /// significant first).
    #[must_use]
    pub fn new(sign: Sign, magnitude: Vec<u32>) -> Self {
        Self { sign, magnitude }
    }

    /// The sign of the value.
    #[must_use]
    pub fn sign(&self) -> Sign {
        self.sign
    }

    /// The magnitude digits, base 2^32, least significant first.
    #[must_use]
    pub fn magnitude(&self) -> &[u32] {
        &self.magnitude
    }

    /// The value as an `i64`, or `None` if it does not fit.
    #[must_use]
    pub fn to_i64(&self) -> Option<i64> {
        // The sign decides the value: `NoSign` is zero, whatever
        // magnitude digits ride along, matching the `Display` view.
        if self.sign == Sign::NoSign {
            return Some(0);
        }
        let mut value: u128 = 0;
        for (index, digit) in self.magnitude.iter().enumerate() {
            if index >= 4 {
                if *digit != 0 {
                    return None;
                }
                continue;
            }
            value |= u128::from(*digit) << (32 * index);
        }
        match self.sign {
            Sign::Minus => i64::try_from(value)
                .ok()
                .and_then(i64::checked_neg)
                .or_else(|| (value == 1 << 63).then_some(i64::MIN)),
            Sign::NoSign => Some(0),
            Sign::Plus => i64::try_from(value).ok(),
        }
    }
}

impl std::fmt::Display for BigInt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The sign decides the value: `NoSign` is zero, so it renders "0"
        // (and converts to `Some(0)` in `to_i64`) whatever magnitude
        // digits were stored with it. Rendering those digits would make
        // the two numeric views of the same state disagree.
        if self.sign == Sign::NoSign {
            return f.write_str("0");
        }

        // Repeated division of the base-2^32 magnitude by 10^9, collecting
        // nine decimal digits per pass.
        const CHUNK: u64 = 1_000_000_000;

        let mut digits: Vec<u32> = self.magnitude.clone();
        while digits.last() == Some(&0) {
            let _ = digits.pop();
        }
        if digits.is_empty() {
            return f.write_str("0");
        }

        // Both narrowing casts below are exact, not truncating:
        //
        // - `remainder` is a remainder mod CHUNK, so it is under 10^9.
        // - `current` is at most `(CHUNK - 1) * 2^32 + (2^32 - 1)`, which
        //   is `CHUNK * 2^32 - 1`, so `current / CHUNK` is at most
        //   `2^32 - 1`. The bound is tight -- it is reached exactly when
        //   every limb is `u32::MAX` -- which is why it is spelled out
        //   rather than left to a saturating fallback that would silently
        //   fabricate a digit if the reasoning were wrong.
        let mut chunks: Vec<u32> = Vec::new();
        while !digits.is_empty() {
            let mut remainder: u64 = 0;
            for digit in digits.iter_mut().rev() {
                let current = (remainder << 32) | u64::from(*digit);
                #[allow(clippy::cast_possible_truncation)]
                {
                    *digit = (current / CHUNK) as u32;
                }
                remainder = current % CHUNK;
            }
            #[allow(clippy::cast_possible_truncation)]
            chunks.push(remainder as u32);
            while digits.last() == Some(&0) {
                let _ = digits.pop();
            }
        }

        if self.sign == Sign::Minus {
            f.write_str("-")?;
        }
        // The most significant chunk is written without zero padding; the
        // rest are exactly nine digits each.
        let mut chunks = chunks.into_iter().rev();
        match chunks.next() {
            Some(first) => write!(f, "{first}")?,
            None => return f.write_str("0"),
        }
        for chunk in chunks {
            write!(f, "{chunk:09}")?;
        }
        Ok(())
    }
}

impl Serialize for BigInt {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let sign: i8 = match self.sign {
            Sign::Minus => -1,
            Sign::NoSign => 0,
            Sign::Plus => 1,
        };
        (sign, &self.magnitude).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for BigInt {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (sign, magnitude) = <(i8, Vec<u32>)>::deserialize(deserializer)?;
        let sign = match sign {
            -1 => Sign::Minus,
            0 => Sign::NoSign,
            1 => Sign::Plus,
            other => {
                return Err(serde::de::Error::custom(format!(
                    "BigInt sign must be -1, 0, or 1, got {other}"
                )));
            }
        };
        Ok(Self { sign, magnitude })
    }
}
