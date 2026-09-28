//! Small numeric helpers shared by `arith` and `bitwise`.
//!
//! Kept crate-local so it cannot accidentally become public API: the
//! integer/bignum split is a `Term` internal, and BIF callers should use
//! `Term::is_integer` / `Term::int` / `Term::bigint` at the public surface.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use num_bigint::BigInt as NumBigInt;

/// OTP's maximum representable bignum magnitude, measured as the bit length
/// of `erlang:system_info(max_integer)`. On 64-bit BEAM (every OTP the
/// `mise.toml` pin covers) `max_integer` is `2^4_194_240 - 1`, i.e.
/// 65,535 64-bit digits. Any integer-result BIF whose result magnitude
/// exceeds this raises `error:system_limit` instead of producing an
/// unrepresentable value.
///
/// OTP source: `erts/emulator/beam/erl_term.h` (`BIG_ARITY_MAX`) and
/// `erts/emulator/beam/big.h` (`ErtsDigit`, `D_EXP`),
/// `erts/emulator/beam/erl_arith.c` (`erts_bxor`/`erts_bnot` set
/// `freason = SYSTEM_LIMIT` when the result overflows the bignum capacity).
/// The `bxor` path was fixed in OTP 29.0.5 (`6f14f3bc50`): it previously
/// returned the internal `[]` sentinel instead of raising.
pub(crate) const MAX_BIGNUM_BITS: u64 = 65_535 * 64;

/// Extract a `Term`'s integer value as a `NumBigInt`, or `None` if the
/// term is not an integer.
///
/// Accepts both `Repr::Int(i64)` (small integers) and `Repr::BigInt`
/// (bignums); every other variant is `None`. Used by every numeric BIF
/// that needs to operate uniformly over the small/big representation
/// split -- the arithmetic family (`+`, `-`, `*`, `div`, `rem`) and the
/// bitwise family (`band`, `bor`, `bxor`, `bsl`, `bsr`, `bnot`).
#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn as_bigint(t: &Term) -> Option<NumBigInt> {
    match t.view() {
        ReprView::Int(n) => Some(NumBigInt::from(n)),
        ReprView::BigInt(n) => Some((*n).clone()),
        _ => None,
    }
}
