//! ML-DSA (FIPS 204) -- differential cross-verification against OTP 29.0.1.
//!
//! These are the load-bearing cross-implementation tests required by ADR 0008:
//! two *independent* FIPS 204 implementations must agree, not DREAM with itself.
//! ML-DSA signing is not byte-pinnable the way ML-KEM decapsulation is (OTP's
//! signer is hedged/randomized while RustCrypto's `SigningKey` signer is the
//! deterministic empty-context variant), so the differential anchor is
//! **cross-verification**:
//!
//! 1. OTP signs; DREAM verifies the real OTP signature (`verify == true`).
//!    This is the true cross-impl proof -- OTP/OpenSSL produced the bytes.
//! 2. DREAM signs *with OTP's private key* and DREAM verifies against OTP's
//!    public key (`verify == true`) -- proving DREAM's `sk`/`pk` decode + sign
//!    path consumes OTP's raw FIPS 204 key encodings correctly.
//! 3. Tampering the message or signature flips the result to `false`
//!    (fail-closed, never a spurious `true`).
//!
//! ## Vector provenance
//!
//! Each `(pk, sk, sig)` triple in `tests/fixtures/mldsa/` was generated on the
//! `mise.toml`-pinned OTP 29.0.1 over the message in `msg.txt`:
//!
//! ```erlang
//! {Pub, Priv} = crypto:generate_key(mldsa65, []),
//! Sig = crypto:sign(mldsa65, none, Msg, Priv),
//! true = crypto:verify(mldsa65, none, Msg, Sig, Pub).
//! ```
//!
//! `Pub`/`Priv` are the raw FIPS 204 encodings OTP emits (the expanded `sk`, not
//! the 32-byte seed); see `src/mldsa.rs` for the byte-layout notes.
//!
//! OTP source: `lib/crypto/c_src/evp.c` (EVP_PKEY ML-DSA sign / verify path).

use std::fs;
use std::path::PathBuf;

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprOwned, Term};
use erly_symbols::Atom;

fn atom_term(s: &str) -> Term {
    let a: Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

fn fixture(name: &str) -> Vec<u8> {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.push("tests/fixtures/mldsa");
    path.push(name);
    let hex = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read fixture {}: {e}", path.display()));
    let hex = hex.trim();
    assert!(hex.len().is_multiple_of(2), "hex must be even length");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn msg() -> Vec<u8> {
    fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mldsa/msg.txt"))
        .expect("read msg.txt")
}

fn unwrap_term(r: Result<NativeOutcome, Exception>, ctx: &str) -> Term {
    match r {
        Ok(NativeOutcome::Return(t)) => t,
        Ok(_) => unreachable!("no Trap/HO-call from ML-DSA BIFs"),
        Err(e) => panic!("{ctx}: exception {:?}", e.value),
    }
}

fn expect_badarg(r: Result<NativeOutcome, Exception>, ctx: &str) {
    match r {
        Err(e) => {
            let is_badarg = matches!(
                e.value.clone().into_repr_owned(),
                ReprOwned::Atom(a) if a.atom().as_str() == "badarg"
            );
            assert!(is_badarg, "{ctx}: expected badarg, got {:?}", e.value);
        }
        Ok(t) => panic!("{ctx}: expected badarg exception, got Ok({t:?})"),
    }
}

fn bytes_of(t: Term) -> Vec<u8> {
    match t.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("expected binary, got {other:?}"),
    }
}

fn is_true(t: Term) -> bool {
    matches!(t.into_repr_owned(), ReprOwned::Atom(a) if a.atom().as_str() == "true")
}

/// `crypto:verify(Set, none, Msg, Sig, Pub) -> boolean()`.
fn dream_verify(set: &str, message: &[u8], sig: &[u8], pk: &[u8]) -> bool {
    let tbl = BifTable::new();
    let verify5 = tbl.lookup("crypto", "verify", 5).expect("crypto:verify/5");
    let r = tbl.dispatch(
        verify5,
        &[
            atom_term(set),
            atom_term("none"),
            Term::binary(message.to_vec()),
            Term::binary(sig.to_vec()),
            Term::binary(pk.to_vec()),
        ],
    );
    is_true(unwrap_term(r, "verify"))
}

/// `crypto:sign(Set, none, Msg, Priv) -> Signature`.
fn dream_sign(set: &str, message: &[u8], sk: &[u8]) -> Vec<u8> {
    let tbl = BifTable::new();
    let sign4 = tbl.lookup("crypto", "sign", 4).expect("crypto:sign/4");
    let r = tbl.dispatch(
        sign4,
        &[
            atom_term(set),
            atom_term("none"),
            Term::binary(message.to_vec()),
            Term::binary(sk.to_vec()),
        ],
    );
    bytes_of(unwrap_term(r, "sign"))
}

fn run_set(set: &str, pk_len: usize, sk_len: usize, sig_len: usize) {
    let pk = fixture(&format!("{set}_pub.hex"));
    let sk = fixture(&format!("{set}_priv.hex"));
    let otp_sig = fixture(&format!("{set}_sig.hex"));
    let m = msg();

    // FIPS 204 encoded sizes match OTP 29.0.1 byte-for-byte.
    assert_eq!(pk.len(), pk_len, "{set} pub key size");
    assert_eq!(sk.len(), sk_len, "{set} priv key size");
    assert_eq!(otp_sig.len(), sig_len, "{set} signature size");

    // (1) The cross-impl anchor: DREAM verifies OTP's real signature.
    assert!(
        dream_verify(set, &m, &otp_sig, &pk),
        "{set}: DREAM must verify OTP's signature"
    );

    // (3) Fail-closed on a tampered message and a tampered signature.
    let mut bad_msg = m.clone();
    bad_msg.push(0x00);
    assert!(
        !dream_verify(set, &bad_msg, &otp_sig, &pk),
        "{set}: tampered message must not verify"
    );
    let mut bad_sig = otp_sig.clone();
    bad_sig[0] ^= 0xff;
    assert!(
        !dream_verify(set, &m, &bad_sig, &pk),
        "{set}: tampered signature must not verify"
    );
    // A wrong-length signature is a non-verifying input, not an error.
    assert!(
        !dream_verify(set, &m, &otp_sig[..otp_sig.len() - 1], &pk),
        "{set}: truncated signature must not verify"
    );

    // (2) DREAM signs with OTP's private key; DREAM re-verifies against OTP's
    // public key. Proves DREAM consumes OTP's raw FIPS 204 sk/pk encodings.
    let dream_sig = dream_sign(set, &m, &sk);
    assert_eq!(dream_sig.len(), sig_len, "{set} DREAM signature size");
    assert!(
        dream_verify(set, &m, &dream_sig, &pk),
        "{set}: DREAM's signature (OTP key) must verify under OTP's pub key"
    );
}

#[test]
fn mldsa44_cross_verifies_otp() {
    run_set("mldsa44", 1312, 2560, 2420);
}

#[test]
fn mldsa65_cross_verifies_otp() {
    run_set("mldsa65", 1952, 4032, 3309);
}

#[test]
fn mldsa87_cross_verifies_otp() {
    run_set("mldsa87", 2592, 4896, 4627);
}

/// A wrong-length private key is a bad argument (OTP: "Couldn't get key"),
/// not a panic and not a silent wrong answer.
#[test]
fn mldsa_sign_wrong_length_key_is_badarg() {
    let tbl = BifTable::new();
    let sign4 = tbl.lookup("crypto", "sign", 4).expect("crypto:sign/4");
    let r = tbl.dispatch(
        sign4,
        &[
            atom_term("mldsa65"),
            atom_term("none"),
            Term::binary(b"msg".to_vec()),
            Term::binary(vec![0u8; 100]), // wrong length
        ],
    );
    expect_badarg(r, "sign mldsa65 wrong-length key");
}

/// A wrong-length public key is a bad argument on verify.
#[test]
fn mldsa_verify_wrong_length_key_is_badarg() {
    let tbl = BifTable::new();
    let verify5 = tbl.lookup("crypto", "verify", 5).expect("crypto:verify/5");
    let r = tbl.dispatch(
        verify5,
        &[
            atom_term("mldsa65"),
            atom_term("none"),
            Term::binary(b"msg".to_vec()),
            Term::binary(vec![0u8; 3309]),
            Term::binary(vec![0u8; 10]), // wrong length pub key
        ],
    );
    expect_badarg(r, "verify mldsa65 wrong-length key");
}

/// DREAM-generated keys round-trip: generate -> sign -> verify true.
#[test]
fn mldsa_generate_sign_verify_roundtrip() {
    let tbl = BifTable::new();
    let gen2 = tbl
        .lookup("crypto", "generate_key", 2)
        .expect("generate_key/2");
    let r = tbl.dispatch(gen2, &[atom_term("mldsa65"), Term::nil()]);
    let pair = unwrap_term(r, "generate_key(mldsa65, [])");
    let (pk, sk) = match pair.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            let mut it = elems.into_iter();
            (bytes_of(it.next().unwrap()), bytes_of(it.next().unwrap()))
        }
        other => panic!("expected {{Pub, Priv}} tuple, got {other:?}"),
    };
    assert_eq!(pk.len(), 1952, "generated pub size");
    assert_eq!(sk.len(), 4032, "generated priv size");

    let m = b"dream-generated-roundtrip";
    let sig = dream_sign("mldsa65", m, &sk);
    assert!(
        dream_verify("mldsa65", m, &sig, &pk),
        "DREAM generate->sign->verify must round-trip"
    );
}
