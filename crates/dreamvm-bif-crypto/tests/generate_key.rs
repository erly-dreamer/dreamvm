//! Tests for `crypto:generate_key/{2,3}` -- ECDH, RSA, DH.
//!
//! These tests exercise key shapes, basic round-trip properties, and
//! validation outcomes captured from the pinned OTP. Generated key bytes
//! cannot use a fixed oracle because key generation is randomized; instead the
//! successful cases assert structural invariants:
//!
//! - ECDH P-256: public key is 65 bytes (uncompressed SEC1), private is 32 bytes.
//! - ECDH P-384: public key is 97 bytes (uncompressed SEC1), private is 48 bytes.
//! - RSA 2048: {[E,N], [E,N,D,...]} round-trips through public_encrypt/private_decrypt.
//! - DH: Pub == G^Priv mod P.
//! - 3-arity form: re-derives the same public point from a known private scalar.
//!
//! OTP source: `lib/crypto/src/crypto.erl:generate_key/{2,3}`,
//!             `lib/crypto/c_src/ec.c:ec_generate_key_nif`,
//!             `lib/crypto/c_src/dh.c:dh_generate_key_nif`,
//!             `lib/crypto/c_src/rsa.c:rsa_generate_key_nif`.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    let a: Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

fn int_term(n: i64) -> Term {
    Term::int(n)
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

fn unwrap_result(
    r: Result<NativeOutcome, dreamvm_error::Exception>,
) -> Result<Term, dreamvm_error::Exception> {
    r.map(|br| match br {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(_) => {
            unreachable!("Except is surfaced via the outer Err, not this arm")
        }
        NativeOutcome::Trap(_) => unreachable!("no Trap from generate_key"),
        NativeOutcome::Yielding(_) => unreachable!("crypto BIFs do not yield CPU continuations"),
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        NativeOutcome::ApplyFunCall { .. } => unreachable!("no HO call from generate_key"),
    })
}

fn unwrap_or_panic(r: Result<NativeOutcome, dreamvm_error::Exception>, context: &str) -> Term {
    unwrap_result(r).unwrap_or_else(|e| panic!("{context}: exception {:?}", e.value))
}

fn assert_error_atom(
    result: Result<Term, dreamvm_error::Exception>,
    expected: &str,
    context: &str,
) {
    let error = result.expect_err(context);
    assert!(
        matches!(error.value.view(), ReprView::Atom(atom) if atom.atom().as_str() == expected),
        "{context}: expected error:{expected}, got {:?}",
        error.value
    );
}

/// Extract the two elements from a 2-tuple Term.
fn unpack_tuple2(t: Term, context: &str) -> (Term, Term) {
    match t.into_repr_owned() {
        ReprOwned::Tuple(v) if v.len() == 2 => {
            let mut iter = v.into_iter();
            (iter.next().unwrap(), iter.next().unwrap())
        }
        other => panic!("{context}: expected 2-tuple, got {other:?}"),
    }
}

/// Flatten a cons-list to a Vec<Term>.
fn flatten_list(t: Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = t;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                out.push(head);
                cur = tail;
            }
            other => panic!("flatten_list: not a proper list; got {other:?}"),
        }
    }
    out
}

/// Extract bytes from a Binary Term.
fn binary_bytes(t: Term, context: &str) -> Vec<u8> {
    match t.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("{context}: expected Binary, got {other:?}"),
    }
}

/// Build a BigUint from a key_integer term (Binary = big-endian).
fn term_to_biguint(t: &Term) -> num_bigint::BigUint {
    match t.view() {
        ReprView::Binary(b) => num_bigint::BigUint::from_bytes_be(b),
        ReprView::Int(n) if n >= 0 => num_bigint::BigUint::from(n as u64),
        other => panic!("term_to_biguint: unexpected term {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// ECDH P-256 tests
// ---------------------------------------------------------------------------

#[test]
fn generate_key_ecdh_secp256r1_shapes() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "generate_key", 2)
        .expect("crypto:generate_key/2 must be registered");

    let result = unwrap_or_panic(
        bif_table.dispatch(bif_ref, &[atom_term("ecdh"), atom_term("secp256r1")]),
        "generate_key(ecdh, secp256r1)",
    );

    let (pub_term, priv_term) = unpack_tuple2(result, "generate_key(ecdh, secp256r1)");
    let pub_bytes = binary_bytes(pub_term, "ecdh p256 public key");
    let priv_bytes = binary_bytes(priv_term, "ecdh p256 private key");

    // OTP: uncompressed SEC1 point = 04 || X || Y = 65 bytes for P-256.
    assert_eq!(
        pub_bytes.len(),
        65,
        "P-256 public key must be 65 bytes (uncompressed SEC1)"
    );
    assert_eq!(
        pub_bytes[0], 0x04,
        "P-256 public key must start with 0x04 (uncompressed)"
    );

    // P-256 private scalar: 32 bytes (field order = 256 bits).
    assert_eq!(priv_bytes.len(), 32, "P-256 private key must be 32 bytes");

    eprintln!(
        "generate_key_ecdh_secp256r1_shapes: pub={} priv={} bytes",
        pub_bytes.len(),
        priv_bytes.len()
    );
}

#[test]
fn generate_key_ecdh_secp384r1_shapes() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "generate_key", 2)
        .expect("crypto:generate_key/2 must be registered");

    let result = unwrap_or_panic(
        bif_table.dispatch(bif_ref, &[atom_term("ecdh"), atom_term("secp384r1")]),
        "generate_key(ecdh, secp384r1)",
    );

    let (pub_term, priv_term) = unpack_tuple2(result, "generate_key(ecdh, secp384r1)");
    let pub_bytes = binary_bytes(pub_term, "ecdh p384 public key");
    let priv_bytes = binary_bytes(priv_term, "ecdh p384 private key");

    // OTP: uncompressed SEC1 point = 04 || X || Y = 97 bytes for P-384.
    assert_eq!(
        pub_bytes.len(),
        97,
        "P-384 public key must be 97 bytes (uncompressed SEC1)"
    );
    assert_eq!(
        pub_bytes[0], 0x04,
        "P-384 public key must start with 0x04 (uncompressed)"
    );

    // P-384 private scalar: 48 bytes (field order = 384 bits).
    assert_eq!(priv_bytes.len(), 48, "P-384 private key must be 48 bytes");

    eprintln!(
        "generate_key_ecdh_secp384r1_shapes: pub={} priv={} bytes",
        pub_bytes.len(),
        priv_bytes.len()
    );
}

/// 3-arity: Re-derive public key from a known P-256 private scalar.
/// Uses an arbitrary 32-byte scalar that is non-zero and less than the P-256
/// order (the exact value does not matter for the structural test).
#[test]
fn generate_key_ecdh_secp256r1_rederive_3arity() {
    let bif_table = BifTable::new();
    let bif2_ref = bif_table
        .lookup("crypto", "generate_key", 2)
        .expect("crypto:generate_key/2 must be registered");
    let bif3_ref = bif_table
        .lookup("crypto", "generate_key", 3)
        .expect("crypto:generate_key/3 must be registered");

    // Generate a fresh key pair.
    let fresh = unwrap_or_panic(
        bif_table.dispatch(bif2_ref, &[atom_term("ecdh"), atom_term("secp256r1")]),
        "generate_key/2 secp256r1",
    );
    let (pub1, priv_bytes_term) = unpack_tuple2(fresh, "fresh generate_key");

    // Re-derive public key from the same private scalar using the 3-arity form.
    let derived = unwrap_or_panic(
        bif_table.dispatch(
            bif3_ref,
            &[atom_term("ecdh"), atom_term("secp256r1"), priv_bytes_term],
        ),
        "generate_key/3 secp256r1 rederive",
    );
    let (pub2, _priv2) = unpack_tuple2(derived, "rederived generate_key");

    // Both public keys must be identical.
    let pub1_bytes = binary_bytes(pub1, "pub1");
    let pub2_bytes = binary_bytes(pub2, "pub2");
    assert_eq!(
        pub1_bytes, pub2_bytes,
        "Re-deriving public key from the same private scalar must produce the same point"
    );

    eprintln!(
        "generate_key_ecdh_secp256r1_rederive_3arity: round-trip OK ({} bytes)",
        pub1_bytes.len()
    );
}

// ---------------------------------------------------------------------------
// RSA 2048 tests
// ---------------------------------------------------------------------------

/// Generate an RSA 2048 key pair and verify round-trip via encrypt/decrypt.
///
/// NOTE: RSA 2048 generation is CPU-intensive (two prime searches).
/// The test is correct but may be slow (~1-3 s on a typical workstation).
#[test]
fn generate_key_rsa_2048_round_trip() {
    let bif_table = BifTable::new();

    let gen_ref = bif_table
        .lookup("crypto", "generate_key", 2)
        .expect("generate_key/2 registered");
    let enc_ref = bif_table
        .lookup("crypto", "public_encrypt", 4)
        .expect("public_encrypt/4 registered");
    let dec_ref = bif_table
        .lookup("crypto", "private_decrypt", 4)
        .expect("private_decrypt/4 registered");

    // Params = {2048, 65537}
    let params = tuple2(int_term(2048), int_term(65537));

    let result = unwrap_or_panic(
        bif_table.dispatch(gen_ref, &[atom_term("rsa"), params]),
        "generate_key(rsa, {2048, 65537})",
    );

    let (pub_list_term, priv_list_term) = unpack_tuple2(result, "generate_key rsa result");

    // Public key list must have exactly 2 elements: [E, N].
    let pub_items = flatten_list(pub_list_term.clone());
    assert_eq!(
        pub_items.len(),
        2,
        "RSA public key must be [E, N] (2 elements)"
    );

    // The pinned OpenSSL 3 path always returns all eight CRT components.
    let priv_items = flatten_list(priv_list_term.clone());
    assert_eq!(
        priv_items.len(),
        8,
        "RSA private key must be [E,N,D,P1,P2,E1,E2,C]"
    );
    let p = term_to_biguint(&priv_items[3]);
    let q = term_to_biguint(&priv_items[4]);
    let coefficient = term_to_biguint(&priv_items[7]);
    assert_ne!(
        coefficient,
        num_bigint::BigUint::from(0_u8),
        "RSA coefficient must never silently degrade to zero"
    );
    assert_eq!(
        (&q * &coefficient) % &p,
        num_bigint::BigUint::from(1_u8),
        "RSA coefficient must be q^-1 mod p, matching OpenSSL rsa-coefficient1"
    );

    // Round-trip: encrypt a short message with the public key, decrypt with private.
    let plaintext: Vec<u8> = b"hello dreamvm rsa".to_vec();

    // --- OAEP round-trip (default OAEP digest is SHA-1, matching OTP/OpenSSL) ---
    // Reuse the freshly generated key to avoid a second slow 2048-bit keygen.
    let oaep_opts = cons(
        tuple2(
            atom_term("rsa_padding"),
            atom_term("rsa_pkcs1_oaep_padding"),
        ),
        nil(),
    );
    let oaep_ct = unwrap_or_panic(
        bif_table.dispatch(
            enc_ref,
            &[
                atom_term("rsa"),
                bin_term(plaintext.clone()),
                pub_list_term.clone(),
                oaep_opts.clone(),
            ],
        ),
        "public_encrypt OAEP",
    );
    let oaep_pt = unwrap_or_panic(
        bif_table.dispatch(
            dec_ref,
            &[atom_term("rsa"), oaep_ct, priv_list_term.clone(), oaep_opts],
        ),
        "private_decrypt OAEP",
    );
    assert_eq!(
        binary_bytes(oaep_pt, "OAEP decrypted"),
        plaintext,
        "RSA OAEP (SHA-1 default) round-trip must recover the plaintext"
    );

    // OAEP with a non-default digest: OTP 29.0.1 accepts any built digest for
    // rsa_oaep_md (probed live -- sha/sha224/sha256/sha384/sha512 all round-trip).
    // The full cross-VM KAT for the digest sweep lives in tests/oaep_padding.rs;
    // here we assert the self round-trip succeeds (was previously a wrong
    // badarg-claim from when DREAM only accepted `sha`).
    let oaep256_opts = cons(
        tuple2(
            atom_term("rsa_padding"),
            atom_term("rsa_pkcs1_oaep_padding"),
        ),
        cons(tuple2(atom_term("rsa_oaep_md"), atom_term("sha256")), nil()),
    );
    let oaep256_ct = unwrap_or_panic(
        bif_table.dispatch(
            enc_ref,
            &[
                atom_term("rsa"),
                bin_term(plaintext.clone()),
                pub_list_term.clone(),
                oaep256_opts.clone(),
            ],
        ),
        "public_encrypt OAEP-sha256",
    );
    let oaep256_pt = unwrap_or_panic(
        bif_table.dispatch(
            dec_ref,
            &[
                atom_term("rsa"),
                oaep256_ct,
                priv_list_term.clone(),
                oaep256_opts,
            ],
        ),
        "private_decrypt OAEP-sha256",
    );
    assert_eq!(
        binary_bytes(oaep256_pt, "OAEP-sha256 decrypted"),
        plaintext,
        "RSA OAEP (sha256) round-trip must recover the plaintext"
    );

    // An *unknown* digest atom for rsa_oaep_md is "Bad digest type" badarg in OTP.
    let bad_md_opts = cons(
        tuple2(
            atom_term("rsa_padding"),
            atom_term("rsa_pkcs1_oaep_padding"),
        ),
        cons(
            tuple2(atom_term("rsa_oaep_md"), atom_term("not_a_digest")),
            nil(),
        ),
    );
    let bad_md = bif_table.dispatch(
        enc_ref,
        &[
            atom_term("rsa"),
            bin_term(plaintext.clone()),
            pub_list_term.clone(),
            bad_md_opts,
        ],
    );
    match bad_md {
        Err(e) => match e.value.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "badarg",
                "an unknown rsa_oaep_md must raise error:badarg"
            ),
            other => panic!("expected badarg atom, got {other:?}"),
        },
        Ok(_) => panic!("unknown rsa_oaep_md must raise badarg, not succeed"),
    }

    // --- PKCS1v1.5 round-trip (Options = [], the default padding) ---
    let pt_term = bin_term(plaintext.clone());
    let opts = nil();

    let ciphertext_term = unwrap_or_panic(
        bif_table.dispatch(
            enc_ref,
            &[atom_term("rsa"), pt_term, pub_list_term, opts.clone()],
        ),
        "public_encrypt",
    );

    let decrypted_term = unwrap_or_panic(
        bif_table.dispatch(
            dec_ref,
            &[atom_term("rsa"), ciphertext_term, priv_list_term, opts],
        ),
        "private_decrypt",
    );

    let decrypted = binary_bytes(decrypted_term, "decrypted plaintext");
    assert_eq!(
        decrypted, plaintext,
        "RSA encrypt/decrypt round-trip must recover original plaintext"
    );

    eprintln!(
        "generate_key_rsa_2048_round_trip: {} elem pub, {} elem priv, round-trip OK",
        pub_items.len(),
        priv_items.len()
    );
}

/// Pin the Erlang wrapper clause and OpenSSL 3 NIF validation order observed
/// on the mise-pinned OTP 29.0.1:
///
/// - a non-`{Bits, Exponent}` RSA parameter is `function_clause`;
/// - `Bits` must fit an unsigned C integer and be at least 256, and that error
///   wins before an invalid exponent is inspected;
/// - after valid bits, a non-binary/non-integer exponent is `badarg`; and
/// - a syntactically accepted exponent rejected by key generation is
///   `error:{error,{"rsa.c",Line},Message}` on OTP's OpenSSL 3 NIF, represented
///   by DREAM's crate-wide bare `error` reason convention. The NIF throws this
///   structured exception, so the wrapper's legacy `error` return-value arm
///   does not translate it to `computation_failed`.
#[test]
fn generate_key_rsa_invalid_order_matches_otp() {
    let table = BifTable::new();
    let generate = table
        .lookup("crypto", "generate_key", 2)
        .expect("generate_key/2 registered");

    assert_error_atom(
        unwrap_result(table.dispatch(generate, &[atom_term("rsa"), atom_term("bad")])),
        "function_clause",
        "RSA wrapper tuple clause",
    );
    assert_error_atom(
        unwrap_result(table.dispatch(
            generate,
            &[atom_term("rsa"), tuple2(atom_term("bad"), atom_term("bad"))],
        )),
        "badarg",
        "invalid bits win before invalid exponent",
    );
    assert_error_atom(
        unwrap_result(table.dispatch(
            generate,
            &[atom_term("rsa"), tuple2(int_term(512), atom_term("bad"))],
        )),
        "badarg",
        "valid bits then invalid exponent",
    );
    assert_error_atom(
        unwrap_result(table.dispatch(
            generate,
            &[
                atom_term("rsa"),
                tuple2(
                    Term::bigint(num_bigint::BigInt::from(1_u64 << 40)),
                    int_term(65_537),
                ),
            ],
        )),
        "badarg",
        "bits outside OTP's unsigned C integer domain",
    );
    assert_error_atom(
        unwrap_result(table.dispatch(
            generate,
            &[atom_term("rsa"), tuple2(int_term(512), int_term(2))],
        )),
        "error",
        "backend-rejected even exponent",
    );
}

// ---------------------------------------------------------------------------
// DH tests
// ---------------------------------------------------------------------------

/// DH with a small known prime (P = 23, G = 5).
/// Verifies Pub == G^Priv mod P.
#[test]
fn generate_key_dh_small_prime_verify_pub() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "generate_key", 2)
        .expect("generate_key/2 registered");

    // Small but valid DH group: P = 23 (prime), G = 5.
    let p_bytes = bin_term(vec![23u8]);
    let g_bytes = bin_term(vec![5u8]);
    let params = list2(p_bytes, g_bytes);

    let result = unwrap_or_panic(
        bif_table.dispatch(bif_ref, &[atom_term("dh"), params]),
        "generate_key(dh, [23, 5])",
    );

    let (pub_term, priv_term) = unpack_tuple2(result, "generate_key dh result");

    let p = num_bigint::BigUint::from(23u32);
    let g = num_bigint::BigUint::from(5u32);

    let pub_val = term_to_biguint(&pub_term);
    let priv_val = term_to_biguint(&priv_term);

    let expected_pub = g.modpow(&priv_val, &p);
    assert_eq!(
        pub_val, expected_pub,
        "DH public key must equal G^Priv mod P. got={pub_val} expected={expected_pub}"
    );

    eprintln!(
        "generate_key_dh_small_prime_verify_pub: priv={priv_val} pub={pub_val} == 5^{priv_val} mod 23"
    );
}

/// DH 3-arity: supply a known private key and verify the public value.
///
/// NOTE -- documented divergence from OTP 29: OTP links OpenSSL 3.0, whose
/// `EVP_PKEY_keygen` ignores a caller-supplied DH private key and randomises,
/// so OTP's `generate_key(dh, [P,G], PrivKey)` is non-deterministic and does
/// not honour `PrivKey` (verified live against OTP 29.0.1). DREAM keeps the more
/// useful deterministic re-derive (`Pub = G^PrivKey mod P`); the divergence is
/// confined to this explicit-private-key path and never reaches the wire. See
/// the `generate_key.rs` module-level "DH" doc. The byte-faithful, deterministic
/// agreement primitive both VMs share is `compute_key(dh, ...)`, pinned in
/// `key_agreement_oracle.rs`.
#[test]
fn generate_key_dh_known_private_3arity() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "generate_key", 3)
        .expect("generate_key/3 registered");

    // P = 23, G = 5, PrivKey = 6 -> Pub = 5^6 mod 23 = 15625 mod 23 = 8.
    let p_bytes = bin_term(vec![23u8]);
    let g_bytes = bin_term(vec![5u8]);
    let params = list2(p_bytes, g_bytes);
    let priv_key = bin_term(vec![6u8]);

    let result = unwrap_or_panic(
        bif_table.dispatch(bif_ref, &[atom_term("dh"), params, priv_key]),
        "generate_key(dh, [23,5], 6)",
    );

    let (pub_term, priv_term) = unpack_tuple2(result, "generate_key dh 3-arity result");
    let pub_val = term_to_biguint(&pub_term);
    let priv_val = term_to_biguint(&priv_term);

    // 5^6 = 15625.  15625 mod 23 = 15625 - 679*23 = 15625 - 15617 = 8.
    assert_eq!(
        pub_val,
        num_bigint::BigUint::from(8u32),
        "5^6 mod 23 must be 8, got {pub_val}"
    );
    assert_eq!(
        priv_val,
        num_bigint::BigUint::from(6u32),
        "private key must be preserved as 6, got {priv_val}"
    );

    eprintln!("generate_key_dh_known_private_3arity: pub={pub_val} priv={priv_val} OK");
}

// ---------------------------------------------------------------------------
// EdDSA Ed25519 tests
// ---------------------------------------------------------------------------

/// Ed25519 key generation: public key is 32 bytes, private key (seed) is 32 bytes.
///
/// OTP source: `lib/crypto/c_src/evp.c:evp_generate_key_nif` (Ed25519 arm).
/// Both keys are raw binaries (no SEC1 header; OTP uses EVP_PKEY_get_raw_public_key
/// / EVP_PKEY_get_raw_private_key which return the 32-byte RFC 8032 values).
#[test]
fn generate_key_eddsa_ed25519_shapes() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "generate_key", 2)
        .expect("crypto:generate_key/2 must be registered");

    let result = unwrap_or_panic(
        bif_table.dispatch(bif_ref, &[atom_term("eddsa"), atom_term("ed25519")]),
        "generate_key(eddsa, ed25519)",
    );

    let (pub_term, priv_term) = unpack_tuple2(result, "generate_key(eddsa, ed25519)");
    let pub_bytes = binary_bytes(pub_term, "eddsa ed25519 public key");
    let priv_bytes = binary_bytes(priv_term, "eddsa ed25519 private key");

    // Ed25519 public key: 32 bytes (raw, no SEC1 prefix).
    assert_eq!(pub_bytes.len(), 32, "Ed25519 public key must be 32 bytes");

    // Ed25519 private key: 32-byte seed (RFC 8032).
    assert_eq!(
        priv_bytes.len(),
        32,
        "Ed25519 private key seed must be 32 bytes"
    );

    // Public key must not be all zeros (sanity check).
    assert!(
        pub_bytes.iter().any(|&b| b != 0),
        "Ed25519 public key must not be all zeros"
    );

    eprintln!(
        "generate_key_eddsa_ed25519_shapes: pub={} priv={} bytes",
        pub_bytes.len(),
        priv_bytes.len()
    );
}

/// 3-arity: re-derive Ed25519 public key from a known private seed.
/// Supplying the same seed to generate_key/3 must produce the same public key
/// as the original generate_key/2 call.
///
/// OTP source: `lib/crypto/src/crypto.erl:generate_key/3` (eddsa arm) ->
///             `evp_generate_key_nif(ed25519, PrivKey)`.
#[test]
fn generate_key_eddsa_ed25519_rederive_3arity() {
    let bif_table = BifTable::new();
    let bif2_ref = bif_table
        .lookup("crypto", "generate_key", 2)
        .expect("crypto:generate_key/2 must be registered");
    let bif3_ref = bif_table
        .lookup("crypto", "generate_key", 3)
        .expect("crypto:generate_key/3 must be registered");

    // Generate a fresh Ed25519 key pair.
    let fresh = unwrap_or_panic(
        bif_table.dispatch(bif2_ref, &[atom_term("eddsa"), atom_term("ed25519")]),
        "generate_key/2 ed25519",
    );
    let (pub1, priv_seed_term) = unpack_tuple2(fresh, "fresh ed25519 generate_key");

    // Re-derive public key from the same seed via 3-arity form.
    let derived = unwrap_or_panic(
        bif_table.dispatch(
            bif3_ref,
            &[atom_term("eddsa"), atom_term("ed25519"), priv_seed_term],
        ),
        "generate_key/3 ed25519 rederive",
    );
    let (pub2, _priv2) = unpack_tuple2(derived, "rederived ed25519 generate_key");

    // Both public keys must be identical.
    let pub1_bytes = binary_bytes(pub1, "pub1 ed25519");
    let pub2_bytes = binary_bytes(pub2, "pub2 ed25519");
    assert_eq!(
        pub1_bytes, pub2_bytes,
        "Re-deriving Ed25519 public key from the same seed must produce the same key"
    );

    eprintln!(
        "generate_key_eddsa_ed25519_rederive_3arity: round-trip OK ({} bytes)",
        pub1_bytes.len()
    );
}

/// Ed448 in the DEFAULT (pure-Rust) build is not implemented (ring 0.17 does not
/// expose EVP_PKEY_ED448); `generate_key(eddsa, ed448)` must raise `error:notsup`
/// rather than panic or badarg.
///
/// With the `c-openssl` feature (ADR 0026) Ed448 IS backed, so it generates a
/// fresh 57-byte keypair instead. The byte-exact ed448 parity lives in
/// `tests/c_openssl_backend.rs`.
#[test]
fn generate_key_eddsa_ed448_returns_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "generate_key", 2)
        .expect("crypto:generate_key/2 registered");

    let result =
        unwrap_result(bif_table.dispatch(bif_ref, &[atom_term("eddsa"), atom_term("ed448")]));

    if cfg!(feature = "c-openssl") {
        let out = result.expect("ed448 keygen must succeed under c-openssl");
        match out.into_repr_owned() {
            ReprOwned::Tuple(parts) if parts.len() == 2 => {
                for part in parts {
                    match part.into_repr_owned() {
                        ReprOwned::Binary(b) => assert_eq!(b.len(), 57, "ed448 key is 57 bytes"),
                        other => panic!("expected Binary key, got {other:?}"),
                    }
                }
            }
            other => panic!("expected {{Pub, Priv}} tuple, got {other:?}"),
        }
        return;
    }

    let err = result.expect_err("ed448 must raise notsup");
    let reason = match err.value.into_repr_owned() {
        ReprOwned::Atom(a) => a.atom().as_str().to_string(),
        other => panic!("expected atom reason, got {other:?}"),
    };
    assert_eq!(
        reason, "notsup",
        "ed448 must raise error:notsup (ring 0.17 does not expose Ed448)"
    );

    eprintln!("generate_key_eddsa_ed448_returns_notsup: error:notsup as expected");
}

#[test]
fn generate_key_x448_uses_safe_rust_backend() {
    let bif_table = BifTable::new();
    let bif2_ref = bif_table
        .lookup("crypto", "generate_key", 2)
        .expect("generate_key/2 registered");
    let bif3_ref = bif_table
        .lookup("crypto", "generate_key", 3)
        .expect("generate_key/3 registered");

    // X448 is backed by the pure-Rust `x448` crate on every build. Exercise the
    // randomized /2 path here; fixed-key OTP vectors live in x448_oracle.rs.
    let fresh = unwrap_or_panic(
        bif_table.dispatch(bif2_ref, &[atom_term("ecdh"), atom_term("x448")]),
        "generate_key/2 x448",
    );
    let (fresh_public, fresh_private) = unpack_tuple2(fresh, "fresh x448 keypair");
    let fresh_public = binary_bytes(fresh_public, "x448 public key");
    let fresh_private = binary_bytes(fresh_private, "x448 private key");
    assert_eq!(fresh_public.len(), 56, "X448 public key must be 56 bytes");
    assert_eq!(fresh_private.len(), 56, "X448 private key must be 56 bytes");

    // The returned private scalar is intentionally unclamped, matching OTP.
    // Supplying it to /3 must reproduce both halves byte-for-byte.
    let derived = unwrap_or_panic(
        bif_table.dispatch(
            bif3_ref,
            &[
                atom_term("ecdh"),
                atom_term("x448"),
                bin_term(fresh_private.clone()),
            ],
        ),
        "generate_key/3 x448 rederive",
    );
    let (derived_public, derived_private) = unpack_tuple2(derived, "derived x448 keypair");
    assert_eq!(
        binary_bytes(derived_public, "derived x448 public key"),
        fresh_public,
        "X448 /3 must re-derive the same public key"
    );
    assert_eq!(
        binary_bytes(derived_private, "derived x448 private key"),
        fresh_private,
        "X448 /3 must return the supplied private key unchanged"
    );
}

// ---------------------------------------------------------------------------
// ECDH X25519 (RFC 7748 known-answer vectors, cross-checked live against
// OTP 29.0.1: byte order matches OTP's raw 32-byte little-endian encoding).
// ---------------------------------------------------------------------------

/// Decode a lowercase-hex string into bytes (test-local; the crate proper does
/// not need a hex decoder).
fn unhex(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "hex string must have even length"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

#[test]
fn generate_key_x25519_derives_rfc7748_public_key() {
    // RFC 7748 6.1: Alice's private scalar -> her public key. OTP 29.0.1 returns
    // exactly this public key for generate_key(ecdh, x25519, AlicePriv).
    let alice_priv = unhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    let alice_pub_expected =
        unhex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");

    let tbl = BifTable::new();
    let gen3 = tbl
        .lookup("crypto", "generate_key", 3)
        .expect("generate_key/3 registered");
    let res = unwrap_or_panic(
        tbl.dispatch(
            gen3,
            &[
                atom_term("ecdh"),
                atom_term("x25519"),
                bin_term(alice_priv.clone()),
            ],
        ),
        "generate_key(ecdh, x25519, AlicePriv)",
    );
    let (pub_t, priv_t) = unpack_tuple2(res, "x25519 keypair");
    let pub_bytes = binary_bytes(pub_t, "x25519 public");
    let priv_bytes = binary_bytes(priv_t, "x25519 private");

    assert_eq!(pub_bytes.len(), 32, "x25519 public key is 32 bytes");
    assert_eq!(priv_bytes.len(), 32, "x25519 private key is 32 bytes");
    assert_eq!(
        pub_bytes, alice_pub_expected,
        "x25519 public key must match RFC 7748 6.1 (and OTP byte order)"
    );
    assert_eq!(
        priv_bytes, alice_priv,
        "3-arity form round-trips the supplied private scalar (OTP: priv_roundtrip)"
    );
}

#[test]
fn generate_key_x25519_random_shapes() {
    let tbl = BifTable::new();
    let gen2 = tbl
        .lookup("crypto", "generate_key", 2)
        .expect("generate_key/2 registered");
    let res = unwrap_or_panic(
        tbl.dispatch(gen2, &[atom_term("ecdh"), atom_term("x25519")]),
        "generate_key(ecdh, x25519)",
    );
    let (pub_t, priv_t) = unpack_tuple2(res, "x25519 keypair");
    assert_eq!(binary_bytes(pub_t, "pub").len(), 32);
    assert_eq!(binary_bytes(priv_t, "priv").len(), 32);
}

#[test]
fn compute_key_x25519_rfc7748_shared_secret() {
    // RFC 7748 6.1 full vector.
    let alice_priv = unhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    let alice_pub = unhex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");
    let bob_priv = unhex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
    let bob_pub = unhex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
    let shared_expected = unhex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");

    let tbl = BifTable::new();
    let compute = tbl
        .lookup("crypto", "compute_key", 4)
        .expect("compute_key/4 registered");

    // Alice computes with Bob's public + her private.
    let s_alice = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                compute,
                &[
                    atom_term("ecdh"),
                    bin_term(bob_pub),
                    bin_term(alice_priv),
                    atom_term("x25519"),
                ],
            ),
            "compute_key alice",
        ),
        "alice shared",
    );
    // Bob computes with Alice's public + his private.
    let s_bob = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                compute,
                &[
                    atom_term("ecdh"),
                    bin_term(alice_pub),
                    bin_term(bob_priv),
                    atom_term("x25519"),
                ],
            ),
            "compute_key bob",
        ),
        "bob shared",
    );

    assert_eq!(
        s_alice, shared_expected,
        "X25519 shared secret must match RFC 7748 6.1 (and OTP byte order)"
    );
    assert_eq!(s_alice, s_bob, "both sides derive the same shared secret");
}

#[test]
fn compute_key_x25519_round_trip_random() {
    let tbl = BifTable::new();
    let gen2 = tbl.lookup("crypto", "generate_key", 2).unwrap();
    let compute = tbl.lookup("crypto", "compute_key", 4).unwrap();

    let (pub_a, priv_a) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(gen2, &[atom_term("ecdh"), atom_term("x25519")]),
            "gen a",
        ),
        "a",
    );
    let (pub_b, priv_b) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(gen2, &[atom_term("ecdh"), atom_term("x25519")]),
            "gen b",
        ),
        "b",
    );

    let s1 = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                compute,
                &[atom_term("ecdh"), pub_b, priv_a, atom_term("x25519")],
            ),
            "compute a",
        ),
        "s1",
    );
    let s2 = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                compute,
                &[atom_term("ecdh"), pub_a, priv_b, atom_term("x25519")],
            ),
            "compute b",
        ),
        "s2",
    );
    assert_eq!(s1, s2, "ECDH shared secrets agree");
    assert_eq!(s1.len(), 32);
}

#[test]
fn compute_key_ecdh_secp256r1_round_trip() {
    // P-256 ECDH: generate two keypairs, both sides derive the same 32-byte
    // X-coordinate shared secret. (OTP compute_key(ecdh, Pub, Priv, secp256r1)
    // returns the 32-byte X-coordinate, verified live against OTP 29.0.1.)
    let tbl = BifTable::new();
    let gen2 = tbl.lookup("crypto", "generate_key", 2).unwrap();
    let compute = tbl.lookup("crypto", "compute_key", 4).unwrap();

    let (pub_a, priv_a) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(gen2, &[atom_term("ecdh"), atom_term("secp256r1")]),
            "gen a",
        ),
        "a",
    );
    let (pub_b, priv_b) = unpack_tuple2(
        unwrap_or_panic(
            tbl.dispatch(gen2, &[atom_term("ecdh"), atom_term("secp256r1")]),
            "gen b",
        ),
        "b",
    );

    let s1 = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                compute,
                &[atom_term("ecdh"), pub_b, priv_a, atom_term("secp256r1")],
            ),
            "compute a",
        ),
        "s1",
    );
    let s2 = binary_bytes(
        unwrap_or_panic(
            tbl.dispatch(
                compute,
                &[atom_term("ecdh"), pub_a, priv_b, atom_term("secp256r1")],
            ),
            "compute b",
        ),
        "s2",
    );
    assert_eq!(s1, s2, "P-256 ECDH shared secrets agree");
    assert_eq!(
        s1.len(),
        32,
        "P-256 shared secret is the 32-byte X-coordinate"
    );
}

#[test]
fn generate_key_unknown_type_returns_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "generate_key", 2)
        .expect("generate_key/2 registered");

    let result =
        unwrap_result(bif_table.dispatch(bif_ref, &[atom_term("unsupported_key_type"), nil()]));

    let err = result.expect_err("an unknown key type must raise notsup");
    let reason = match err.value.into_repr_owned() {
        ReprOwned::Atom(a) => a.atom().as_str().to_string(),
        other => panic!("expected atom reason, got {other:?}"),
    };
    assert_eq!(
        reason, "notsup",
        "an unknown key type must raise error:notsup"
    );

    eprintln!("generate_key_unknown_type_returns_notsup: error:notsup as expected");
}

/// A recognised `ecdh` curve with no backend in this build still raises
/// `error:notsup`. The brainpool curves are `c-openssl`-only per ADR 0026, so
/// the default build has no implementation to reach.
///
/// This is the companion to `generate_key_x448_uses_safe_rust_backend`: X448
/// stopped being a `notsup` case once it shipped in the safe-Rust default, and
/// the notsup path still needs a curve that genuinely lacks a backend.
#[test]
#[cfg(not(feature = "c-openssl"))]
fn generate_key_ecdh_brainpool_without_openssl_returns_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "generate_key", 2)
        .expect("generate_key/2 registered");

    let result = unwrap_result(
        bif_table.dispatch(bif_ref, &[atom_term("ecdh"), atom_term("brainpoolP256r1")]),
    );

    let err = result.expect_err("brainpoolP256r1 must raise notsup without the OpenSSL backend");
    let reason = match err.value.into_repr_owned() {
        ReprOwned::Atom(a) => a.atom().as_str().to_string(),
        other => panic!("expected atom reason, got {other:?}"),
    };
    assert_eq!(
        reason, "notsup",
        "an ecdh curve with no backend must raise error:notsup"
    );
}

/// OTP only defines `generate_key(rsa, Params, PrivKeyIn)` for
/// `PrivKeyIn = undefined`; any other third argument matches no clause and
/// raises `function_clause`. DREAM must not silently ignore the argument and
/// generate a fresh key.
///
/// Verified against OTP 29.0.1:
///   catch crypto:generate_key(rsa, {256, 65537}, 7)
///     -> {'EXIT', {function_clause, ...}}
///
/// Uses a small modulus so that, if the guard were missing, the bug would still
/// surface quickly rather than spending seconds on a 2048-bit keygen.
#[test]
fn generate_key_rsa_3arity_non_undefined_is_function_clause() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "generate_key", 3)
        .expect("generate_key/3 registered");

    let params = tuple2(int_term(256), int_term(65537));
    let result =
        unwrap_result(bif_table.dispatch(bif_ref, &[atom_term("rsa"), params, int_term(7)]));

    let err = result.expect_err("rsa/3 with non-undefined PrivKeyIn must raise");
    let reason = match err.value.into_repr_owned() {
        ReprOwned::Atom(a) => a.atom().as_str().to_string(),
        other => panic!("expected atom reason, got {other:?}"),
    };
    assert_eq!(
        reason, "function_clause",
        "rsa generate_key/3 with a non-undefined third arg must raise \
         error:function_clause, matching OTP's missing-clause behaviour"
    );

    eprintln!(
        "generate_key_rsa_3arity_non_undefined_is_function_clause: \
         error:function_clause as expected"
    );
}
