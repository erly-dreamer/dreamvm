//! `crypto:hash_equals/2`: constant-time binary comparison.
//!
//! ## OTP semantics
//!
//! ```erlang
//! crypto:hash_equals(<<1,2,3>>, <<1,2,3>>) -> true
//! crypto:hash_equals(<<1,2,3>>, <<1,2,4>>) -> false
//! crypto:hash_equals(<<1,2,3>>, <<1,2>>)   -> error:badarg   %% size mismatch
//! crypto:hash_equals(<<1,2,3>>, [1,2,3])   -> error:badarg   %% non-binary
//! ```
//!
//! Compares two equal-length binaries in time independent of where (or
//! whether) they first differ, so a caller cannot use response timing to
//! recover a secret one byte at a time. The canonical use is verifying a
//! MAC, token, or signature against a user-supplied value:
//! `Plug.Crypto.MessageVerifier` and `Phoenix.Token` call this to compare the
//! recomputed HMAC against the one in the token.
//!
//! ## OTP behaviour, exactly
//!
//! The NIF:
//!
//! 1. `enif_inspect_binary` on each argument; a non-`binary()` argument
//!    (atom, list/iolist, integer, tuple, ...) fails the inspect and jumps to
//!    `bad_arg` into `enif_make_badarg`. Note this is `binary()`, **not**
//!    `iodata()`: `[1,2,3]` raises `badarg`, it is not flattened.
//! 2. `s1.size != s2.size` -> `goto err` -> `enif_make_badarg`. A size
//!    mismatch raises `error:badarg`; it does **not** return `false`. (This is
//!    deliberate: the lengths of a MAC and its comparand are public, so leaking
//!    "wrong length" via an exception is not a timing oracle, and raising keeps
//!    callers from mistaking a truncation for a near-miss.)
//! 3. `CRYPTO_memcmp(s1.data, s2.data, s1.size) == 0` -> `true`, else `false`.
//!
//! DREAM matches all three. The constant-time compare is the standard
//! volatile-accumulator XOR-fold (the same shape as `CRYPTO_memcmp`): it folds
//! every byte pair into one accumulator with no data-dependent branch or early
//! exit, so the loop runs for the full length regardless of the contents. It
//! runs only over equal-length inputs (the length check happens first, exactly
//! as in OTP), so the timing profile is identical to OTP's.

use std::sync::OnceLock;
use std::sync::atomic::{Ordering, compiler_fence};

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

use crate::hash::atom_badarg;

/// `true` / `false` as a cached atom term.
fn bool_term(b: bool) -> Term {
    static TRUE: OnceLock<Atom> = OnceLock::new();
    static FALSE: OnceLock<Atom> = OnceLock::new();
    if b {
        Term::atom(
            TRUE.get_or_init(|| Atom::from_utf8(b"true").expect("ascii"))
                .clone(),
        )
    } else {
        Term::atom(
            FALSE
                .get_or_init(|| Atom::from_utf8(b"false").expect("ascii"))
                .clone(),
        )
    }
}

/// `crypto:hash_equals(BinA, BinB) -> boolean()`
///
/// Returns `true` if the two **equal-length** binaries are byte-for-byte
/// equal, `false` if they differ. Raises `error:badarg` if either argument is
/// not a `binary()`, or if the two binaries have different sizes.
///
/// OTP source: `lib/crypto/src/crypto.erl:4456`,
/// C NIF: `lib/crypto/c_src/hash_equals.c:hash_equals_nif`.
///
/// # Errors
///
/// Raises `error:badarg` when either argument is not a `binary()` -- OTP
/// inspects `binary()`, not `iodata()`, so a charlist raises rather than being
/// flattened -- and when the two binaries have different sizes. A size mismatch
/// is NOT `false`.
#[dreamvm_bif_macro::bif(module = "crypto", name = "hash_equals", arity = 2, cost = 10)]
pub fn bif_hash_equals_2(a: Term, b: Term) -> Result<Term, Exception> {
    // OTP inspects each argument as a `binary()` (NOT iodata): a non-binary
    // argument raises `badarg`. Match that -- do not flatten iolists here.
    let (lhs, rhs) = match (a.view(), b.view()) {
        (ReprView::Binary(lhs), ReprView::Binary(rhs)) => (lhs, rhs),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    // Size mismatch raises `badarg` (OTP: `s1.size != s2.size -> goto err`).
    // The length check happens before any byte comparison, exactly as in OTP,
    // so the constant-time compare only ever runs over equal-length inputs.
    if lhs.len() != rhs.len() {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }

    let equal = constant_time_eq(lhs, rhs);
    Ok(bool_term(equal))
}

/// Constant-time equality over two **equal-length** byte slices.
///
/// Folds every byte pair into a single accumulator via XOR-then-OR, with a
/// compiler fence to keep the optimiser from introducing a data-dependent
/// early exit. The result is `0` iff every pair matched. This is the same
/// shape as OpenSSL's `CRYPTO_memcmp` and runs for the full length regardless
/// of where the inputs first differ.
///
/// # Panics
///
/// Debug-asserts equal length; callers (the single BIF above) guarantee it.
fn constant_time_eq(lhs: &[u8], rhs: &[u8]) -> bool {
    debug_assert_eq!(lhs.len(), rhs.len(), "caller guarantees equal length");
    let mut acc: u8 = 0;
    for (x, y) in lhs.iter().zip(rhs.iter()) {
        acc |= x ^ y;
    }
    // Stop the optimiser from hoisting / short-circuiting the fold based on the
    // running value of `acc`.
    compiler_fence(Ordering::SeqCst);
    acc == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bin(b: &[u8]) -> Term {
        Term::binary(b.to_vec())
    }

    fn is_badarg(exc: &Exception) -> bool {
        matches!(exc.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg")
    }

    fn is_true(t: &Term) -> bool {
        matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "true")
    }

    fn is_false(t: &Term) -> bool {
        matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "false")
    }

    /// Equal binaries compare `true`. (OTP: `crypto:hash_equals(<<1,2,3>>,
    /// <<1,2,3>>) -> true`.)
    #[test]
    fn equal_binaries_return_true() {
        let out = bif_hash_equals_2_inner(bin(&[1, 2, 3]), bin(&[1, 2, 3])).expect("ok");
        assert!(is_true(&out), "equal binaries must compare true");
    }

    /// Same-length differing binaries compare `false`. (OTP: `false`.)
    #[test]
    fn differing_same_length_return_false() {
        let out = bif_hash_equals_2_inner(bin(&[1, 2, 3]), bin(&[1, 2, 4])).expect("ok");
        assert!(is_false(&out), "differing binaries must compare false");
    }

    /// A difference in the *first* byte is still `false` (no early-exit means
    /// the fold still completes, but the result is unaffected).
    #[test]
    fn differing_first_byte_returns_false() {
        let out = bif_hash_equals_2_inner(bin(&[9, 2, 3]), bin(&[1, 2, 3])).expect("ok");
        assert!(is_false(&out));
    }

    /// Two empty binaries compare `true`. (OTP: `crypto:hash_equals(<<>>,
    /// <<>>) -> true`.)
    #[test]
    fn both_empty_return_true() {
        let out = bif_hash_equals_2_inner(bin(&[]), bin(&[])).expect("ok");
        assert!(is_true(&out), "two empty binaries are equal");
    }

    /// Size mismatch raises `error:badarg` -- it does NOT return `false`.
    /// (OTP NIF: `s1.size != s2.size -> goto err -> make_badarg`.)
    #[test]
    fn size_mismatch_raises_badarg() {
        let err = bif_hash_equals_2_inner(bin(&[1, 2, 3]), bin(&[1, 2]))
            .expect_err("size mismatch must raise, not return false");
        assert!(
            is_badarg(&err),
            "size mismatch is error:badarg, got {err:?}"
        );
    }

    /// A non-binary argument raises `error:badarg`. OTP inspects `binary()`,
    /// not `iodata()`, so a list `[1,2,3]` is NOT flattened -- it raises.
    #[test]
    fn non_binary_second_arg_raises_badarg() {
        let iolist = Term::cons(
            Term::int(1),
            Term::cons(Term::int(2), Term::cons(Term::int(3), Term::nil())),
        );
        let err = bif_hash_equals_2_inner(bin(&[1, 2, 3]), iolist)
            .expect_err("non-binary (iolist) must raise badarg, not be flattened");
        assert!(
            is_badarg(&err),
            "non-binary arg is error:badarg, got {err:?}"
        );
    }

    /// A non-binary first argument (atom) raises `error:badarg`.
    #[test]
    fn non_binary_first_arg_raises_badarg() {
        let atom = Term::atom(Atom::from_utf8(b"not_a_binary").unwrap());
        let err = bif_hash_equals_2_inner(atom, bin(&[1, 2, 3]))
            .expect_err("non-binary first arg must raise badarg");
        assert!(
            is_badarg(&err),
            "non-binary arg is error:badarg, got {err:?}"
        );
    }
}
