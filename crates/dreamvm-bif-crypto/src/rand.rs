//! `crypto:strong_rand_bytes/1`, `crypto:strong_rand_range/1`,
//! and `crypto:rand_uniform/2` -- cryptographically secure random integers.
//!
//! ## OTP semantics: `strong_rand_bytes/1`
//!
//! ```erlang
//! crypto:strong_rand_bytes(N) -> <<...N bytes...>>
//! ```
//!
//! Returns a binary of exactly N random bytes sourced from the OS CSPRNG.
//! Raises `error:badarg` if N is not a non-negative integer.
//! Raises `error:low_entropy` if the OS entropy source fails (OTP semantics;
//! `lib/crypto/src/crypto.erl:2031-2032`).
//!
//! OTP source: `lib/crypto/src/crypto.erl:strong_rand_bytes/1`
//! C NIF:      `lib/crypto/c_src/rand.c:strong_rand_bytes_nif`
//!             wraps `RAND_priv_bytes` / `RAND_bytes` from OpenSSL.
//!
//! DREAM uses `ring::rand::SystemRandom`, which delegates to the OS
//! entropy source (`/dev/urandom` on Linux, `BCryptGenRandom` on Windows).
//! This is behaviourally equivalent to OTP's `RAND_bytes` for
//! byte-level unpredictability.
//!
//! ## OTP semantics: `strong_rand_range/1` (OTP 29+)
//!
//! ```erlang
//! crypto:strong_rand_range(Range :: pos_integer()) -> N :: non_neg_integer()
//! crypto:strong_rand_range(Range :: binary())      -> N :: binary()
//! ```
//!
//! Returns a uniform random X in `[0, Range)`. When `Range` is a positive
//! integer, returns a non-negative integer. When `Range` is a binary
//! (big-endian unsigned), returns a binary of the same byte-width.
//! Raises `error:badarg` if `Range <= 0` or if `Range` is not a pos_integer()
//! or binary().
//! Raises `error:low_entropy` on OS CSPRNG failure.
//!
//! OTP source: `lib/crypto/src/crypto.erl:strong_rand_range/1`
//! C NIF:      `lib/crypto/c_src/rand.c:strong_rand_range_nif` via OpenSSL
//!             `BN_rand_range`. DREAM uses rejection sampling with `ring`.
//!
//! ## OTP semantics: `rand_uniform/2` (deprecated since OTP 29)
//!
//! ```erlang
//! crypto:rand_uniform(Lo :: integer(), Hi :: integer()) -> X :: integer()
//! crypto:rand_uniform(Lo :: binary(),  Hi :: binary())  -> X :: binary()
//! ```
//!
//! Returns a uniform random X in `[Lo, Hi)`. Raises `error:badarg` if
//! `Lo >= Hi` or if arguments are not valid integers / binaries. Deprecated
//! in OTP 29 in favour of `strong_rand_range(Hi - Lo) + Lo`, but still
//! exported and widely used by older code (SSH key exchange, older
//! Phoenix/Plug versions).
//!
//! OTP source: `lib/crypto/src/crypto.erl:rand_uniform/2`
//! (pure Erlang wrapper around `rand_uniform_nif/2`, which calls
//! OpenSSL `BN_rand_range` on the interval [Lo, Hi)).
//!
//! ## Backend: rejection sampling
//!
//! OpenSSL `BN_rand_range` generates a uniform random integer in [0, N) using
//! the "top two bits set" method + rejection loop. DREAM replicates this with
//! `ring::rand::SystemRandom`: generate enough random bytes to hold the
//! candidate (same byte-width as N), mask to the required bit-length, then
//! reject-and-retry until the candidate is in range. This is the standard
//! constant-time-free approach, identical in distribution to OpenSSL's.

use std::sync::OnceLock;

use num_bigint::BigUint;
use num_traits::Zero;
use ring::rand::{SecureRandom, SystemRandom};

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Cached atoms
// ---------------------------------------------------------------------------

fn atom_badarg() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"badarg").expect("badarg is valid ASCII"))
}

/// `low_entropy` -- raised when the OS CSPRNG fails to produce bytes.
///
/// OTP: `crypto:strong_rand_bytes/1` converts the NIF's `false` return into
/// `erlang:error(low_entropy)` (`lib/crypto/src/crypto.erl:2031-2032`). The
/// NIF itself only raises `badarg` for invalid arguments (non-uint, >INT_MAX),
/// never for entropy failure (`lib/crypto/c_src/rand.c`).
fn atom_low_entropy() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"low_entropy").expect("low_entropy is valid ASCII"))
}

// ---------------------------------------------------------------------------
// Shared SystemRandom instance
// ---------------------------------------------------------------------------

pub(crate) fn system_random() -> &'static SystemRandom {
    static RNG: OnceLock<SystemRandom> = OnceLock::new();
    RNG.get_or_init(SystemRandom::new)
}

// ---------------------------------------------------------------------------
// Core: uniform random in [0, bound)
//
// Rejection sampling: generate a candidate of the same byte-width as `bound`,
// mask the top bits to the bound's bit-length so the candidate cannot overflow
// on the first comparison, then loop if candidate >= bound. Expected trials = 2
// (50% acceptance rate on average; worst case for prime-sized bounds ~50%,
// better for power-of-two bounds). Mirrors OpenSSL BN_rand_range behaviour.
// ---------------------------------------------------------------------------

fn rand_below(bound: &BigUint) -> Result<BigUint, Exception> {
    let rng = system_random();
    let byte_len = (bound.bits() as usize).div_ceil(8);
    if byte_len == 0 {
        // bound == 0: caller must have checked
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let bit_mask_byte: u8 = {
        let extra_bits = (byte_len * 8) - bound.bits() as usize;
        0xffu8 >> extra_bits
    };
    let mut buf = vec![0u8; byte_len];
    loop {
        rng.fill(&mut buf)
            .map_err(|_| Exception::error(Term::atom(atom_low_entropy().clone())))?;
        // Mask the top byte so candidate is always <= bound in bit-length
        // (avoids ~half of the rejections for non-power-of-two bounds).
        buf[0] &= bit_mask_byte;
        let candidate = BigUint::from_bytes_be(&buf);
        if &candidate < bound {
            return Ok(candidate);
        }
    }
}

// ---------------------------------------------------------------------------
// BIF: strong_rand_bytes/1
// ---------------------------------------------------------------------------

/// `crypto:strong_rand_bytes(N) -> binary()`
///
/// Returns a binary of N random bytes sourced from the OS CSPRNG.
///
/// OTP source: `lib/crypto/src/crypto.erl:strong_rand_bytes/1`
/// C NIF:      `lib/crypto/c_src/rand.c:strong_rand_bytes_nif`
///
/// Raises `error:badarg` if N is not a non-negative integer or is negative.
#[dreamvm_bif_macro::bif(module = "crypto", name = "strong_rand_bytes", arity = 1, cost = 10)]
pub fn bif_strong_rand_bytes_1(n: Term) -> Result<Term, Exception> {
    let len = match n.view() {
        ReprView::Int(i) if i >= 0 => i as usize,
        _ => {
            let atom = atom_badarg().clone();
            return Err(Exception::error(Term::atom(atom)));
        }
    };

    let rng = system_random();
    let mut buf = vec![0u8; len];
    rng.fill(&mut buf).map_err(|_| {
        // ring::error::Unspecified -- OS entropy source failed. OTP raises
        // error:low_entropy (not badarg) for this path.
        // OTP source: lib/crypto/src/crypto.erl:2031-2032.
        let atom = atom_low_entropy().clone();
        Exception::error(Term::atom(atom))
    })?;

    Ok(Term::binary(buf))
}

// ---------------------------------------------------------------------------
// BIF: strong_rand_range/1 (OTP 29+)
// ---------------------------------------------------------------------------

/// `crypto:strong_rand_range(Range) -> N`
///
/// Returns a uniform random N in [0, Range).
///
/// - When Range is a `pos_integer()`, returns a `non_neg_integer()`.
/// - When Range is a `binary()` (big-endian unsigned), returns a binary of
///   the same byte-width. (OTP preserves the byte-width of the input binary.)
///
/// Raises `error:badarg` if Range <= 0, not an integer, or not a binary.
/// Raises `error:low_entropy` on OS CSPRNG failure.
///
/// OTP source: `lib/crypto/src/crypto.erl:strong_rand_range/1`
/// C NIF:      `lib/crypto/c_src/rand.c:strong_rand_range_nif`
#[dreamvm_bif_macro::bif(module = "crypto", name = "strong_rand_range", arity = 1, cost = 15)]
pub fn bif_strong_rand_range_1(range: Term) -> Result<Term, Exception> {
    match range.view() {
        ReprView::Int(n) if n > 0 => {
            let bound = BigUint::from(n as u64);
            let result = rand_below(&bound)?;
            // Return integer.
            let bytes = result.to_bytes_be();
            if bytes.is_empty() {
                Ok(Term::int(0))
            } else {
                // OTP returns an integer here (the integer form was given).
                let n_big = num_bigint::BigInt::from_bytes_be(num_bigint::Sign::Plus, &bytes);
                Ok(Term::bigint_or_int(n_big))
            }
        }
        ReprView::BigInt(b) => {
            // Bignum integer: must be positive.
            let (sign, _) = b.to_u32_digits();
            if sign == num_bigint::Sign::Minus {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            let bound = BigUint::from_bytes_be(&b.to_bytes_be().1);
            if bound.is_zero() {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            let result = rand_below(&bound)?;
            let result_big = num_bigint::BigInt::from(result);
            Ok(Term::bigint_or_int(result_big))
        }
        ReprView::Binary(b) => {
            // Binary form: OTP passes the binary directly as the range.
            // The result is a binary of the same byte-width.
            let byte_len = b.len();
            let bound = BigUint::from_bytes_be(b);
            if bound.is_zero() {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            let result = rand_below(&bound)?;
            // Pad result to the same byte-width as the input binary.
            let mut result_bytes = result.to_bytes_be();
            while result_bytes.len() < byte_len {
                result_bytes.insert(0, 0);
            }
            Ok(Term::binary(result_bytes))
        }
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

// ---------------------------------------------------------------------------
// BIF: rand_uniform/2 (deprecated since OTP 29, still exported)
// ---------------------------------------------------------------------------

/// `crypto:rand_uniform(Lo, Hi) -> X`
///
/// Returns a uniform random X in [Lo, Hi). Both Lo and Hi must be the same
/// type: either both integers or both binaries (big-endian unsigned in
/// OTP's `mpint` wire format: `<<Len:32/big, Bytes/binary>>`).
///
/// - Integer form: `rand_uniform(Lo, Hi)` where both are integers.
///   Raises `error:badarg` if `Lo >= Hi`.
/// - Binary mpint form: `rand_uniform(LoBin, HiBin)` where both are mpints.
///   Returns an mpint binary. The OTP NIF returns mpints; the pure-Erlang
///   wrapper converts to/from integer and handles the negative-Lo case.
///
/// DREAM implements the integer form directly (same semantics as the OTP
/// pure-Erlang wrapper) and the binary mpint form (same as the NIF). A caller
/// passing raw `key_integer()` binaries (not mpints) should use
/// `strong_rand_range` instead.
///
/// Raises `error:badarg` if Lo >= Hi or arguments are the wrong type.
/// Raises `error:low_entropy` on OS CSPRNG failure.
///
/// OTP source: `lib/crypto/src/crypto.erl:rand_uniform/2`
/// (deprecated in OTP 29 in favour of `strong_rand_range`).
#[dreamvm_bif_macro::bif(module = "crypto", name = "rand_uniform", arity = 2, cost = 15)]
pub fn bif_rand_uniform_2(lo_term: Term, hi_term: Term) -> Result<Term, Exception> {
    match (lo_term.view(), hi_term.view()) {
        // Integer form: both integers (small or bigint).
        (ReprView::Int(lo), ReprView::Int(hi)) => rand_uniform_integers(lo, hi),
        (ReprView::Int(lo), _) => {
            // hi might be a bigint
            if let ReprView::BigInt(hi_big) = hi_term.view() {
                let hi_i = bigint_to_i128(hi_big).ok_or_else(badarg_err)?;
                rand_uniform_integers(lo, hi_i as i64)
            } else {
                Err(badarg_err())
            }
        }
        (_, ReprView::Int(hi)) => {
            if let ReprView::BigInt(lo_big) = lo_term.view() {
                let lo_i = bigint_to_i128(lo_big).ok_or_else(badarg_err)?;
                rand_uniform_integers(lo_i as i64, hi)
            } else {
                Err(badarg_err())
            }
        }
        (ReprView::BigInt(lo_big), ReprView::BigInt(hi_big)) => {
            // Both bignums: convert to BigInt arithmetic.
            let lo_bi =
                num_bigint::BigInt::from_bytes_be(sign_of_bigint(lo_big), &lo_big.to_bytes_be().1);
            let hi_bi =
                num_bigint::BigInt::from_bytes_be(sign_of_bigint(hi_big), &hi_big.to_bytes_be().1);
            if lo_bi >= hi_bi {
                return Err(badarg_err());
            }
            let range_uint = (hi_bi - &lo_bi).to_biguint().expect("positive range");
            let offset = rand_below(&range_uint)?;
            let offset_bi = num_bigint::BigInt::from(offset);
            let result = offset_bi + lo_bi;
            Ok(Term::bigint_or_int(result))
        }
        // Binary mpint form: <<Len:32/big, Bytes/binary>>
        (ReprView::Binary(lo_b), ReprView::Binary(hi_b)) => rand_uniform_mpint(lo_b, hi_b),
        _ => Err(badarg_err()),
    }
}

// ---------------------------------------------------------------------------
// Helpers for rand_uniform
// ---------------------------------------------------------------------------

fn badarg_err() -> Exception {
    Exception::error(Term::atom(atom_badarg().clone()))
}

fn bigint_to_i128(b: &num_bigint::BigInt) -> Option<i128> {
    use num_traits::ToPrimitive;
    b.to_i128()
}

fn sign_of_bigint(b: &num_bigint::BigInt) -> num_bigint::Sign {
    let (sign, _) = b.to_u32_digits();
    sign
}

/// Integer form of rand_uniform: [lo, hi) where lo, hi are i64.
///
/// OTP handles negative lo by computing rand_uniform_pos(0, hi - lo) + lo.
/// That is exactly what this function does -- compute a range of (hi - lo),
/// generate a random in [0, range), then add lo.
fn rand_uniform_integers(lo: i64, hi: i64) -> Result<Term, Exception> {
    if lo >= hi {
        return Err(badarg_err());
    }
    // Range = hi - lo (always positive, fits u64 since i64 range is 2^63-1).
    // Use i128 to handle lo = i64::MIN, hi = i64::MAX without overflow.
    let range = (hi as i128 - lo as i128) as u64;
    let bound = BigUint::from(range);
    let offset = rand_below(&bound)?;
    // offset fits in u64 (< range); lo + offset fits in i128.
    let result_i128 = lo as i128 + offset.to_u64_digits().first().copied().unwrap_or(0) as i128;
    let result_bi = num_bigint::BigInt::from(result_i128);
    Ok(Term::bigint_or_int(result_bi))
}

/// Binary mpint form of rand_uniform: both Lo and Hi are mpints.
///
/// An OTP mpint is `<<Len:32/big-unsigned, Bytes/binary>>` where Bytes is the
/// two's-complement big-endian signed integer. The pure-Erlang `rand_uniform/2`
/// wraps the NIF, which takes mpints and returns an mpint.
///
/// DREAM decodes Lo and Hi from mpint to BigInt, computes the range, generates
/// a random offset, encodes the result back as an mpint, and then applies the
/// same sign-extension OTP applies to the result
/// (`lib/crypto/src/crypto.erl:2062-2066`).
fn rand_uniform_mpint(lo_b: &[u8], hi_b: &[u8]) -> Result<Term, Exception> {
    let lo_bi = decode_mpint(lo_b)?;
    let hi_bi = decode_mpint(hi_b)?;
    if lo_bi >= hi_bi {
        return Err(badarg_err());
    }
    let range_uint = (hi_bi.clone() - &lo_bi)
        .to_biguint()
        .expect("positive range");
    let offset = rand_below(&range_uint)?;
    let result_bi = lo_bi + num_bigint::BigInt::from(offset);
    // Encode as mpint, then apply the same fix OTP applies to the NIF result:
    // if the most-significant byte of the unsigned result has the high bit set,
    // prepend a 0x00 sign byte and bump the length field by 1.
    // Treat as unsigned big-endian for the mpint encoding.
    let unsigned_bytes = result_bi
        .to_biguint()
        .map(|u| u.to_bytes_be())
        .unwrap_or_default();
    let len = unsigned_bytes.len() as u32;
    let mut mpint = Vec::with_capacity(4 + unsigned_bytes.len() + 1);
    if unsigned_bytes.first().is_some_and(|&b| b > 0x7f) {
        // High bit set: prepend 0 byte (positive sign extension), bump len.
        mpint.extend_from_slice(&(len + 1).to_be_bytes());
        mpint.push(0x00);
    } else {
        mpint.extend_from_slice(&len.to_be_bytes());
    }
    mpint.extend_from_slice(&unsigned_bytes);
    Ok(Term::binary(mpint))
}

/// Decode an OTP mpint (`<<Len:32/big, Bytes/binary>>`) to a BigInt.
fn decode_mpint(b: &[u8]) -> Result<num_bigint::BigInt, Exception> {
    if b.len() < 4 {
        return Err(badarg_err());
    }
    let len = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
    if b.len() != 4 + len {
        return Err(badarg_err());
    }
    let bytes = &b[4..];
    // Two's complement big-endian: interpret as BigInt signed.
    Ok(num_bigint::BigInt::from_signed_bytes_be(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---------------------------------------------------------------------------
    // strong_rand_bytes
    // ---------------------------------------------------------------------------

    #[test]
    fn strong_rand_bytes_returns_correct_length() {
        for n in [0usize, 1, 16, 32, 64, 256] {
            let result = bif_strong_rand_bytes_1_inner(Term::int(n as i64)).expect("ok");
            match result.view() {
                ReprView::Binary(b) => assert_eq!(b.len(), n, "len {n}"),
                _ => panic!("expected binary for n={n}"),
            }
        }
    }

    #[test]
    fn strong_rand_bytes_negative_n_raises_badarg() {
        assert!(bif_strong_rand_bytes_1_inner(Term::int(-1)).is_err());
    }

    // ---------------------------------------------------------------------------
    // strong_rand_range
    // ---------------------------------------------------------------------------

    /// `strong_rand_range(N)` returns an integer in [0, N).
    #[test]
    fn strong_rand_range_integer_in_bounds() {
        // OTP 29.0.1 contract: 0 <= result < Range.
        for n in [1i64, 2, 10, 100, 1_000_000, i64::MAX] {
            let result = bif_strong_rand_range_1_inner(Term::int(n))
                .unwrap_or_else(|e| panic!("range({n}) failed: {e:?}"));
            let v = match result.view() {
                ReprView::Int(i) => i,
                ReprView::BigInt(b) => {
                    use num_traits::ToPrimitive;
                    b.to_i64().unwrap_or(0)
                }
                other => panic!("expected integer, got {other:?}"),
            };
            assert!(
                v >= 0 && v < n,
                "strong_rand_range({n}) = {v}, expected [0, {n})"
            );
        }
    }

    /// `strong_rand_range(0)` raises `error:badarg` (Range must be > 0).
    #[test]
    fn strong_rand_range_zero_raises_badarg() {
        let err =
            bif_strong_rand_range_1_inner(Term::int(0)).expect_err("range 0 must raise badarg");
        assert_eq!(err.class, dreamvm_error::Class::Error);
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "expected badarg, got {:?}",
            err.value
        );
    }

    /// Negative Range raises `error:badarg`.
    #[test]
    fn strong_rand_range_negative_raises_badarg() {
        assert!(bif_strong_rand_range_1_inner(Term::int(-1)).is_err());
    }

    /// Binary form: result is a binary of the same byte-width, in [0, Range).
    #[test]
    fn strong_rand_range_binary_in_bounds() {
        // Range = <<0, 100>> = 100 big-endian (2 bytes).
        let range_bin = Term::binary(vec![0x00, 100]);
        let result = bif_strong_rand_range_1_inner(range_bin).expect("binary range ok");
        match result.view() {
            ReprView::Binary(b) => {
                assert_eq!(b.len(), 2, "byte-width preserved");
                let val = u16::from_be_bytes([b[0], b[1]]);
                assert!(val < 100, "0 <= {val} < 100");
            }
            other => panic!("expected binary, got {other:?}"),
        }
    }

    // ---------------------------------------------------------------------------
    // rand_uniform -- integer form
    // ---------------------------------------------------------------------------

    /// Basic bounds check: rand_uniform(lo, hi) -> lo <= X < hi.
    #[test]
    fn rand_uniform_integer_in_bounds() {
        let cases: &[(i64, i64)] = &[
            (0, 1),
            (0, 10),
            (5, 15),
            (-10, 10),
            (-100, -1),
            (0, 1_000_000),
        ];
        for (lo, hi) in cases {
            let result = bif_rand_uniform_2_inner(Term::int(*lo), Term::int(*hi))
                .unwrap_or_else(|e| panic!("rand_uniform({lo}, {hi}) failed: {e:?}"));
            let v = match result.view() {
                ReprView::Int(i) => i,
                ReprView::BigInt(b) => {
                    use num_traits::ToPrimitive;
                    b.to_i64().unwrap_or(0)
                }
                other => panic!("expected integer, got {other:?}"),
            };
            assert!(
                v >= *lo && v < *hi,
                "rand_uniform({lo}, {hi}) = {v}, expected [{lo}, {hi})"
            );
        }
    }

    /// `rand_uniform(lo, hi)` where lo >= hi raises `error:badarg`.
    /// OTP: `rand_uniform_pos(From, To) when From >= To -> error(badarg)`.
    #[test]
    fn rand_uniform_lo_ge_hi_raises_badarg() {
        assert!(
            bif_rand_uniform_2_inner(Term::int(10), Term::int(5)).is_err(),
            "lo > hi"
        );
        assert!(
            bif_rand_uniform_2_inner(Term::int(5), Term::int(5)).is_err(),
            "lo == hi"
        );
    }

    /// `rand_uniform(lo, hi)` with lo == 0 and hi == 1 always returns 0.
    #[test]
    fn rand_uniform_0_1_always_zero() {
        for _ in 0..20 {
            let result = bif_rand_uniform_2_inner(Term::int(0), Term::int(1)).expect("0,1 ok");
            match result.view() {
                ReprView::Int(0) => {}
                other => panic!("expected 0, got {other:?}"),
            }
        }
    }

    /// Binary mpint form: rand_uniform(LoBin, HiBin) returns an mpint binary.
    /// OTP probed: rand_uniform(mpint(0), mpint(100)) returns an mpint in [0, 100).
    #[test]
    fn rand_uniform_mpint_in_bounds() {
        // mpint(0) = <<0:32>> (empty payload, length 0)
        let lo_mpint = Term::binary(vec![0x00, 0x00, 0x00, 0x00]);
        // mpint(100) = <<0:32, _len, ...>> -- encode: 100 = 0x64, 1 byte, no sign.
        // mpint_pos(100): Bin = [0x64], MSB = 0x64 < 0x80, so <<1:32, 0x64>>.
        let hi_mpint = Term::binary(vec![0x00, 0x00, 0x00, 0x01, 0x64]);
        let result = bif_rand_uniform_2_inner(lo_mpint, hi_mpint).expect("mpint rand_uniform ok");
        match result.view() {
            ReprView::Binary(b) => {
                // Must be a valid mpint: at least 4 bytes.
                assert!(b.len() >= 4, "mpint must have 4-byte header");
                let len = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
                assert_eq!(b.len(), 4 + len, "mpint length field consistent");
                // Decode value and check it is in [0, 100).
                let val = if len == 0 {
                    0u64
                } else {
                    let mut v = 0u64;
                    for &byte in &b[4..] {
                        v = (v << 8) | byte as u64;
                    }
                    v
                };
                assert!(val < 100, "mpint rand_uniform value {val} not in [0, 100)");
            }
            other => panic!("expected binary (mpint), got {other:?}"),
        }
    }
}
