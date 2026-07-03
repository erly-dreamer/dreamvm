//! `crypto:sign/4` + `crypto:verify/5` with the OTP `{digest, Binary}` form.
//!
//! OTP accepts `Msg :: iodata() | {digest, iodata()}`. The `{digest, D}` form
//! means "this is the already-computed digest -- sign/verify it directly,
//! without hashing again". OTP source: `lib/crypto/c_src/pkey.c:300-356`
//! (`get_pkey_sign_digest`) stores the tuple's bytes as `tbs` and never
//! re-hashes.
//!
//! The load-bearing OTP guarantee these tests pin: a signature produced over
//! `{digest, crypto:hash(Type, Msg)}` MUST verify against the plaintext `Msg`
//! (and vice versa), because both describe the same to-be-signed digest. A
//! double-hashing implementation signs over `H(H(Msg))` for the digest form and
//! `H(Msg)` for the plaintext form, so the two forms disagree -- a silent
//! wrong-answer divergence.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::Atom;
use sha2::{Digest, Sha256};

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

fn nil() -> Term {
    Term::nil()
}

fn cons(head: Term, tail: Term) -> Term {
    Term::cons(head, tail)
}

fn list2(a: Term, b: Term) -> Term {
    cons(a, cons(b, nil()))
}

fn tuple2(a: Term, b: Term) -> Term {
    Term::tuple(vec![a, b])
}

fn unwrap_term(r: Result<NativeOutcome, Exception>, context: &str) -> Term {
    match r {
        Ok(NativeOutcome::Return(t)) => t,
        Ok(_) => unreachable!("no Trap/HO-call from pubkey BIFs"),
        Err(e) => panic!("{context}: exception {:?}", e.value),
    }
}

fn unpack_tuple2(t: Term, context: &str) -> (Term, Term) {
    match t.into_repr_owned() {
        ReprOwned::Tuple(v) if v.len() == 2 => {
            let mut it = v.into_iter();
            (it.next().unwrap(), it.next().unwrap())
        }
        other => panic!("{context}: expected 2-tuple, got {other:?}"),
    }
}

fn binary_bytes(t: Term, context: &str) -> Vec<u8> {
    match t.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("{context}: expected Binary, got {other:?}"),
    }
}

fn is_true(t: &Term) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "true")
}

/// Generate a P-256 key pair via `crypto:generate_key(ecdh, secp256r1)`.
/// Returns `(PubPoint, PrivScalar)`; the scalar doubles as the ECDSA private
/// key and the point as the ECDSA public key on the same curve.
fn gen_p256(tbl: &BifTable) -> (Vec<u8>, Vec<u8>) {
    let bif = tbl
        .lookup("crypto", "generate_key", 2)
        .expect("generate_key/2 registered");
    let res = unwrap_term(
        tbl.dispatch(bif, &[atom_term("ecdh"), atom_term("secp256r1")]),
        "generate_key(ecdh, secp256r1)",
    );
    let (pub_t, priv_t) = unpack_tuple2(res, "ecdh keypair");
    (
        binary_bytes(pub_t, "p256 public point"),
        binary_bytes(priv_t, "p256 private scalar"),
    )
}

// ---------------------------------------------------------------------------
// ECDSA: digest-form sign verifies against plaintext (and vice versa)
// ---------------------------------------------------------------------------

#[test]
fn ecdsa_digest_form_sign_verifies_against_plaintext() {
    let tbl = BifTable::new();
    let (pub_point, priv_scalar) = gen_p256(&tbl);

    let msg = b"the quick brown fox jumps over the lazy dog".to_vec();
    let digest = Sha256::digest(&msg).to_vec();

    let sign = tbl.lookup("crypto", "sign", 4).expect("sign/4 registered");
    let verify = tbl
        .lookup("crypto", "verify", 5)
        .expect("verify/5 registered");

    let priv_key = list2(bin_term(priv_scalar.clone()), atom_term("secp256r1"));
    let pub_key = list2(bin_term(pub_point), atom_term("secp256r1"));

    // Sign the pre-hashed digest via {digest, H}.
    let sig = unwrap_term(
        tbl.dispatch(
            sign,
            &[
                atom_term("ecdsa"),
                atom_term("sha256"),
                tuple2(atom_term("digest"), bin_term(digest.clone())),
                priv_key,
            ],
        ),
        "ecdsa sign {digest, H}",
    );
    let sig_bytes = binary_bytes(sig, "ecdsa signature");

    // Verify against the *plaintext* message: OTP guarantees this matches.
    let verified = unwrap_term(
        tbl.dispatch(
            verify,
            &[
                atom_term("ecdsa"),
                atom_term("sha256"),
                bin_term(msg.clone()),
                bin_term(sig_bytes.clone()),
                pub_key.clone(),
            ],
        ),
        "ecdsa verify plaintext against digest-form signature",
    );
    assert!(
        is_true(&verified),
        "digest-form ECDSA signature must verify against the plaintext message; \
         a double-hash implementation fails here"
    );

    // Symmetric case: a plaintext-form signature must verify against the
    // {digest, H} form using the same key.
    let sig2 = unwrap_term(
        tbl.dispatch(
            sign,
            &[
                atom_term("ecdsa"),
                atom_term("sha256"),
                bin_term(msg.clone()),
                list2(bin_term(priv_scalar.clone()), atom_term("secp256r1")),
            ],
        ),
        "ecdsa sign plaintext",
    );
    let sig2_bytes = binary_bytes(sig2, "plaintext signature");
    let verified2 = unwrap_term(
        tbl.dispatch(
            verify,
            &[
                atom_term("ecdsa"),
                atom_term("sha256"),
                tuple2(atom_term("digest"), bin_term(digest.clone())),
                bin_term(sig2_bytes),
                pub_key,
            ],
        ),
        "ecdsa verify {digest, H} against plaintext-form signature",
    );
    assert!(
        is_true(&verified2),
        "plaintext-form ECDSA signature must verify against the {{digest, H}} form"
    );
}

// ---------------------------------------------------------------------------
// ECDSA: a private scalar shorter than the curve field width signs cleanly.
//
// OTP accepts a `key_integer()` private scalar of any width and left-pads it to
// the curve field size (verified live against OTP 29.0.1: both `[16#1234,
// secp256r1]` and a 31-byte binary scalar sign without error). DREAM stripped
// leading zeroes via `key_integer_to_biguint(..).to_bytes_be()`, then handed the
// short slice to `p256::ecdsa::SigningKey::from_bytes(slice.into())`. The `.into()`
// is `GenericArray::from(&[u8])`, which panics `assert_eq!(len, 32)` on a 31-byte
// slice instead of returning `badarg` -- a process-killing panic on a valid key.
//
// This is RNG-dependent (a freshly generated scalar has a leading zero byte ~1/256
// of the time), which is why it flaked only under the full parallel run. Here we
// pin it deterministically with a scalar whose big-endian encoding is 31 bytes.
// ---------------------------------------------------------------------------

#[test]
fn ecdsa_short_private_scalar_signs_without_panic() {
    let tbl = BifTable::new();

    let sign = tbl.lookup("crypto", "sign", 4).expect("sign/4 registered");

    // A 31-byte scalar (one byte short of P-256's 32-byte field width). Leading
    // byte is non-zero so the binary itself is 31 bytes after the BigUint
    // round-trip; OTP would left-pad this to 32 and sign.
    let short_scalar = {
        let mut v = vec![0u8; 31];
        v[0] = 0x12;
        v[30] = 0x34;
        v
    };
    let priv_key = list2(bin_term(short_scalar), atom_term("secp256r1"));

    let digest = vec![0xABu8; 32]; // valid SHA-256-length digest
    let res = tbl.dispatch(
        sign,
        &[
            atom_term("ecdsa"),
            atom_term("sha256"),
            tuple2(atom_term("digest"), bin_term(digest)),
            priv_key,
        ],
    );
    // Must not panic; must produce a signature (a DER-encoded binary).
    let sig = unwrap_term(res, "ecdsa sign with 31-byte private scalar");
    let sig_bytes = binary_bytes(sig, "ecdsa signature from short scalar");
    assert!(
        !sig_bytes.is_empty(),
        "short private scalar must left-pad and sign, not panic"
    );
}

// ---------------------------------------------------------------------------
// ECDSA: a wrong-sized digest under {digest, _} raises badarg (OTP EVP_MD_size)
// ---------------------------------------------------------------------------

#[test]
fn ecdsa_digest_form_wrong_length_is_badarg() {
    let tbl = BifTable::new();
    let (_pub, priv_scalar) = gen_p256(&tbl);

    let sign = tbl.lookup("crypto", "sign", 4).expect("sign/4 registered");
    let priv_key = list2(bin_term(priv_scalar), atom_term("secp256r1"));

    // A 20-byte digest is not a valid SHA-256 (32-byte) digest. OTP validates
    // the digest length against EVP_MD_size(md) and raises badarg.
    let bad_digest = vec![0u8; 20];
    let res = tbl.dispatch(
        sign,
        &[
            atom_term("ecdsa"),
            atom_term("sha256"),
            tuple2(atom_term("digest"), bin_term(bad_digest)),
            priv_key,
        ],
    );
    match res {
        Err(e) => match e.value.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "badarg",
                "wrong-length digest must raise error:badarg"
            ),
            other => panic!("expected badarg atom, got {other:?}"),
        },
        Ok(_) => panic!("wrong-length digest must raise badarg, not succeed"),
    }
}
