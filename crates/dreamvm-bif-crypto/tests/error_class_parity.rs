#![cfg(not(feature = "term-heap-kernel-migration"))]

//! Error-class parity tests for crypto BIFs.
//!
//! OTP 29.0.5 raises `error:badarg` (or `error:{badarg,...}` tuples whose
//! first element is the atom `badarg`) for unrecognised algorithm atoms --
//! NOT `error:notsup`.  DREAM historically raised `notsup` here, which is
//! a BEAM-compat divergence: any code that catches `error:badarg` to handle
//! "algorithm not recognised" would see different behaviour across the two VMs.
//!
//! Probed live against OTP 29.0.5 (mise-pinned):
//!   `crypto:hash(unknown_foo, <<>>)` => `error:{badarg,{"hash.c",111},"Bad digest type"}`
//!   `crypto:hash(sha1, <<>>)` => `error:{badarg,{"hash.c",111},"Bad digest type"}`
//!
//! OTP's error reason is a 3-tuple `{badarg, FileName, Reason}` in most cases.
//! DREAM raises the bare atom `badarg` -- this is still caught by code doing
//! `catch error:badarg -> ...` (the common pattern) but diverges from code
//! doing `catch error:{badarg, _, _} -> ...`.  The important invariant is that
//! the exception class is `error` and the reason atom starts with `badarg`,
//! not `notsup`.
//!
//! OTP source references:
//!   `lib/crypto/c_src/hash.c:111` (hash algo lookup).

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn atom_term(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("ascii atom"))
}

/// Extract the error reason atom string from a BIF result.
///
/// Returns the atom string if the reason is an atom, panics otherwise.
fn error_reason(result: &Result<NativeOutcome, dreamvm_error::Exception>) -> String {
    match result {
        Ok(br) => panic!("expected an exception, got Ok({br:?})"),
        Err(exc) => match exc.value.view() {
            ReprView::Atom(a) => a.atom().as_str().to_string(),
            ReprView::Tuple(tuple) => match tuple.first().map(Term::view) {
                Some(ReprView::Atom(a)) => a.atom().as_str().to_string(),
                other => panic!("expected a leading atom reason, got {other:?}"),
            },
            other => panic!("expected an atom reason, got {other:?}"),
        },
    }
}

// ---------------------------------------------------------------------------
// crypto:hash/2 -- unknown algorithm should be badarg, not notsup
// ---------------------------------------------------------------------------

/// `crypto:hash(unknown_foo, <<>>)` must raise `error:badarg`.
///
/// OTP 29.0.5: `error:{badarg,{"hash.c",111},"Bad digest type"}`.
/// Probed live -- both an atom unknown to OTP and `sha1` give the same class.
/// DREAM previously raised `error:notsup` here, which diverges from OTP.
#[test]
fn hash_unknown_algo_raises_badarg_not_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash", 2).expect("hash/2");
    let result = bif_table.dispatch(bif_ref, &[atom_term("unknown_foo"), Term::binary(vec![])]);
    assert_eq!(
        error_reason(&result),
        "badarg",
        "hash(unknown_foo, <<>>) must raise badarg (OTP 29.0.5 parity), not notsup"
    );
}

/// `crypto:hash(blake3, <<>>)` must raise `error:badarg`.
///
/// blake3 is not in OTP's hash algorithm set; OTP raises `error:{badarg,...}`.
#[test]
fn hash_blake3_raises_badarg_not_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash", 2).expect("hash/2");
    let result = bif_table.dispatch(bif_ref, &[atom_term("blake3"), Term::binary(vec![])]);
    assert_eq!(
        error_reason(&result),
        "badarg",
        "hash(blake3, <<>>) must raise badarg (OTP 29.0.5 parity), not notsup"
    );
}

// ---------------------------------------------------------------------------
// crypto:hash_xof/3 -- unknown algorithm should be badarg, not notsup
// ---------------------------------------------------------------------------

/// `crypto:hash_xof(unknown_algo, <<>>, 256)` must raise `error:badarg`.
///
/// OTP 29.0.5: `error:{badarg,{"hash.c",175},"Bad digest type"}`.
#[test]
fn hash_xof_unknown_algo_raises_badarg_not_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "hash_xof", 3)
        .expect("hash_xof/3");
    let result = bif_table.dispatch(
        bif_ref,
        &[atom_term("blake3"), Term::binary(vec![]), Term::int(256)],
    );
    assert_eq!(
        error_reason(&result),
        "badarg",
        "hash_xof(blake3, <<>>, 256) must raise badarg (OTP 29.0.5 parity), not notsup"
    );
}
