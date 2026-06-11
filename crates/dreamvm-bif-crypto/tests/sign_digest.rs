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
use dreamvm_error::{BifReturn, Exception};
use dreamvm_term::{Repr, Term};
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
    Term(Repr::Binary(b))
}

fn nil() -> Term {
    Term(Repr::Nil)
}

fn cons(head: Term, tail: Term) -> Term {
    Term(Repr::Cons(Box::new((head, tail))))
}

fn list2(a: Term, b: Term) -> Term {
    cons(a, cons(b, nil()))
}

fn tuple2(a: Term, b: Term) -> Term {
    Term(Repr::Tuple(vec![a, b]))
}

fn unwrap_term(r: Result<BifReturn, Exception>, context: &str) -> Term {
    match r {
        Ok(BifReturn::Term(t)) => t,
        Ok(_) => unreachable!("no Trap/HO-call from pubkey BIFs"),
        Err(e) => panic!("{context}: exception {:?}", e.value),
    }
}

fn unpack_tuple2(t: Term, context: &str) -> (Term, Term) {
    match t.into_repr() {
        Repr::Tuple(v) if v.len() == 2 => {
            let mut it = v.into_iter();
            (it.next().unwrap(), it.next().unwrap())
        }
        other => panic!("{context}: expected 2-tuple, got {other:?}"),
    }
}

fn binary_bytes(t: Term, context: &str) -> Vec<u8> {
    match t.into_repr() {
        Repr::Binary(b) => b,
        other => panic!("{context}: expected Binary, got {other:?}"),
    }
}

fn is_true(t: &Term) -> bool {
    matches!(&t.0, Repr::Atom(a) if a.atom().as_str() == "true")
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
        Err(e) => match &e.value.0 {
            Repr::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "badarg",
                "wrong-length digest must raise error:badarg"
            ),
            other => panic!("expected badarg atom, got {other:?}"),
        },
        Ok(_) => panic!("wrong-length digest must raise badarg, not succeed"),
    }
}
