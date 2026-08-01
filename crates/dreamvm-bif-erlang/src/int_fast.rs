//! Small-integer (`Int op Int`) fast path for `gc_bif`/`bif` dispatch.
//!
//! `fib`, `sieve`, bit-syntax field masking, and every integer-bound workload
//! route their `+`/`-`/`*`, `div`/`rem`, the six comparisons, and the bitwise
//! `band`/`bor`/`bxor` through the generic BIF table:
//! `op_gc_bif2` builds a `[Term; 2]` slice, makes an indirect `fn(&[Term])`
//! call, and the `#[bif]` shim clones each arg a second time out of the slice
//! (see the dispatch-loop profile, rank #3). For the overwhelmingly common
//! `Int(i64) op Int(i64)` case none of that is needed.
//!
//! This module is the single source of truth for the inlined `Int,Int`
//! evaluation. [`IntFastOp::eval`] reproduces the `(Repr::Int, Repr::Int)`
//! arm of the corresponding BIF body exactly: same `checked_*`
//! overflow-to-bignum promotion, same div/rem zero -> `badarith`, same
//! truncation and i64::MIN edge cases, same total-order comparison (two small
//! integers compare numerically under both `=:=`/`==` and the ordering ops).
//! The interpreter's `op_gc_bif*` arms consult [`BifTable::int_fast_op`] and,
//! when both operands are `Repr::Int`, call [`IntFastOp::eval`] instead of
//! `dispatch`. Anything else (float, bignum, non-number, mixed types) falls
//! through to the unchanged generic path.
//!
//! Because the fast path is a verbatim copy of the BIF body's `Int,Int` arm,
//! its results are provably identical to the generic path; the existing
//! `.beam` arithmetic/comparison fixtures are the proof and a fast-path
//! parity test pins the overflow, div-by-zero, and i64::MIN cases.

use dreamvm_error::Exception;
use dreamvm_term::Term;
use num_bigint::BigInt as NumBigInt;

use crate::cmp::bool_term;

/// The arithmetic / comparison BIFs that have a trivial, provably-identical
/// `Int(i64) op Int(i64)` inline form.
///
/// Only the binary operators that `fib`/`sieve`, bit-syntax field masking, and
/// similar integer workloads hit are listed. Unary ops, the float-only ops, and
/// the SHIFTS (`bsl`/`bsr` -- unbounded growth / direction flip) keep the
/// generic path. Each variant's [`IntFastOp::eval`] arm mirrors the matching
/// `#[bif]` body's `(Repr::Int, Repr::Int)` case exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntFastOp {
    /// `erlang:+/2`
    Add,
    /// `erlang:-/2`
    Sub,
    /// `erlang:*/2`
    Mul,
    /// `erlang:div/2`
    Div,
    /// `erlang:rem/2`
    Rem,
    /// `erlang:</2`
    Lt,
    /// `erlang:>/2`
    Gt,
    /// `erlang:=</2`
    Le,
    /// `erlang:>=/2`
    Ge,
    /// `erlang:==/2` (numeric equality; for two ints == exact equality)
    Eq,
    /// `erlang:=:=/2`
    ExactEq,
    /// `erlang:/=/2`
    Ne,
    /// `erlang:=/=/2`
    ExactNe,
    /// `erlang:band/2` (bitwise AND)
    Band,
    /// `erlang:bor/2` (bitwise OR)
    Bor,
    /// `erlang:bxor/2` (bitwise XOR)
    Bxor,
}

impl IntFastOp {
    /// Classify an MFA into an [`IntFastOp`], if it has an int-int fast form.
    ///
    /// Used at [`BifTable`](crate::BifTable) construction time to build the
    /// per-`BifRef` side table; never called on the hot path.
    pub(crate) fn classify(module: &str, function: &str, arity: u32) -> Option<Self> {
        if module != "erlang" || arity != 2 {
            return None;
        }
        Some(match function {
            "+" => Self::Add,
            "-" => Self::Sub,
            "*" => Self::Mul,
            "div" => Self::Div,
            "rem" => Self::Rem,
            "<" => Self::Lt,
            ">" => Self::Gt,
            "=<" => Self::Le,
            ">=" => Self::Ge,
            "==" => Self::Eq,
            "=:=" => Self::ExactEq,
            "/=" => Self::Ne,
            "=/=" => Self::ExactNe,
            // Bitwise AND/OR/XOR of two small integers stays in i64 and boxes to
            // a bignum via `Term::from` exactly as the `#[bif]` body does, so
            // they take the fast path. The SHIFTS (`bsl`/`bsr`) are deliberately
            // excluded: a left shift can grow without bound (OTP `system_limit`)
            // and a negative count flips direction, so they keep the generic
            // `shift()` path with its bignum + limit handling.
            "band" => Self::Band,
            "bor" => Self::Bor,
            "bxor" => Self::Bxor,
            _ => return None,
        })
    }

    /// Evaluate `x <op> y` for two small integers.
    ///
    /// A verbatim copy of the `(Repr::Int(x), Repr::Int(y))` arm of the
    /// corresponding `#[bif]` body (`arith.rs` / `cmp.rs`):
    ///
    /// - `+`/`-`/`*`: `checked_*` with overflow -> `Term::bigint_or_int`
    ///   bignum promotion (OTP's `IS_SSMALL` demotion semantics).
    /// - `div`/`rem`: `y == 0` raises `error:badarith`; `checked_*` with the
    ///   `i64::MIN`/`-1` overflow case promoted to bignum (OTP `intdiv_2`/
    ///   `rem_2`).
    /// - comparisons: direct `i64` compare. Two small integers are equal under
    ///   `==` iff equal under `=:=` (no float coercion in play), and their
    ///   total-term order is their numeric order, so all six comparisons
    ///   reduce to the `i64` operator.
    ///
    /// # Errors
    ///
    /// Returns `Err` with a `badarith` [`Exception`] (via
    /// [`Exception::badarith_no_interner`]) for [`Self::Div`] or [`Self::Rem`]
    /// when `y == 0`, matching OTP's `intdiv_2` / `rem_2` zero-divisor check.
    /// All other operations always return `Ok`.
    #[inline]
    pub fn eval(self, x: i64, y: i64) -> Result<Term, Exception> {
        match self {
            Self::Add => match x.checked_add(y) {
                Some(result) => Ok(Term::from(result)),
                None => Ok(Term::bigint_or_int(NumBigInt::from(x) + NumBigInt::from(y))),
            },
            Self::Sub => match x.checked_sub(y) {
                Some(result) => Ok(Term::from(result)),
                None => Ok(Term::bigint_or_int(NumBigInt::from(x) - NumBigInt::from(y))),
            },
            Self::Mul => match x.checked_mul(y) {
                Some(result) => Ok(Term::from(result)),
                None => Ok(Term::bigint_or_int(NumBigInt::from(x) * NumBigInt::from(y))),
            },
            Self::Div => {
                if y == 0 {
                    return Err(Exception::badarith_no_interner());
                }
                match x.checked_div(y) {
                    Some(q) => Ok(Term::from(q)),
                    // i64::MIN / -1 overflows the i64 range; promote to BigInt.
                    None => Ok(Term::bigint(NumBigInt::from(x) / NumBigInt::from(y))),
                }
            }
            Self::Rem => {
                if y == 0 {
                    return Err(Exception::badarith_no_interner());
                }
                match x.checked_rem(y) {
                    Some(r) => Ok(Term::from(r)),
                    // i64::MIN % -1 overflows i64 internally; promote to BigInt.
                    None => Ok(Term::bigint(NumBigInt::from(x) % NumBigInt::from(y))),
                }
            }
            Self::Lt => Ok(bool_term(x < y)),
            Self::Gt => Ok(bool_term(x > y)),
            Self::Le => Ok(bool_term(x <= y)),
            Self::Ge => Ok(bool_term(x >= y)),
            Self::Eq => Ok(bool_term(x == y)),
            Self::ExactEq => Ok(bool_term(x == y)),
            Self::Ne => Ok(bool_term(x != y)),
            Self::ExactNe => Ok(bool_term(x != y)),
            // Bitwise ops on two i64s never overflow the i64; `Term::from`
            // demotes/promotes exactly as `bif_band`/`bif_bor`/`bif_bxor` do.
            Self::Band => Ok(Term::from(x & y)),
            Self::Bor => Ok(Term::from(x | y)),
            Self::Bxor => Ok(Term::from(x ^ y)),
        }
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_error::Exception;
    use dreamvm_term::Term;

    use super::IntFastOp;
    use crate::{arith, bitwise, cmp};

    /// Exact-identity comparison of two `Result<Term, Exception>` values:
    /// same `Ok`/`Err` variant, and on `Ok` the same `Repr` discriminant AND
    /// value (so `Int(5)` and a hypothetical `BigInt(5)` would differ). Uses
    /// `Debug` since `Repr` derives it and the int/bigint/atom shapes print
    /// distinctly.
    fn same(a: &Result<Term, Exception>, b: &Result<Term, Exception>) -> bool {
        match (a, b) {
            (Ok(ta), Ok(tb)) => format!("{:?}", ta) == format!("{:?}", tb),
            (Err(_), Err(_)) => true,
            _ => false,
        }
    }

    /// The fast path must be byte-identical to the corresponding `#[bif]`
    /// body's `Int,Int` arm for every operator across the tricky edges:
    /// overflow -> bignum, div/rem by zero -> badarith, and the `i64::MIN`/`-1`
    /// internal-overflow promotion. The `.beam` oracle proves the in-VM path;
    /// this pins the single-source-of-truth invariant directly at the unit
    /// level so the two copies of the logic cannot silently drift.
    #[test]
    fn fast_path_matches_bif_bodies_on_edges() {
        // Operands chosen to hit: no-overflow, overflow-to-bignum, zero
        // divisor, i64::MIN/-1 (div/rem internal overflow), negatives, equal
        // operands (comparison + int/float-free equality).
        let pairs: &[(i64, i64)] = &[
            (2, 3),
            (10, 4),
            (6, 7),
            (0, 0),
            (-7, 3),
            (7, -3),
            (5, 5),
            (i64::MAX, 1),            // add overflow -> bignum
            (i64::MIN, 1),            // sub overflow -> bignum
            (3037000500, 3037000500), // mul overflow -> bignum
            (10, 0),                  // div / rem by zero -> badarith
            (i64::MIN, -1),           // div / rem internal overflow -> bignum
            (i64::MAX, i64::MAX),
            (i64::MIN, i64::MIN),
        ];
        for &(x, y) in pairs {
            let tx = Term::from(x);
            let ty = Term::from(y);
            let cases: &[(IntFastOp, Result<Term, Exception>)] = &[
                (IntFastOp::Add, arith::bif_add_inner(tx.clone(), ty.clone())),
                (IntFastOp::Sub, arith::bif_sub_inner(tx.clone(), ty.clone())),
                (IntFastOp::Mul, arith::bif_mul_inner(tx.clone(), ty.clone())),
                (IntFastOp::Div, arith::bif_div_inner(tx.clone(), ty.clone())),
                (IntFastOp::Rem, arith::bif_rem_inner(tx.clone(), ty.clone())),
                (IntFastOp::Lt, cmp::bif_lt_inner(tx.clone(), ty.clone())),
                (IntFastOp::Gt, cmp::bif_gt_inner(tx.clone(), ty.clone())),
                (IntFastOp::Le, cmp::bif_lte_inner(tx.clone(), ty.clone())),
                (IntFastOp::Ge, cmp::bif_gte_inner(tx.clone(), ty.clone())),
                (IntFastOp::Eq, cmp::bif_eq_inner(tx.clone(), ty.clone())),
                (
                    IntFastOp::ExactEq,
                    cmp::bif_exact_eq_inner(tx.clone(), ty.clone()),
                ),
                (IntFastOp::Ne, cmp::bif_ne_inner(tx.clone(), ty.clone())),
                (
                    IntFastOp::ExactNe,
                    cmp::bif_exact_ne_inner(tx.clone(), ty.clone()),
                ),
                (
                    IntFastOp::Band,
                    bitwise::bif_band_inner(tx.clone(), ty.clone()),
                ),
                (
                    IntFastOp::Bor,
                    bitwise::bif_bor_inner(tx.clone(), ty.clone()),
                ),
                (
                    IntFastOp::Bxor,
                    bitwise::bif_bxor_inner(tx.clone(), ty.clone()),
                ),
            ];
            for (op, expected) in cases {
                let got = op.eval(x, y);
                assert!(
                    same(&got, expected),
                    "{op:?}({x}, {y}): fast path {got:?} != BIF body {expected:?}"
                );
            }
        }
    }

    #[test]
    fn classify_recognizes_the_int_ops_and_rejects_others() {
        assert_eq!(IntFastOp::classify("erlang", "+", 2), Some(IntFastOp::Add));
        assert_eq!(
            IntFastOp::classify("erlang", "div", 2),
            Some(IntFastOp::Div)
        );
        assert_eq!(
            IntFastOp::classify("erlang", "=:=", 2),
            Some(IntFastOp::ExactEq)
        );
        assert_eq!(
            IntFastOp::classify("erlang", "band", 2),
            Some(IntFastOp::Band)
        );
        assert_eq!(
            IntFastOp::classify("erlang", "bxor", 2),
            Some(IntFastOp::Bxor)
        );
        // Wrong arity / module / non-fast op -> None. The shifts stay generic.
        assert_eq!(IntFastOp::classify("erlang", "+", 1), None);
        assert_eq!(IntFastOp::classify("erlang", "bsl", 2), None);
        assert_eq!(IntFastOp::classify("erlang", "bsr", 2), None);
        assert_eq!(IntFastOp::classify("lists", "+", 2), None);
    }
}
