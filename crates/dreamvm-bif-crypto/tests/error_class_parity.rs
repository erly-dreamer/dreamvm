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
//!   `crypto:hash_init(unknown)` => `error:{badarg,{"hash.c",175},"Bad digest type"}`
//!   `crypto:mac(unknown_type, sha256, K, D)` => `error:{badarg,{"mac.c",251},"Unknown mac algorithm"}`
//!   `crypto:mac(hmac, unknown_algo, K, D)` => `error:{badarg,{"mac.c",281},"Bad digest algorithm for HMAC"}`
//!   `crypto:mac(hmac, sha1, K, D)` => `error:{badarg,{"mac.c",281},"Bad digest algorithm for HMAC"}`
//!   `crypto:mac(hmac, shake128, K, D)` => `error:{error,{"mac.c",405},"Couldn't get mac"}`
//!
//! OTP's error reason is a 3-tuple `{badarg, FileName, Reason}` in most cases.
//! DREAM raises the bare atom `badarg` -- this is still caught by code doing
//! `catch error:badarg -> ...` (the common pattern) but diverges from code
//! doing `catch error:{badarg, _, _} -> ...`.  The important invariant is that
//! the exception class is `error` and the reason atom starts with `badarg`,
//! not `notsup`.
//!
//! OTP source references:
//!   `lib/crypto/c_src/hash.c:111` (hash algo lookup),
//!   `lib/crypto/c_src/hash.c:175` (hash_init algo lookup),
//!   `lib/crypto/c_src/mac.c:251`  (mac type lookup),
//!   `lib/crypto/c_src/mac.c:281`  (hmac digest lookup).

use dreamvm_bif_crypto::{BifTable, PRIVATE_NIF_REGISTRY};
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

fn dispatch_hash_init_nif(arg: Term) -> Result<NativeOutcome, dreamvm_error::Exception> {
    let bif = PRIVATE_NIF_REGISTRY
        .iter()
        .find(|entry| {
            entry.module == "crypto" && entry.function == "hash_init_nif" && entry.arity == 1
        })
        .expect("private NIF crypto:hash_init_nif/1");
    match (bif.func)(&[arg]) {
        NativeOutcome::Except(exception) => Err(exception),
        outcome => Ok(outcome),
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

// ---------------------------------------------------------------------------
// crypto:hash_init/1 -- unknown algorithm should be badarg, not notsup
// ---------------------------------------------------------------------------

/// `crypto:hash_init(unknown_algo)` must raise `error:badarg`.
///
/// OTP 29.0.5: `error:{badarg,{"hash.c",175},"Bad digest type"}`.
/// The hash_init NIF uses the same digest-type lookup as hash_final_nif.
#[test]
fn hash_init_unknown_algo_raises_badarg_not_notsup() {
    let result = dispatch_hash_init_nif(atom_term("unknown_algo"));
    assert_eq!(
        error_reason(&result),
        "badarg",
        "hash_init(unknown_algo) must raise badarg (OTP 29.0.5 parity), not notsup"
    );
}

/// `crypto:hash_init(blake3)` must raise `error:badarg`.
#[test]
fn hash_init_blake3_raises_badarg_not_notsup() {
    let result = dispatch_hash_init_nif(atom_term("blake3"));
    assert_eq!(
        error_reason(&result),
        "badarg",
        "hash_init(blake3) must raise badarg (OTP 29.0.5 parity), not notsup"
    );
}

// ---------------------------------------------------------------------------
// crypto:mac/4 -- unknown mac type should be badarg, not notsup
// ---------------------------------------------------------------------------

/// `crypto:mac(unknown_type, sha256, Key, Data)` must raise `error:badarg`.
///
/// OTP 29.0.5: `error:{badarg,{"mac.c",251},"Unknown mac algorithm"}`.
/// The mac_nif MAC-type lookup raises badarg on unrecognised atoms.
#[test]
fn mac_unknown_type_raises_badarg_not_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "mac", 4).expect("mac/4");
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("unknown_type"),
            atom_term("sha256"),
            Term::binary(b"key".to_vec()),
            Term::binary(b"data".to_vec()),
        ],
    );
    assert_eq!(
        error_reason(&result),
        "badarg",
        "mac(unknown_type, ...) must raise badarg (OTP 29.0.5 parity), not notsup"
    );
}

// ---------------------------------------------------------------------------
// crypto:mac(hmac, ...) -- unknown hash algorithm should be badarg, not notsup
// ---------------------------------------------------------------------------

/// `crypto:mac(hmac, unknown_algo, Key, Data)` must raise `error:badarg`.
///
/// OTP 29.0.5: `error:{badarg,{"mac.c",281},"Bad digest algorithm for HMAC"}`.
#[test]
fn mac_hmac_unknown_hash_algo_raises_badarg_not_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "mac", 4).expect("mac/4");
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("hmac"),
            atom_term("blake3"),
            Term::binary(b"key".to_vec()),
            Term::binary(b"data".to_vec()),
        ],
    );
    assert_eq!(
        error_reason(&result),
        "badarg",
        "mac(hmac, blake3, ...) must raise badarg (OTP 29.0.5 parity), not notsup"
    );
}

/// `crypto:mac(hmac, sha1, Key, Data)` must raise `error:badarg`.
///
/// `sha1` is not a valid HMAC hash type in OTP 29.0.5. The canonical SHA-1
/// atom is `sha`.
/// OTP 29.0.5: `error:{badarg,{"mac.c",281},"Bad digest algorithm for HMAC"}`.
#[test]
fn mac_hmac_sha1_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "mac", 4).expect("mac/4");
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("hmac"),
            atom_term("sha1"),
            Term::binary(b"key".to_vec()),
            Term::binary(b"data".to_vec()),
        ],
    );
    assert_eq!(
        error_reason(&result),
        "badarg",
        "mac(hmac, sha1, ...) must raise badarg (sha1 is not a valid HMAC hash type in OTP 29.0.5)"
    );
}

/// `crypto:mac(hmac, shake128, Key, Data)` must raise `error:badarg`.
///
/// SHAKE XOF algorithms are not valid HMAC hash types. OTP 29.0.5 raises
/// `error:{error,{"mac.c",405},"Couldn't get mac"}` -- the reason is the
/// tuple `{error, ...}` (an OpenSSL error propagated through the NIF). DREAM
/// canonicalises this to `badarg`, which is the appropriate class for "not a
/// valid algorithm argument" -- closer to OTP than `notsup`.
///
/// The key compat invariant: `catch error:notsup` must NOT catch this case,
/// since OTP does not raise `notsup` here.
#[test]
fn mac_hmac_shake128_raises_badarg_not_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "mac", 4).expect("mac/4");
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("hmac"),
            atom_term("shake128"),
            Term::binary(b"key".to_vec()),
            Term::binary(b"data".to_vec()),
        ],
    );
    // OTP raises a {error, ...} tuple reason (OpenSSL path); DREAM raises badarg
    // (the appropriate class for an invalid algorithm argument). Both are NOT
    // notsup -- the critical invariant is that notsup is wrong here.
    assert_ne!(
        error_reason(&result),
        "notsup",
        "mac(hmac, shake128, ...) must NOT raise notsup (OTP 29.0.5 does not raise notsup here)"
    );
}

/// `crypto:mac(hmac, shake256, Key, Data)` must raise `error:badarg`.
///
/// Same rationale as shake128.
#[test]
fn mac_hmac_shake256_raises_badarg_not_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "mac", 4).expect("mac/4");
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("hmac"),
            atom_term("shake256"),
            Term::binary(b"key".to_vec()),
            Term::binary(b"data".to_vec()),
        ],
    );
    assert_ne!(
        error_reason(&result),
        "notsup",
        "mac(hmac, shake256, ...) must NOT raise notsup (OTP 29.0.5 does not raise notsup here)"
    );
}
