//! `crypto:verify(eddsa, none, Msg, Sig, [Pub, ed25519])` -- Ed25519 signature
//! verification, the EdDSA leaf the `pkix` chunk deferred.
//!
//! ## What OTP 29.0.1 does (probed, mise-pinned)
//!
//! Pure Ed25519 (RFC 8032) signs the *whole message* and hashes it internally
//! with SHA-512; there is no external prehash. The OTP call shape is:
//!
//! ```erlang
//! crypto:verify(eddsa, none, Msg, Sig, [PubKey, ed25519]) -> boolean()
//! ```
//!
//! with `PubKey` a 32-byte binary and `Sig` a 64-byte binary. Probe matrix
//! against OTP 29.0.1:
//!
//! - valid signature                         -> `true`
//! - tampered message / wrong key            -> `false`
//! - malformed signature (wrong length)      -> `false` (fail closed)
//! - malformed public key (wrong length)     -> `error:badarg`
//!   ("Couldn't get EDDSA public key", `pkey.c:712`)
//! - `{digest, H}` Msg form                  -> the tuple is unwrapped to `H`
//!   and `H` is signed/verified as the whole message (Ed25519 has no prehash;
//!   `sign(eddsa, none, {digest,H}, ...)` == `sign(eddsa, none, H, ...)`).
//! - DigestType is *ignored* for eddsa (probed: `sha256` gives the same result
//!   as `none`); we accept any digest atom rather than gate on `none`.
//!
//! ## The gap this pins (red-before-green)
//!
//! Before this chunk `crypto:verify/5` fell through to `notsup` for any
//! algorithm other than `rsa`/`ecdsa`, so the `eddsa` arm raised `error:notsup`.
//! The valid-vector assertion is therefore red before the fix.
//!
//! ## Provenance
//!
//! Two vector sources, both real (no fabrication):
//! - OTP 29.0.1 `crypto:generate_key(eddsa, ed25519)` + `crypto:sign(...)`,
//!   captured with `crypto:verify` confirming `true` on the producing node.
//! - RFC 8032 Section 7.1 TEST 2 (the canonical 1-byte-message Ed25519 KAT),
//!   an independent oracle that does not come from the same backend.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}
fn atom(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("atom"))
}
fn bin(b: Vec<u8>) -> Term {
    Term::binary(b)
}
fn list2(a: Term, b: Term) -> Term {
    Term::cons(a, Term::cons(b, Term::nil()))
}

/// Drive the registered `crypto:sign/4` BIF; return the signature bytes, or the
/// raised exception value as `Err`.
fn sign4(tbl: &BifTable, args: &[Term]) -> Result<Vec<u8>, Term> {
    let bif = tbl
        .lookup("crypto", "sign", 4)
        .expect("crypto:sign/4 registered");
    match tbl.dispatch(bif, args) {
        Ok(NativeOutcome::Return(t)) => match t.view() {
            ReprView::Binary(b) => Ok(b.to_vec()),
            other => panic!("crypto:sign/4 returned non-binary: {other:?}"),
        },
        Ok(_) => panic!("crypto:sign/4 must not trap"),
        Err(Exception { value, .. }) => Err(value),
    }
}

/// Drive the registered `crypto:verify/5` BIF; return the boolean result, or
/// the raised exception value as `Err`.
fn verify5(tbl: &BifTable, args: &[Term]) -> Result<bool, Term> {
    let bif = tbl
        .lookup("crypto", "verify", 5)
        .expect("crypto:verify/5 registered");
    match tbl.dispatch(bif, args) {
        Ok(NativeOutcome::Return(t)) => match t.view() {
            ReprView::Atom(a) if a.atom().as_str() == "true" => Ok(true),
            ReprView::Atom(a) if a.atom().as_str() == "false" => Ok(false),
            other => panic!("crypto:verify/5 returned non-boolean: {other:?}"),
        },
        Ok(_) => panic!("crypto:verify/5 must not trap"),
        Err(Exception { value, .. }) => Err(value),
    }
}

// --- OTP 29.0.1 (mise-pinned) generated vector ---------------------------------
const OTP_MSG: &str =
    "445245414d2063727970746f3a7665726966792f3520656432353531392066697874757265207631";
const OTP_PUB: &str = "99e0e8a44ec1b83841bed9c5dae63f04c6f0a6cd1ff867cba6a1a36675c64202";
const OTP_SIG: &str = "d38baba3aa12fd8d987fa28ab0305d3afb7c6c2be7ae997323efea19ec5451e2db39ee96bc48351a489106f26afce61432aa4f95e3a328bade98fc743ead4205";
// An independent ed25519 public key (different keypair) -- the wrong-key case.
const OTP_PUB2: &str = "cce1f0fee3b760753505dae8331276cde5ce5b64f0f802a65cd343e7874b991d";

// --- RFC 8032 Section 7.1 TEST 2 (independent KAT) -----------------------------
// SECRET is the 32-byte Ed25519 seed; OTP's eddsa private key is this seed.
const RFC_SECRET: &str = "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb";
const RFC_MSG: &str = "72";
const RFC_PUB: &str = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
const RFC_SIG: &str = "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00";

/// A valid Ed25519 signature verifies as `true` for both the OTP-generated
/// vector and the independent RFC 8032 KAT. Red before the eddsa arm exists
/// (verify/5 raised `notsup` for any non-rsa/ecdsa algorithm).
#[test]
fn ed25519_valid_signature_verifies_true() {
    let tbl = BifTable::new();

    let r = verify5(
        &tbl,
        &[
            atom("eddsa"),
            atom("none"),
            bin(hex(OTP_MSG)),
            bin(hex(OTP_SIG)),
            list2(bin(hex(OTP_PUB)), atom("ed25519")),
        ],
    );
    assert_eq!(r, Ok(true), "OTP-valid ed25519 signature must verify true");

    let r = verify5(
        &tbl,
        &[
            atom("eddsa"),
            atom("none"),
            bin(hex(RFC_MSG)),
            bin(hex(RFC_SIG)),
            list2(bin(hex(RFC_PUB)), atom("ed25519")),
        ],
    );
    assert_eq!(r, Ok(true), "RFC 8032 TEST 2 ed25519 KAT must verify true");
}

/// A tampered message must verify as `false` -- never a spurious `true`.
#[test]
fn ed25519_tampered_message_is_false() {
    let tbl = BifTable::new();
    let mut msg = hex(OTP_MSG);
    *msg.last_mut().unwrap() ^= 0x01;
    let r = verify5(
        &tbl,
        &[
            atom("eddsa"),
            atom("none"),
            bin(msg),
            bin(hex(OTP_SIG)),
            list2(bin(hex(OTP_PUB)), atom("ed25519")),
        ],
    );
    assert_eq!(r, Ok(false), "tampered message must be false (fail closed)");
}

/// A valid signature checked against the wrong public key must verify as
/// `false`.
#[test]
fn ed25519_wrong_key_is_false() {
    let tbl = BifTable::new();
    let r = verify5(
        &tbl,
        &[
            atom("eddsa"),
            atom("none"),
            bin(hex(OTP_MSG)),
            bin(hex(OTP_SIG)),
            list2(bin(hex(OTP_PUB2)), atom("ed25519")),
        ],
    );
    assert_eq!(r, Ok(false), "wrong-key verify must be false");
}

/// A malformed signature (wrong length) must verify as `false` -- OTP returns
/// `false` for a bad signature, never a spurious `true`.
#[test]
fn ed25519_malformed_signature_is_false() {
    let tbl = BifTable::new();
    let r = verify5(
        &tbl,
        &[
            atom("eddsa"),
            atom("none"),
            bin(hex(OTP_MSG)),
            bin(b"short".to_vec()),
            list2(bin(hex(OTP_PUB)), atom("ed25519")),
        ],
    );
    assert_eq!(
        r,
        Ok(false),
        "malformed (short) signature must be false (fail closed)"
    );
}

/// A malformed public key (wrong length) raises `badarg`, matching OTP 29.0.1
/// ("Couldn't get EDDSA public key"). A bad key must NOT silently become
/// `false` -- that would mask a provisioning error.
#[test]
fn ed25519_malformed_public_key_raises_badarg() {
    let tbl = BifTable::new();
    let r = verify5(
        &tbl,
        &[
            atom("eddsa"),
            atom("none"),
            bin(hex(OTP_MSG)),
            bin(hex(OTP_SIG)),
            list2(bin(b"shortkey".to_vec()), atom("ed25519")),
        ],
    );
    match r {
        Err(v) => assert!(
            matches!(v.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "malformed ed25519 public key must raise badarg, got {v:?}"
        ),
        Ok(b) => panic!("malformed ed25519 public key must raise badarg, returned {b}"),
    }
}

/// The `{digest, H}` Msg form is unwrapped to `H` and verified as the whole
/// message (Ed25519 has no prehash). Probed against OTP 29.0.1:
/// `sign(eddsa, none, {digest,H}, ...)` == `sign(eddsa, none, H, ...)`, so a
/// signature over raw bytes `B` verifies against `{digest, B}` and vice versa.
#[test]
fn ed25519_digest_tuple_is_unwrapped_to_message() {
    let tbl = BifTable::new();
    // OTP_SIG signs OTP_MSG (raw bytes). Passing {digest, OTP_MSG} must verify
    // true because the tuple is unwrapped to the same bytes.
    let digest_form = Term::tuple(vec![atom("digest"), bin(hex(OTP_MSG))]);
    let r = verify5(
        &tbl,
        &[
            atom("eddsa"),
            atom("none"),
            digest_form,
            bin(hex(OTP_SIG)),
            list2(bin(hex(OTP_PUB)), atom("ed25519")),
        ],
    );
    assert_eq!(
        r,
        Ok(true),
        "{{digest, Msg}} must be unwrapped to Msg (no Ed25519 prehash)"
    );
}

/// DREAM-produced Ed25519 signatures cross-verify, and reproduce the RFC 8032
/// KAT exactly. `crypto:sign(eddsa, none, Msg, [Seed, ed25519])` over the RFC
/// TEST 2 seed must yield the RFC signature byte-for-byte (Ed25519 is
/// deterministic), and DREAM's own verify accepts it.
#[test]
fn ed25519_sign_round_trip_and_rfc_kat() {
    let tbl = BifTable::new();

    let sig = sign4(
        &tbl,
        &[
            atom("eddsa"),
            atom("none"),
            bin(hex(RFC_MSG)),
            list2(bin(hex(RFC_SECRET)), atom("ed25519")),
        ],
    )
    .expect("eddsa sign must succeed");
    assert_eq!(
        sig,
        hex(RFC_SIG),
        "DREAM ed25519 sign must reproduce the RFC 8032 TEST 2 signature"
    );

    // Round-trip: DREAM-produced signature verifies under DREAM verify.
    let r = verify5(
        &tbl,
        &[
            atom("eddsa"),
            atom("none"),
            bin(hex(RFC_MSG)),
            bin(sig),
            list2(bin(hex(RFC_PUB)), atom("ed25519")),
        ],
    );
    assert_eq!(r, Ok(true), "DREAM-signed ed25519 must verify true");
}

/// ed448 in the DEFAULT (pure-Rust) build is not backed by a workspace crate; it
/// must raise `notsup` (loud), never a silent wrong answer.
///
/// With the `c-openssl` feature (ADR 0026) ed448 IS backed, so this default-build
/// property no longer holds -- the call must NOT raise `notsup`. The full
/// byte-exact ed448-vs-OTP parity lives in `tests/c_openssl_backend.rs`.
#[test]
fn ed448_raises_notsup() {
    let tbl = BifTable::new();
    let r = verify5(
        &tbl,
        &[
            atom("eddsa"),
            atom("none"),
            bin(hex(OTP_MSG)),
            bin(vec![0u8; 114]),
            list2(bin(vec![0u8; 57]), atom("ed448")),
        ],
    );
    if cfg!(feature = "c-openssl") {
        assert!(
            !matches!(&r, Err(v) if matches!(v.view(), ReprView::Atom(a) if a.atom().as_str() == "notsup")),
            "ed448 is backed under c-openssl; must not raise notsup, got {r:?}"
        );
    } else {
        match r {
            Err(v) => assert!(
                matches!(v.view(), ReprView::Atom(a) if a.atom().as_str() == "notsup"),
                "ed448 must raise notsup, got {v:?}"
            ),
            Ok(b) => panic!("ed448 must raise notsup, returned {b}"),
        }
    }
}
