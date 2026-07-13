//! `crypto:supports(rsa_opts)` accuracy test -- every opt DREAM wires must be
//! advertised, and claimed opts must actually work.
//!
//! ## Gap being closed
//!
//! Before this chunk `crypto:supports(rsa_opts)` returned only:
//! `[rsa_pkcs1_padding, rsa_pkcs1_pss_padding]`.
//!
//! OTP 29.0.1 (probed live, mise-pinned) returns:
//! `[rsa_pkcs1_pss_padding, rsa_pss_saltlen, rsa_mgf1_md,
//!   rsa_pkcs1_oaep_padding, rsa_oaep_label, rsa_oaep_md,
//!   signature_md, rsa_pkcs1_padding, rsa_x931_padding, rsa_no_padding]`.
//!
//! DREAM's BIF implementation in `pubkey.rs` wires:
//! - `rsa_pkcs1_padding`       (all paths -- default for encrypt/decrypt)
//! - `rsa_pkcs1_pss_padding`   (sign/verify PSS path)
//! - `rsa_pkcs1_oaep_padding`  (public_encrypt/private_decrypt OAEP path)
//! - `rsa_no_padding`          (raw RSA primitive, both directions)
//! - `rsa_oaep_md`             (OAEP digest override)
//! - `rsa_mgf1_md`             (MGF1 digest override, PSS and OAEP)
//! - `rsa_oaep_label`          (OAEP label bytes)
//! - `rsa_pss_saltlen`         (PSS sign/verify salt length)
//!
//! The optional OpenSSL backend adds X9.31 signatures and advertises
//! `rsa_x931_padding` only in that build. `signature_md` remains absent.
//!
//! The `supports_rsa_opts_advertises_all_wired_opts` test is RED before the
//! supports.rs fix (only 2 opts advertised; 6 wired opts missing).
//!
//! OTP source: `lib/crypto/src/crypto.erl:supports/1` (`rsa_opts` arm),
//!             `lib/crypto/c_src/pkey.c:get_pkey_crypt_options`.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprOwned, Term};
use erly_symbols::Atom;

fn atom_term(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("valid atom"))
}

fn bin_term(b: Vec<u8>) -> Term {
    Term::binary(b)
}

fn int_term(n: i64) -> Term {
    Term::int(n)
}

fn nil() -> Term {
    Term::nil()
}

fn cons(h: Term, t: Term) -> Term {
    Term::cons(h, t)
}

fn tuple2(a: Term, b: Term) -> Term {
    Term::tuple(vec![a, b])
}

fn list2(a: Term, b: Term) -> Term {
    cons(a, cons(b, nil()))
}

fn unwrap_ok(r: Result<NativeOutcome, dreamvm_error::Exception>, ctx: &str) -> Term {
    match r {
        Ok(NativeOutcome::Return(t)) => t,
        Ok(_) => panic!("{ctx}: unexpected non-Term NativeOutcome"),
        Err(e) => panic!("{ctx}: exception {:?}", e.value),
    }
}

fn collect_atoms(t: Term) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = t;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(h, tl) => {
                if let ReprOwned::Atom(a) = h.into_repr_owned() {
                    out.push(a.atom().as_str().to_string());
                }
                cur = tl;
            }
            other => panic!("expected proper list of atoms; got {other:?}"),
        }
    }
    out
}

fn binary_bytes(t: Term, ctx: &str) -> Vec<u8> {
    match t.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("{ctx}: expected Binary, got {other:?}"),
    }
}

fn unpack_tuple2(t: Term, ctx: &str) -> (Term, Term) {
    match t.into_repr_owned() {
        ReprOwned::Tuple(v) if v.len() == 2 => {
            let mut it = v.into_iter();
            (it.next().unwrap(), it.next().unwrap())
        }
        other => panic!("{ctx}: expected 2-tuple, got {other:?}"),
    }
}

// Use a real 2048-bit keypair from the `generate_key` BIF.
fn make_rsa_keypair(tbl: &BifTable) -> (Term, Term) {
    let gen2 = tbl.lookup("crypto", "generate_key", 2).unwrap();
    let params = tuple2(int_term(2048), int_term(65537));
    let result = unwrap_ok(
        tbl.dispatch(gen2, &[atom_term("rsa"), params]),
        "generate_key(rsa, {2048, 65537})",
    );
    unpack_tuple2(result, "rsa keypair")
}

// ---------------------------------------------------------------------------
// The core test: supports(rsa_opts) must advertise all wired opts.
// This test is RED before the supports.rs fix.
// ---------------------------------------------------------------------------

/// `crypto:supports(rsa_opts)` must advertise every opt that DREAM's pubkey.rs
/// BIF implementation actually accepts in `public_encrypt`/`private_decrypt`/
/// `sign`/`verify`. A claimed-but-not-advertised opt is a lie-by-omission:
/// callers probe `supports(rsa_opts)` to decide whether to use an option.
///
/// OTP 29.0.1 (probed live, mise-pinned) advertises:
///   rsa_pkcs1_pss_padding, rsa_pss_saltlen, rsa_mgf1_md,
///   rsa_pkcs1_oaep_padding, rsa_oaep_label, rsa_oaep_md,
///   signature_md, rsa_pkcs1_padding, rsa_x931_padding, rsa_no_padding
///
/// DREAM's default build wires all but rsa_x931_padding and signature_md.
/// X9.31 is added by `c-openssl`; these eight always-on opts must appear in
/// every build.
#[test]
fn supports_rsa_opts_advertises_all_wired_opts() {
    let tbl = BifTable::new();
    let supports1 = tbl.lookup("crypto", "supports", 1).unwrap();
    let result = unwrap_ok(
        tbl.dispatch(supports1, &[atom_term("rsa_opts")]),
        "supports(rsa_opts)",
    );
    let advertised = collect_atoms(result);

    // These eight opts are wired in pubkey.rs; they must all be advertised.
    let required = [
        "rsa_pkcs1_padding",
        "rsa_pkcs1_pss_padding",
        "rsa_pkcs1_oaep_padding",
        "rsa_no_padding",
        "rsa_oaep_md",
        "rsa_mgf1_md",
        "rsa_oaep_label",
        "rsa_pss_saltlen",
    ];
    for opt in &required {
        assert!(
            advertised.contains(&opt.to_string()),
            "supports(rsa_opts) must advertise {opt} (wired in pubkey.rs); \
             full list: {advertised:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Smoke-verification: each advertised opt must actually work when used.
// These tests verify that the advertisement is not phantom (claimed-but-broken
// is worse than honestly absent).
// ---------------------------------------------------------------------------

/// `rsa_pkcs1_oaep_padding` is advertised and works: OAEP encrypt/decrypt
/// round-trips the plaintext. Verifies the advertisement is not phantom.
#[test]
fn rsa_pkcs1_oaep_padding_advertised_and_works() {
    let tbl = BifTable::new();
    let (pub_key, priv_key) = make_rsa_keypair(&tbl);
    let enc4 = tbl.lookup("crypto", "public_encrypt", 4).unwrap();
    let dec4 = tbl.lookup("crypto", "private_decrypt", 4).unwrap();

    let pt = b"oaep smoke test".to_vec();
    let opts = cons(
        tuple2(
            atom_term("rsa_padding"),
            atom_term("rsa_pkcs1_oaep_padding"),
        ),
        nil(),
    );

    let ct = unwrap_ok(
        tbl.dispatch(
            enc4,
            &[
                atom_term("rsa"),
                bin_term(pt.clone()),
                pub_key,
                opts.clone(),
            ],
        ),
        "public_encrypt oaep",
    );
    let recovered = binary_bytes(
        unwrap_ok(
            tbl.dispatch(dec4, &[atom_term("rsa"), ct, priv_key, opts]),
            "private_decrypt oaep",
        ),
        "oaep plaintext",
    );
    assert_eq!(
        recovered, pt,
        "rsa_pkcs1_oaep_padding round-trip must recover plaintext"
    );
}

/// `rsa_no_padding` is advertised and works: a raw RSA op over a properly-sized
/// block round-trips (public encrypt -> private decrypt restores the input).
#[test]
fn rsa_no_padding_advertised_and_works() {
    let tbl = BifTable::new();
    let (pub_key, priv_key) = make_rsa_keypair(&tbl);
    let enc4 = tbl.lookup("crypto", "public_encrypt", 4).unwrap();
    let dec4 = tbl.lookup("crypto", "private_decrypt", 4).unwrap();

    // rsa_no_padding requires input == modulus size (256 bytes for 2048-bit).
    // Use a block of zeros with a trailing 1 (a valid non-zero integer < n).
    let mut block = vec![0u8; 256];
    block[255] = 0x01;
    let opts = cons(
        tuple2(atom_term("rsa_padding"), atom_term("rsa_no_padding")),
        nil(),
    );

    let ct = unwrap_ok(
        tbl.dispatch(
            enc4,
            &[
                atom_term("rsa"),
                bin_term(block.clone()),
                pub_key,
                opts.clone(),
            ],
        ),
        "public_encrypt no_padding",
    );
    let recovered = binary_bytes(
        unwrap_ok(
            tbl.dispatch(dec4, &[atom_term("rsa"), ct, priv_key, opts]),
            "private_decrypt no_padding",
        ),
        "no_padding plaintext",
    );
    assert_eq!(
        recovered, block,
        "rsa_no_padding round-trip must recover the input block"
    );
}

/// `rsa_oaep_md` is advertised and works: OAEP with an explicit SHA-256 OAEP
/// digest round-trips.
#[test]
fn rsa_oaep_md_advertised_and_works() {
    let tbl = BifTable::new();
    let (pub_key, priv_key) = make_rsa_keypair(&tbl);
    let enc4 = tbl.lookup("crypto", "public_encrypt", 4).unwrap();
    let dec4 = tbl.lookup("crypto", "private_decrypt", 4).unwrap();

    let pt = b"oaep_md smoke".to_vec();
    let opts = cons(
        tuple2(
            atom_term("rsa_padding"),
            atom_term("rsa_pkcs1_oaep_padding"),
        ),
        cons(tuple2(atom_term("rsa_oaep_md"), atom_term("sha256")), nil()),
    );

    let ct = unwrap_ok(
        tbl.dispatch(
            enc4,
            &[
                atom_term("rsa"),
                bin_term(pt.clone()),
                pub_key,
                opts.clone(),
            ],
        ),
        "public_encrypt oaep_md=sha256",
    );
    let recovered = binary_bytes(
        unwrap_ok(
            tbl.dispatch(dec4, &[atom_term("rsa"), ct, priv_key, opts]),
            "private_decrypt oaep_md=sha256",
        ),
        "oaep_md plaintext",
    );
    assert_eq!(
        recovered, pt,
        "rsa_oaep_md (sha256) round-trip must recover plaintext"
    );
}

/// `rsa_mgf1_md` is advertised and works: PSS sign/verify with explicit MGF1
/// digest round-trips (DREAM wires rsa_mgf1_md in the PSS sign path).
#[test]
fn rsa_mgf1_md_advertised_and_works() {
    let tbl = BifTable::new();
    let (pub_key, priv_key) = make_rsa_keypair(&tbl);
    let sign5 = tbl.lookup("crypto", "sign", 5).unwrap();
    let verify6 = tbl.lookup("crypto", "verify", 6).unwrap();

    let msg = b"mgf1_md smoke".to_vec();
    let sign_opts = cons(
        tuple2(atom_term("rsa_padding"), atom_term("rsa_pkcs1_pss_padding")),
        cons(tuple2(atom_term("rsa_mgf1_md"), atom_term("sha256")), nil()),
    );
    let verify_opts = sign_opts.clone();

    let sig = binary_bytes(
        unwrap_ok(
            tbl.dispatch(
                sign5,
                &[
                    atom_term("rsa"),
                    atom_term("sha256"),
                    bin_term(msg.clone()),
                    priv_key,
                    sign_opts,
                ],
            ),
            "sign pss mgf1_md=sha256",
        ),
        "pss sig",
    );
    let v = unwrap_ok(
        tbl.dispatch(
            verify6,
            &[
                atom_term("rsa"),
                atom_term("sha256"),
                bin_term(msg),
                bin_term(sig),
                pub_key,
                verify_opts,
            ],
        ),
        "verify pss mgf1_md=sha256",
    );
    assert!(
        matches!(v.into_repr_owned(), ReprOwned::Atom(a) if a.atom().as_str() == "true"),
        "rsa_mgf1_md PSS sign+verify round-trip must verify true"
    );
}

/// `rsa_pss_saltlen` is advertised and works: PSS sign/verify with an explicit
/// salt length of 32 bytes round-trips.
#[test]
fn rsa_pss_saltlen_advertised_and_works() {
    let tbl = BifTable::new();
    let (pub_key, priv_key) = make_rsa_keypair(&tbl);
    let sign5 = tbl.lookup("crypto", "sign", 5).unwrap();
    let verify6 = tbl.lookup("crypto", "verify", 6).unwrap();

    let msg = b"pss saltlen smoke".to_vec();
    let sign_opts = cons(
        tuple2(atom_term("rsa_padding"), atom_term("rsa_pkcs1_pss_padding")),
        cons(tuple2(atom_term("rsa_pss_saltlen"), int_term(32)), nil()),
    );
    let verify_opts = sign_opts.clone();

    let sig = binary_bytes(
        unwrap_ok(
            tbl.dispatch(
                sign5,
                &[
                    atom_term("rsa"),
                    atom_term("sha256"),
                    bin_term(msg.clone()),
                    priv_key,
                    sign_opts,
                ],
            ),
            "sign pss saltlen=32",
        ),
        "pss saltlen sig",
    );
    let v = unwrap_ok(
        tbl.dispatch(
            verify6,
            &[
                atom_term("rsa"),
                atom_term("sha256"),
                bin_term(msg),
                bin_term(sig),
                pub_key,
                verify_opts,
            ],
        ),
        "verify pss saltlen=32",
    );
    assert!(
        matches!(v.into_repr_owned(), ReprOwned::Atom(a) if a.atom().as_str() == "true"),
        "rsa_pss_saltlen=32 PSS sign+verify must verify true"
    );
}

/// `rsa_oaep_label` is advertised and works: OAEP with a non-empty label
/// round-trips encrypt/decrypt.
#[test]
fn rsa_oaep_label_advertised_and_works() {
    let tbl = BifTable::new();
    let (pub_key, priv_key) = make_rsa_keypair(&tbl);
    let enc4 = tbl.lookup("crypto", "public_encrypt", 4).unwrap();
    let dec4 = tbl.lookup("crypto", "private_decrypt", 4).unwrap();

    let pt = b"oaep label smoke".to_vec();
    let label = bin_term(b"test-label".to_vec());
    let opts = cons(
        tuple2(
            atom_term("rsa_padding"),
            atom_term("rsa_pkcs1_oaep_padding"),
        ),
        cons(tuple2(atom_term("rsa_oaep_label"), label), nil()),
    );

    let ct = unwrap_ok(
        tbl.dispatch(
            enc4,
            &[
                atom_term("rsa"),
                bin_term(pt.clone()),
                pub_key,
                opts.clone(),
            ],
        ),
        "public_encrypt oaep_label",
    );
    let recovered = binary_bytes(
        unwrap_ok(
            tbl.dispatch(dec4, &[atom_term("rsa"), ct, priv_key, opts]),
            "private_decrypt oaep_label",
        ),
        "oaep_label plaintext",
    );
    assert_eq!(
        recovered, pt,
        "rsa_oaep_label round-trip must recover plaintext"
    );
}

/// OTP/OpenSSL do not support X9.31 as an encryption padding in the pinned
/// build. DREAM reserves it for signatures and rejects it on the crypt path.
#[test]
fn rsa_x931_crypt_path_returns_notsup() {
    let tbl = BifTable::new();
    let (pub_key, _priv_key) = make_rsa_keypair(&tbl);
    let enc4 = tbl.lookup("crypto", "public_encrypt", 4).unwrap();

    let opts = cons(
        tuple2(atom_term("rsa_padding"), atom_term("rsa_x931_padding")),
        nil(),
    );
    let result = tbl.dispatch(
        enc4,
        &[atom_term("rsa"), bin_term(b"msg".to_vec()), pub_key, opts],
    );
    match result {
        Err(e) => {
            let reason = e.value.into_repr_owned();
            assert!(
                matches!(&reason, ReprOwned::Atom(a) if a.atom().as_str() == "notsup"),
                "X9.31 encryption must raise notsup, got {reason:?}"
            );
        }
        Ok(_) => panic!("X9.31 is not an encryption padding in the pinned OTP build"),
    }
}

#[test]
#[cfg(not(feature = "c-openssl"))]
fn rsa_x931_signature_without_openssl_returns_notsup() {
    let tbl = BifTable::new();
    let (_pub_key, priv_key) = make_rsa_keypair(&tbl);
    let sign5 = tbl.lookup("crypto", "sign", 5).unwrap();
    let opts = cons(
        tuple2(atom_term("rsa_padding"), atom_term("rsa_x931_padding")),
        nil(),
    );
    let result = tbl.dispatch(
        sign5,
        &[
            atom_term("rsa"),
            atom_term("sha256"),
            bin_term(b"message".to_vec()),
            priv_key,
            opts,
        ],
    );

    let error = result.expect_err("the default build has no X9.31 backend");
    assert!(matches!(
        error.value.into_repr_owned(),
        ReprOwned::Atom(reason) if reason.atom().as_str() == "notsup"
    ));
}

// ---------------------------------------------------------------------------
// Ed25519 sign round-trip: additional RFC 8032 vectors (TEST 1 and TEST 3)
// to supplement the existing eddsa_verify.rs.
// ---------------------------------------------------------------------------

/// RFC 8032 Section 7.1 TEST 1 (empty message, zero-seed vector).
/// Ed25519 is deterministic; DREAM must reproduce this KAT byte-exactly.
///
/// Source: https://www.rfc-editor.org/rfc/rfc8032#section-7.1 (TEST 1)
#[test]
fn ed25519_rfc8032_test1_kat() {
    let tbl = BifTable::new();
    let sign4 = tbl.lookup("crypto", "sign", 4).unwrap();
    let verify5 = tbl.lookup("crypto", "verify", 5).unwrap();

    // TEST 1 vectors from RFC 8032 Section 7.1 (OTP crypto_SUITE.erl confirmed).
    // Secret (seed): the 32-byte private key seed.
    let secret = hex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
    let pub_key = hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
    let msg: Vec<u8> = vec![]; // empty message
    let sig_expected = hex("e5564300c360ac729086e2cc806e828a\
         84877f1eb8e5d974d873e06522490155\
         5fb8821590a33bacc61e39701cf9b46b\
         d25bf5f0595bbe24655141438e7a100b");

    let sig = match tbl.dispatch(
        sign4,
        &[
            atom_term("eddsa"),
            atom_term("none"),
            bin_term(msg.clone()),
            list2(bin_term(secret), atom_term("ed25519")),
        ],
    ) {
        Ok(NativeOutcome::Return(t)) => match t.into_repr_owned() {
            ReprOwned::Binary(b) => b,
            other => panic!("sign returned non-binary: {other:?}"),
        },
        Ok(_) => panic!("sign trapped"),
        Err(e) => panic!("sign error: {:?}", e.value),
    };

    assert_eq!(
        sig, sig_expected,
        "DREAM must reproduce RFC 8032 TEST 1 Ed25519 KAT byte-exactly"
    );

    let v = match tbl.dispatch(
        verify5,
        &[
            atom_term("eddsa"),
            atom_term("none"),
            bin_term(msg),
            bin_term(sig),
            list2(bin_term(pub_key), atom_term("ed25519")),
        ],
    ) {
        Ok(NativeOutcome::Return(t)) => {
            matches!(t.into_repr_owned(), ReprOwned::Atom(a) if a.atom().as_str() == "true")
        }
        Ok(_) => panic!("verify trapped"),
        Err(e) => panic!("verify error: {:?}", e.value),
    };
    assert!(v, "RFC 8032 TEST 1 signature must verify true");
}

/// RFC 8032 Section 7.1 TEST 3 (2-byte message).
/// An independent KAT -- a different message and key than TEST 1 or TEST 2.
///
/// Source: https://www.rfc-editor.org/rfc/rfc8032#section-7.1 (TEST 3)
#[test]
fn ed25519_rfc8032_test3_kat() {
    let tbl = BifTable::new();
    let sign4 = tbl.lookup("crypto", "sign", 4).unwrap();
    let verify5 = tbl.lookup("crypto", "verify", 5).unwrap();

    // TEST 3 vectors from RFC 8032 Section 7.1
    let secret = hex("c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7");
    let pub_key = hex("fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025");
    let msg = hex("af82");
    let sig_expected = hex("6291d657deec24024827e69c3abe01a3\
         0ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc659\
         4a7c15e9716ed28dc027beceea1ec40a");

    let sig = match tbl.dispatch(
        sign4,
        &[
            atom_term("eddsa"),
            atom_term("none"),
            bin_term(msg.clone()),
            list2(bin_term(secret), atom_term("ed25519")),
        ],
    ) {
        Ok(NativeOutcome::Return(t)) => match t.into_repr_owned() {
            ReprOwned::Binary(b) => b,
            other => panic!("sign returned non-binary: {other:?}"),
        },
        Ok(_) => panic!("sign trapped"),
        Err(e) => panic!("sign error: {:?}", e.value),
    };

    assert_eq!(
        sig, sig_expected,
        "DREAM must reproduce RFC 8032 TEST 3 Ed25519 KAT byte-exactly"
    );

    let v = match tbl.dispatch(
        verify5,
        &[
            atom_term("eddsa"),
            atom_term("none"),
            bin_term(msg),
            bin_term(sig),
            list2(bin_term(pub_key), atom_term("ed25519")),
        ],
    ) {
        Ok(NativeOutcome::Return(t)) => {
            matches!(t.into_repr_owned(), ReprOwned::Atom(a) if a.atom().as_str() == "true")
        }
        Ok(_) => panic!("verify trapped"),
        Err(e) => panic!("verify error: {:?}", e.value),
    };
    assert!(v, "RFC 8032 TEST 3 signature must verify true");
}

// ---------------------------------------------------------------------------
// ECDH secp521r1 byte-exact KAT vs OTP 29.0.1
// ---------------------------------------------------------------------------

/// Fixed-key P-521 ECDH KAT. Private scalars derive the public keys and shared
/// secret captured from OTP 29.0.1. Supplementing the round-trip-only test in
/// key_agreement_oracle.rs with a byte-exact pin.
///
/// OTP 29.0.1 (mise-pinned):
///   APriv = <<1 zero-padded to 66 bytes>>
///   BPriv = <<2 zero-padded to 66 bytes>>
///   APub = crypto:generate_key(ecdh, secp521r1, APriv) -> {APub, _}
///   Shared = crypto:compute_key(ecdh, BPub, APriv, secp521r1) -> Shared
#[test]
fn ecdh_secp521r1_fixed_key_kat() {
    fn unhex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
            .collect()
    }

    // Private scalar 1, zero-padded to 66 bytes (P-521 field width).
    let mut a_priv = vec![0u8; 66];
    a_priv[65] = 1;
    let mut b_priv = vec![0u8; 66];
    b_priv[65] = 2;

    // Public key for scalar=1 (the generator G itself), captured from OTP 29.0.1.
    // OTP: crypto:generate_key(ecdh, secp521r1, <<0:520, 1>>) -> {APub, _}
    let a_pub_expected = unhex(
        "0400c6858e06b70404e9cd9e3ecb662395b4429c648139053fb521f828af606b4d3\
         dbaa14b5e77efe75928fe1dc127a2ffa8de3348b3c1856a429bf97e7e31c2e5bd66\
         011839296a789a3bc0045c8a5fb42c7d1bd998f54449579b446817afbd17273e662\
         c97ee72995ef42640c550b9013fad0761353c7086a272c24088be94769fd16650",
    );
    // Shared secret for A=scalar 1, B=scalar 2, captured from OTP 29.0.1.
    // OTP: crypto:compute_key(ecdh, BPub, APriv, secp521r1) where APriv=<<0:520,1>>
    let shared_expected = unhex(
        "00433c219024277e7e682fcb288148c282747403279b1ccc06352c6e5505d769be\
         97b3b204da6ef55507aa104a3a35c5af41cf2fa364d60fd967f43e3933ba6d783d",
    );

    let tbl = BifTable::new();
    let gen3 = tbl.lookup("crypto", "generate_key", 3).unwrap();
    let compute = tbl.lookup("crypto", "compute_key", 4).unwrap();

    let (a_pub_t, a_priv_out) = unpack_tuple2(
        unwrap_ok(
            tbl.dispatch(
                gen3,
                &[
                    atom_term("ecdh"),
                    atom_term("secp521r1"),
                    bin_term(a_priv.clone()),
                ],
            ),
            "gen p521 A",
        ),
        "p521 A",
    );
    let (b_pub_t, _) = unpack_tuple2(
        unwrap_ok(
            tbl.dispatch(
                gen3,
                &[
                    atom_term("ecdh"),
                    atom_term("secp521r1"),
                    bin_term(b_priv.clone()),
                ],
            ),
            "gen p521 B",
        ),
        "p521 B",
    );

    let a_pub_bytes = binary_bytes(a_pub_t, "p521 A pub");
    assert_eq!(
        a_pub_bytes, a_pub_expected,
        "P-521 scalar=1 public key must match OTP 29.0.1 byte-for-byte"
    );

    let shared = binary_bytes(
        unwrap_ok(
            tbl.dispatch(
                compute,
                &[
                    atom_term("ecdh"),
                    b_pub_t,
                    a_priv_out,
                    atom_term("secp521r1"),
                ],
            ),
            "compute p521",
        ),
        "p521 shared",
    );
    assert_eq!(
        shared, shared_expected,
        "P-521 ECDH shared secret must match OTP 29.0.1 byte-for-byte"
    );
    assert_eq!(
        shared.len(),
        66,
        "P-521 shared secret is 66 bytes (X-coordinate)"
    );
}

// ---------------------------------------------------------------------------
// hash_equals/2 differential oracle (OTP 29.0.1)
// ---------------------------------------------------------------------------

/// `crypto:hash_equals/2` matches OTP 29.0.1's behaviour exactly:
/// - equal same-length binaries -> true
/// - differing same-length -> false
/// - size mismatch -> error:badarg (NOT false)
/// - non-binary arg -> error:badarg
///
/// OTP source: `lib/crypto/c_src/hash_equals.c:hash_equals_nif`,
///             backed by OpenSSL CRYPTO_memcmp.
#[test]
fn hash_equals_otp_parity() {
    let tbl = BifTable::new();
    let he = tbl.lookup("crypto", "hash_equals", 2).unwrap();

    let b = |v: &[u8]| bin_term(v.to_vec());

    // Equal -> true.
    let r = unwrap_ok(tbl.dispatch(he, &[b(b"abc"), b(b"abc")]), "equal");
    assert!(matches!(r.into_repr_owned(), ReprOwned::Atom(a) if a.atom().as_str() == "true"));

    // Differing -> false.
    let r = unwrap_ok(tbl.dispatch(he, &[b(b"abc"), b(b"abd")]), "differing");
    assert!(matches!(r.into_repr_owned(), ReprOwned::Atom(a) if a.atom().as_str() == "false"));

    // Empty -> true.
    let r = unwrap_ok(tbl.dispatch(he, &[b(b""), b(b"")]), "empty");
    assert!(matches!(r.into_repr_owned(), ReprOwned::Atom(a) if a.atom().as_str() == "true"));

    // Size mismatch -> badarg (OTP: NOT false).
    let err = tbl
        .dispatch(he, &[b(b"abc"), b(b"ab")])
        .expect_err("size mismatch");
    assert!(
        matches!(err.value.into_repr_owned(), ReprOwned::Atom(a) if a.atom().as_str() == "badarg"),
        "size mismatch must raise error:badarg (OTP parity)"
    );

    // Non-binary (atom) -> badarg.
    let err = tbl
        .dispatch(he, &[atom_term("not_a_binary"), b(b"abc")])
        .expect_err("non-binary");
    assert!(
        matches!(err.value.into_repr_owned(), ReprOwned::Atom(a) if a.atom().as_str() == "badarg"),
        "non-binary arg must raise error:badarg (OTP parity)"
    );
}

// ---------------------------------------------------------------------------
// Post-quantum: ML-KEM honest-present, ML-DSA honest-absent
// ---------------------------------------------------------------------------

/// `crypto:supports(kems)` must advertise `mlkem512`, `mlkem768`, `mlkem1024`
/// (matching OTP 29.0.1). DREAM has the `ml-kem` workspace dependency and the
/// BIF implementation in `mlkem.rs`; the kems category is backed.
#[test]
fn supports_kems_advertises_mlkem_variants() {
    let tbl = BifTable::new();
    let supports1 = tbl.lookup("crypto", "supports", 1).unwrap();
    let result = unwrap_ok(
        tbl.dispatch(supports1, &[atom_term("kems")]),
        "supports(kems)",
    );
    let advertised = collect_atoms(result);

    for variant in &["mlkem512", "mlkem768", "mlkem1024"] {
        assert!(
            advertised.contains(&variant.to_string()),
            "supports(kems) must advertise {variant}"
        );
    }
}

/// ML-DSA (`mldsa44`, `mldsa65`, `mldsa87`) is now genuinely backed by
/// mldsa.rs (RustCrypto ml-dsa, OTP-cross-verified), so DREAM MUST advertise it.
/// The SLH-DSA (`slh_dsa_*`) family remains unwired (no crate clears the
/// maturity bar -- slh-dsa is RC-only), so DREAM must NOT advertise it
/// (honest-absent). Advertising an unimplemented alg would be a claimed-but-
/// broken lie; failing to advertise an implemented one is a coverage surprise.
#[test]
fn supports_public_keys_mldsa_backed_slhdsa_absent() {
    let tbl = BifTable::new();
    let supports1 = tbl.lookup("crypto", "supports", 1).unwrap();
    let result = unwrap_ok(
        tbl.dispatch(supports1, &[atom_term("public_keys")]),
        "supports(public_keys)",
    );
    let advertised = collect_atoms(result);

    // ML-DSA is wired: it must be advertised (backed by mldsa.rs).
    for alg in ["mldsa44", "mldsa65", "mldsa87"] {
        assert!(
            advertised.contains(&alg.to_string()),
            "supports(public_keys) must advertise {alg} \
             (backed by mldsa.rs, OTP-cross-verified)"
        );
    }

    // These are present in OTP 29.0.1 but DREAM does not implement them.
    // Advertising without implementation is a lie; they must be absent.
    let absent = [
        "slh_dsa_sha2_128f",
        "slh_dsa_sha2_128s",
        "slh_dsa_sha2_192f",
        "slh_dsa_sha2_192s",
        "slh_dsa_sha2_256f",
        "slh_dsa_sha2_256s",
        "slh_dsa_shake_128f",
        "slh_dsa_shake_128s",
        "slh_dsa_shake_192f",
        "slh_dsa_shake_192s",
        "slh_dsa_shake_256f",
        "slh_dsa_shake_256s",
    ];
    for alg in &absent {
        assert!(
            !advertised.contains(&alg.to_string()),
            "supports(public_keys) must NOT advertise {alg} \
             (DREAM does not implement it -- honest absent)"
        );
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn hex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}
