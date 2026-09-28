#![cfg(not(feature = "term-heap-kernel-migration"))]

//! secp256k1 (Koblitz) ECDSA + ECDH cross-impl parity vs OTP 29.0.5, wired via
//! the production-grade RustCrypto `k256` crate.
//!
//! secp256k1 is the Bitcoin / Ethereum curve. OTP 29 lists it in
//! `crypto:supports(curves)` and signs/verifies over it; before this lane DREAM
//! raised an honest `notsup` (no backend). `k256` is the mature RustCrypto
//! secp256k1 implementation (unlike the brainpool `bp256`/`bp384` crates, whose
//! arithmetic is `wip-arithmetic-do-not-use`), so secp256k1 is now fully wired.
//!
//! KAT vectors were generated on the `mise.toml`-pinned OTP 29.0.5:
//!
//! ```text
//! Priv = <<16#C9AF...6721>>,
//! {Pub, _} = crypto:generate_key(ecdh, secp256k1, Priv),
//! Sig = crypto:sign(ecdsa, sha256, <<"secp256k1 differential vector">>,
//!                   [Priv, secp256k1]),   %% OTP self-verified true
//! %% ECDH: PrivB static, SS = compute_key(ecdh, PubB, Priv, secp256k1).
//! ```
//!
//! OTP self-verified the signature before capture, so DREAM `verify` -> `true`
//! proves wire-format + digest-pairing parity. ECDH is deterministic, so the
//! shared secret is a fixed known-answer.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::Atom;

// OTP 29.0.5 KAT vectors (hex), secp256k1.
const PRIV_HEX: &str = "C9AFA9D845BA75166B5C215767B1D6934E50C3DB36E89B127B8A622B120F6721";
const PUB_HEX: &str = "042C8C31FC9F990C6B55E3865A184A4CE50E09481F2EAEB3E60EC1CEA13A6AE64564B95E4FDB6948C0386E189B006A29F686769B011704275E4459822DC3328085";
const SIG_SHA256_HEX: &str = "30450221008EEFD570E6F5F7C3659ACE43817C4E1A6222CDDECFDA0A7315B41AD433F9292E0220582C09E2F0921504F9C3F756CCCB06837F83B3E2FA52F0F3E522378E4FDDF2F5";
const MSG: &[u8] = b"secp256k1 differential vector";

// ECDH KAT: two static secp256k1 keys and their fixed shared secret.
const ECDH_PRIV_B_HEX: &str = "AABBCCDDEEFF00112233445566778899AABBCCDDEEFF00112233445566778899";
const ECDH_PUB_B_HEX: &str = "04574B01822A1D51F6DB6741DB92B5C58AFDDC9EF882B1B5FFCBB9EAB9EFD03466AD82BB5AB02905BA58DE5DFC53023092A6130B94FDA8293A5BF9D2EA15D53831";
const ECDH_SS_HEX: &str = "AB23AD4C3A58C1C6589B982CAF7B2DC8B649BD3AEE857875ABC5B6993CDAF4ED";

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn atom_term(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("valid atom"))
}

fn list2(a: Term, b: Term) -> Term {
    Term::cons(a, Term::cons(b, Term::nil()))
}

fn binary_bytes(t: Term) -> Vec<u8> {
    match t.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("expected Binary, got {other:?}"),
    }
}

fn sign(tbl: &BifTable, digest: &str, data: Term, key: Term) -> Vec<u8> {
    let bif = tbl.lookup("crypto", "sign", 4).expect("sign/4 registered");
    match tbl.dispatch(bif, &[atom_term("ecdsa"), atom_term(digest), data, key]) {
        Ok(NativeOutcome::Return(t)) => binary_bytes(t),
        other => panic!("sign(ecdsa, {digest}): {other:?}"),
    }
}

fn verify_bool(tbl: &BifTable, digest: &str, data: Term, sig: Term, key: Term) -> bool {
    let bif = tbl
        .lookup("crypto", "verify", 5)
        .expect("verify/5 registered");
    match tbl.dispatch(
        bif,
        &[atom_term("ecdsa"), atom_term(digest), data, sig, key],
    ) {
        Ok(NativeOutcome::Return(t)) => match t.view() {
            ReprView::Atom(a) => match a.atom().as_str() {
                "true" => true,
                "false" => false,
                other => panic!("verify: non-boolean atom {other}"),
            },
            other => panic!("verify: expected boolean atom, got {other:?}"),
        },
        other => panic!("verify(ecdsa, {digest}): {other:?}"),
    }
}

// DREAM verifies an OTP 29.0.5-produced secp256k1 signature (sha256).
#[test]
fn otp_kat_sha256_verifies() {
    let tbl = BifTable::new();
    let ok = verify_bool(
        &tbl,
        "sha256",
        Term::binary(MSG.to_vec()),
        Term::binary(unhex(SIG_SHA256_HEX)),
        list2(Term::binary(unhex(PUB_HEX)), atom_term("secp256k1")),
    );
    assert!(ok, "DREAM must verify the OTP-produced secp256k1 signature");
}

// A flipped message byte fails closed (no spurious true).
#[test]
fn otp_kat_tampered_message_is_false() {
    let tbl = BifTable::new();
    let mut msg = MSG.to_vec();
    msg[0] ^= 0x01;
    let ok = verify_bool(
        &tbl,
        "sha256",
        Term::binary(msg),
        Term::binary(unhex(SIG_SHA256_HEX)),
        list2(Term::binary(unhex(PUB_HEX)), atom_term("secp256k1")),
    );
    assert!(!ok, "a tampered message must not verify");
}

// DREAM signs with the OTP private scalar, then DREAM verifies against the OTP
// public point (exercises the sign arm end to end; k256 emits low-S).
#[test]
fn dream_sign_verify_round_trip() {
    let tbl = BifTable::new();
    let sig = sign(
        &tbl,
        "sha256",
        Term::binary(MSG.to_vec()),
        list2(Term::binary(unhex(PRIV_HEX)), atom_term("secp256k1")),
    );
    let ok = verify_bool(
        &tbl,
        "sha256",
        Term::binary(MSG.to_vec()),
        Term::binary(sig),
        list2(Term::binary(unhex(PUB_HEX)), atom_term("secp256k1")),
    );
    assert!(
        ok,
        "DREAM sign -> DREAM verify must round-trip for secp256k1"
    );
}

// generate_key/3 re-derives the OTP public point from the private scalar.
#[test]
fn generate_key_rederives_otp_public_point() {
    let tbl = BifTable::new();
    let bif = tbl
        .lookup("crypto", "generate_key", 3)
        .expect("generate_key/3 registered");
    let out = match tbl.dispatch(
        bif,
        &[
            atom_term("ecdh"),
            atom_term("secp256k1"),
            Term::binary(unhex(PRIV_HEX)),
        ],
    ) {
        Ok(NativeOutcome::Return(t)) => t,
        other => panic!("generate_key: {other:?}"),
    };
    let items = match out.into_repr_owned() {
        ReprOwned::Tuple(t) => t,
        other => panic!("expected {{Pub, Priv}} tuple, got {other:?}"),
    };
    let pub_bytes = binary_bytes(items[0].clone());
    assert_eq!(
        pub_bytes,
        unhex(PUB_HEX),
        "re-derived secp256k1 public point must match OTP"
    );
}

// compute_key/4 reproduces OTP's deterministic secp256k1 ECDH shared secret.
#[test]
fn compute_key_matches_otp_shared_secret() {
    let tbl = BifTable::new();
    let bif = tbl
        .lookup("crypto", "compute_key", 4)
        .expect("compute_key/4 registered");
    let ss = match tbl.dispatch(
        bif,
        &[
            atom_term("ecdh"),
            Term::binary(unhex(ECDH_PUB_B_HEX)),
            Term::binary(unhex(PRIV_HEX)),
            atom_term("secp256k1"),
        ],
    ) {
        Ok(NativeOutcome::Return(t)) => binary_bytes(t),
        other => panic!("compute_key: {other:?}"),
    };
    assert_eq!(
        ss,
        unhex(ECDH_SS_HEX),
        "secp256k1 ECDH shared secret must match OTP byte-for-byte"
    );
    // Sanity: the symmetric direction is exercised on the OTP side; here we pin
    // the fixed known-answer that OTP produced.
    let _ = ECDH_PRIV_B_HEX;
}
