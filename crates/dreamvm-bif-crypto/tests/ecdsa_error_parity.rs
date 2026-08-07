//! ECDSA error-class parity for `crypto:sign/4` + `crypto:verify/5` vs OTP 29.0.5.
//!
//! These pin the narrow error-parity cases where DREAM previously diverged from
//! C BEAM's class/value (all were LOUD errors, never silent-wrong, but the class
//! was wrong). Each expectation below was probed live against the `mise.toml`-
//! pinned OTP 29.0.5; the probe results are cited inline.
//!
//! The cases:
//!
//! - **(a) bogus curve atom** -> OTP raises `error:badarg` ("Couldn't get ECDSA
//!   {public,private} key", `lib/crypto/c_src/pkey.c:511,703`). A non-curve atom
//!   is a bad argument: no EC key can be built. DREAM used to raise `notsup`.
//!
//! - **(b) md5 digest** -> md5 is a *built* digest, so OTP hashes the message and
//!   runs the curve op: `crypto:verify(ecdsa, md5, ...)` returns `false` (wrong
//!   signature) and a md5 sign+verify round-trips `true`. DREAM used to raise
//!   `notsup` because md5 was absent from the ECDSA digest set.
//!
//! - **(c) error ordering when both curve and digest are bad** -> OTP resolves
//!   the digest *type* first (an unrecognised digest -> `badarg` "Bad digest
//!   type", `pkey.c:278`), then the key (bogus curve -> `badarg`). A *known*
//!   digest (md5) passes the digest check, so a md5+bogus-curve pair fails on the
//!   key with `badarg`. DREAM's order already put the digest first; the bug was
//!   that md5/unknown digests mapped to `notsup`, so the ordering never surfaced.
//!
//! Plus the boundary the scope doc demands stay honest: a real ECDSA curve DREAM
//! has no Rust backend for (`secp256k1`) raises `notsup` -- a loud backend gap,
//! never a silent wrong answer. (secp256r1/secp384r1/secp521r1 are now wired;
//! the brainpool/binary/k1 families stay an honest notsup, promote per consumer.)

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    let a: Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

fn bin_term(b: Vec<u8>) -> Term {
    Term::binary(b)
}

fn list2(a: Term, b: Term) -> Term {
    Term::cons(a, Term::cons(b, Term::nil()))
}

/// Generate a P-256 key pair via `crypto:generate_key(ecdh, secp256r1)`.
fn gen_p256(tbl: &BifTable) -> (Vec<u8>, Vec<u8>) {
    let bif = tbl
        .lookup("crypto", "generate_key", 2)
        .expect("generate_key/2 registered");
    let res = match tbl.dispatch(bif, &[atom_term("ecdh"), atom_term("secp256r1")]) {
        Ok(NativeOutcome::Return(t)) => t,
        other => panic!("generate_key(ecdh, secp256r1): {other:?}"),
    };
    match res.into_repr_owned() {
        ReprOwned::Tuple(v) if v.len() == 2 => {
            let mut it = v.into_iter();
            let pub_t = it.next().unwrap();
            let priv_t = it.next().unwrap();
            (binary_bytes(pub_t), binary_bytes(priv_t))
        }
        other => panic!("expected ecdh 2-tuple, got {other:?}"),
    }
}

fn binary_bytes(t: Term) -> Vec<u8> {
    match t.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("expected Binary, got {other:?}"),
    }
}

fn sign(tbl: &BifTable, digest: &str, data: Term, key: Term) -> Result<NativeOutcome, Exception> {
    let bif = tbl.lookup("crypto", "sign", 4).expect("sign/4 registered");
    tbl.dispatch(bif, &[atom_term("ecdsa"), atom_term(digest), data, key])
}

fn verify(
    tbl: &BifTable,
    digest: &str,
    data: Term,
    sig: Term,
    key: Term,
) -> Result<NativeOutcome, Exception> {
    let bif = tbl
        .lookup("crypto", "verify", 5)
        .expect("verify/5 registered");
    tbl.dispatch(
        bif,
        &[atom_term("ecdsa"), atom_term(digest), data, sig, key],
    )
}

/// Assert a result is an `error:Reason` exception whose reason atom, or
/// structured provider-reason id, equals `expected`.
fn assert_error_reason(r: Result<NativeOutcome, Exception>, expected: &str, context: &str) {
    match r {
        Err(e) => match e.value.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                expected,
                "{context}: expected error:{expected}, got error:{}",
                a.atom().as_str()
            ),
            ReprView::Tuple(parts) if !parts.is_empty() => match parts[0].view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), expected),
                other => panic!("{context}: malformed structured reason id {other:?}"),
            },
            other => panic!("{context}: expected error:{expected}, got {other:?}"),
        },
        Ok(other) => panic!("{context}: expected error:{expected}, got {other:?}"),
    }
}

fn assert_bool(r: Result<NativeOutcome, Exception>, expected: bool, context: &str) {
    match r {
        Ok(NativeOutcome::Return(t)) => match t.view() {
            ReprView::Atom(a) => {
                let got = a.atom().as_str();
                let want = if expected { "true" } else { "false" };
                assert_eq!(got, want, "{context}: expected {want}, got {got}");
            }
            other => panic!("{context}: expected boolean atom, got {other:?}"),
        },
        other => panic!("{context}: expected boolean, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// (a) bogus curve atom -> badarg
// ---------------------------------------------------------------------------

#[test]
fn ecdsa_verify_bogus_curve_is_badarg() {
    // OTP 29.0.5: crypto:verify(ecdsa, sha256, Data, Sig, [Pub, bogus_curve])
    //   -> error:{badarg, {"pkey.c",703}, "Couldn't get ECDSA public key"}
    let tbl = BifTable::new();
    let (pub_point, priv_scalar) = gen_p256(&tbl);

    let sig = match sign(
        &tbl,
        "sha256",
        bin_term(b"hello".to_vec()),
        list2(bin_term(priv_scalar), atom_term("secp256r1")),
    ) {
        Ok(NativeOutcome::Return(t)) => binary_bytes(t),
        other => panic!("baseline sign: {other:?}"),
    };

    let r = verify(
        &tbl,
        "sha256",
        bin_term(b"hello".to_vec()),
        bin_term(sig),
        list2(bin_term(pub_point), atom_term("bogus_curve")),
    );
    assert_error_reason(r, "badarg", "(a) verify bogus curve");
}

#[test]
fn ecdsa_sign_bogus_curve_is_badarg() {
    // OTP 29.0.5: crypto:sign(ecdsa, sha256, Data, [Priv, bogus_curve])
    //   -> error:{badarg, {"pkey.c",511}, "Couldn't get ECDSA private key"}
    let tbl = BifTable::new();
    let (_pub, priv_scalar) = gen_p256(&tbl);

    let r = sign(
        &tbl,
        "sha256",
        bin_term(b"hello".to_vec()),
        list2(bin_term(priv_scalar), atom_term("bogus_curve")),
    );
    assert_error_reason(r, "badarg", "(a) sign bogus curve");
}

// ---------------------------------------------------------------------------
// (b) md5 is a built digest: hash + verify false, and a md5 round-trip is true
// ---------------------------------------------------------------------------

#[test]
fn ecdsa_verify_md5_good_curve_returns_false() {
    // OTP 29.0.5: crypto:verify(ecdsa, md5, Data, SigOverSha256, [Pub, secp256r1])
    //   -> false  (md5 is hashed; the sha256-derived signature does not match).
    let tbl = BifTable::new();
    let (pub_point, priv_scalar) = gen_p256(&tbl);

    let sig = match sign(
        &tbl,
        "sha256",
        bin_term(b"hello".to_vec()),
        list2(bin_term(priv_scalar), atom_term("secp256r1")),
    ) {
        Ok(NativeOutcome::Return(t)) => binary_bytes(t),
        other => panic!("baseline sign: {other:?}"),
    };

    let r = verify(
        &tbl,
        "md5",
        bin_term(b"hello".to_vec()),
        bin_term(sig),
        list2(bin_term(pub_point), atom_term("secp256r1")),
    );
    assert_bool(r, false, "(b) verify md5 good curve");
}

#[test]
fn ecdsa_md5_sign_verify_round_trips_true() {
    // OTP 29.0.5: a md5 sign + md5 verify of the same message round-trips true.
    let tbl = BifTable::new();
    let (pub_point, priv_scalar) = gen_p256(&tbl);

    let sig = match sign(
        &tbl,
        "md5",
        bin_term(b"hello".to_vec()),
        list2(bin_term(priv_scalar), atom_term("secp256r1")),
    ) {
        Ok(NativeOutcome::Return(t)) => binary_bytes(t),
        other => panic!("(b) md5 sign: {other:?}"),
    };

    let r = verify(
        &tbl,
        "md5",
        bin_term(b"hello".to_vec()),
        bin_term(sig),
        list2(bin_term(pub_point), atom_term("secp256r1")),
    );
    assert_bool(r, true, "(b) md5 sign+verify round-trip");
}

// ---------------------------------------------------------------------------
// (c) ordering: digest-type validity first, then the key
// ---------------------------------------------------------------------------

#[test]
fn ecdsa_unknown_digest_is_badarg_bad_digest_type() {
    // OTP 29.0.5: crypto:verify(ecdsa, notadigest, ...) -> error:badarg
    //   ("Bad digest type", pkey.c:278), even with a good curve.
    let tbl = BifTable::new();
    let (pub_point, priv_scalar) = gen_p256(&tbl);

    let sig = match sign(
        &tbl,
        "sha256",
        bin_term(b"hello".to_vec()),
        list2(bin_term(priv_scalar), atom_term("secp256r1")),
    ) {
        Ok(NativeOutcome::Return(t)) => binary_bytes(t),
        other => panic!("baseline sign: {other:?}"),
    };

    let r = verify(
        &tbl,
        "notadigest",
        bin_term(b"hello".to_vec()),
        bin_term(sig),
        list2(bin_term(pub_point), atom_term("secp256r1")),
    );
    assert_error_reason(r, "badarg", "(c) unknown digest good curve");
}

#[test]
fn ecdsa_unknown_digest_dominates_bogus_curve() {
    // OTP 29.0.5: notadigest + bogus_curve -> "Bad digest type" badarg: the
    // digest-type check precedes the key check (probe (e)).
    let tbl = BifTable::new();
    let (pub_point, _priv) = gen_p256(&tbl);

    let r = verify(
        &tbl,
        "notadigest",
        bin_term(b"hello".to_vec()),
        bin_term(vec![0u8; 8]),
        list2(bin_term(pub_point), atom_term("bogus_curve")),
    );
    // Both are bad; OTP raises the digest-type badarg. DREAM raises badarg for
    // both anyway, so this pins the class (badarg, never notsup).
    assert_error_reason(r, "badarg", "(c) unknown digest + bogus curve");
}

#[test]
fn ecdsa_md5_plus_bogus_curve_is_badarg() {
    // OTP 29.0.5: md5 (a BUILT digest) + bogus_curve -> the digest passes, the
    // key fails -> error:badarg ("Couldn't get ECDSA public key"). The key
    // (curve) resolution dominates once the digest is valid.
    let tbl = BifTable::new();
    let (pub_point, priv_scalar) = gen_p256(&tbl);

    let sig = match sign(
        &tbl,
        "sha256",
        bin_term(b"hello".to_vec()),
        list2(bin_term(priv_scalar), atom_term("secp256r1")),
    ) {
        Ok(NativeOutcome::Return(t)) => binary_bytes(t),
        other => panic!("baseline sign: {other:?}"),
    };

    let r = verify(
        &tbl,
        "md5",
        bin_term(b"hello".to_vec()),
        bin_term(sig),
        list2(bin_term(pub_point), atom_term("bogus_curve")),
    );
    assert_error_reason(r, "badarg", "(c) md5 + bogus curve");
}

// ---------------------------------------------------------------------------
// Scope honesty: a real-but-unwired ECDSA curve stays an honest notsup.
// ---------------------------------------------------------------------------

#[test]
fn ecdsa_real_unwired_curve_is_notsup() {
    // brainpoolP256r1 is a real ECDSA curve OTP supports (round-trips true).
    //
    // - DEFAULT (pure-Rust) build: DREAM has no production pure-Rust backend for
    //   the brainpool family (the RustCrypto bp256/bp384 crates are
    //   `wip-arithmetic-do-not-use`), so this is an honest `notsup` -- a loud
    //   backend gap, never a silent wrong answer.
    // - `c-openssl` build (ADR 0026): brainpoolP256r1 IS backed, so DREAM now
    //   matches OTP exactly -- the P-256 public point above is not a valid
    //   brainpool point, so OpenSSL (like OTP's `EC_POINT_oct2point`) rejects it
    //   as `badarg` ("Couldn't get ECDSA public key"). More OTP-faithful, not
    //   less.
    //
    // secp256k1 is NO LONGER in this class -- it is wired pure-Rust via `k256`.
    let tbl = BifTable::new();
    let (pub_point, _priv) = gen_p256(&tbl);

    let r = verify(
        &tbl,
        "sha256",
        bin_term(b"hello".to_vec()),
        bin_term(vec![0u8; 8]),
        list2(bin_term(pub_point), atom_term("brainpoolP256r1")),
    );
    let expected = if cfg!(feature = "c-openssl") {
        "badarg"
    } else {
        "notsup"
    };
    assert_error_reason(r, expected, "real-but-unwired curve");
}
