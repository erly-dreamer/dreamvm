//! Small numeric helpers shared by `arith` and `bitwise`.
//!
//! Kept crate-local so it cannot accidentally become public API: the
//! integer/bignum split is a `Term` internal, and BIF callers should use
//! `Term::is_integer` / `Term::int` / `Term::bigint` at the public surface.

use dreamvm_term::{ReprView, Term};
use num_bigint::BigInt as NumBigInt;

/// Extract a `Term`'s integer value as a `NumBigInt`, or `None` if the
/// term is not an integer.
///
/// Accepts both `Repr::Int(i64)` (small integers) and `Repr::BigInt`
/// (bignums); every other variant is `None`. Used by every numeric BIF
/// that needs to operate uniformly over the small/big representation
/// split -- the arithmetic family (`+`, `-`, `*`, `div`, `rem`) and the
/// bitwise family (`band`, `bor`, `bxor`, `bsl`, `bsr`, `bnot`).
#[inline]
pub(crate) fn as_bigint(t: &Term) -> Option<NumBigInt> {
    match t.view() {
        ReprView::Int(n) => Some(NumBigInt::from(n)),
        ReprView::BigInt(n) => Some((*n).clone()),
        _ => None,
    }
}
