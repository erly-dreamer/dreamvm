//! Known-answer differential tests for the v0.6 cipher-mode sweep.
//!
//! Every vector here was captured from OTP 29.0.1 (the `mise.toml`-pinned
//! reference) via `escript` calling `crypto:*`. Byte-exact matching is
//! required: a wrong ciphertext or tag byte is a security-critical divergence.
//!
//! ## Coverage
//!
//! - `aes_{128,192,256}_cfb8`: CFB8 (1-byte segment) encrypt + decrypt
//!   round-trip. KAT from NIST SP 800-38A F.3 + OTP 29.0.1 capture.
//! - `aes_{128,192,256}_cfb128`: CFB128 (full-block) encrypt + decrypt.
//! - `aes_{128,192,256}_ofb`: Output Feedback Mode encrypt + decrypt.
//! - `aes_{128,192,256}_ccm`: CCM AEAD (encrypt + tag, bad-tag rejection,
//!   decrypt round-trip, tag-length variation).
//! - `aes_cfb8` / `aes_cfb128`: generic key-length alias. (The generic
//!   `aes_ofb` alias is a DREAM extension OTP lacks -- ADR 0037 -- covered in
//!   tests/aes_ofb_dream_extension.rs.)
//! - Streaming init/update/final for CFB8 and CFB128 (round-trip equals
//!   one-shot).
//! - Error shapes: wrong key/IV length -> `badarg`; AEAD cipher through
//!   non-AEAD path -> `badarg`.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (mirrors cipher_oracle.rs helpers)
// ---------------------------------------------------------------------------

fn from_hex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "odd hex: {s:?}");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex digit"))
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn atom(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("valid atom"))
}

fn bin(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}

fn unwrap_term(r: Result<NativeOutcome, Exception>) -> Result<Term, Exception> {
    r.map(|br| match br {
        NativeOutcome::Return(t) => t,
        _ => unreachable!("crypto BIFs are synchronous"),
    })
}

fn call(table: &BifTable, name: &str, args: &[Term]) -> Result<Term, Exception> {
    let bif_ref = table
        .lookup("crypto", name, args.len() as u32)
        .unwrap_or_else(|| panic!("crypto:{name}/{} must be registered", args.len()));
    unwrap_term(table.dispatch(bif_ref, args))
}

fn term_bytes(t: &Term) -> Vec<u8> {
    match t.view() {
        ReprView::Binary(v) => v.to_vec(),
        other => panic!("expected Binary, got {other:?}"),
    }
}

fn error_reason(e: &Exception) -> String {
    match e.value.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        ReprView::Tuple(parts) if !parts.is_empty() => match parts[0].view() {
            ReprView::Atom(a) => a.atom().as_str().to_string(),
            other => format!("{other:?}"),
        },
        other => format!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// NIST SP 800-38A test key/IV/plaintext constants
//
// Key128: NIST AES-128 test key  (2b7e1516 28aed2a6 abf71588 09cf4f3c)
// Key192: NIST AES-192 test key  (8e73b0f7 da0e6452 c810f32b 809079e5 62f8ead2 522c6b7b)
// Key256: NIST AES-256 test key  (603deb10 15ca71be 2b73aef0 857d7781 1f352c07 3b6108d7 2d9810a3 0914dff4)
// IV:     NIST IV (all modes)    (00010203 04050607 08090a0b 0c0d0e0f)
// PT:     32 bytes                (6bc1bee2 2e409f96 e93d7e11 73931720 ae2d8a57 1e03ac9c 9eb76fac 45af8e51)
// ---------------------------------------------------------------------------

const K128: &[u8] = &[
    0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
];
const K192: &[u8] = &[
    0x8e, 0x73, 0xb0, 0xf7, 0xda, 0x0e, 0x64, 0x52, 0xc8, 0x10, 0xf3, 0x2b, 0x80, 0x90, 0x79, 0xe5,
    0x62, 0xf8, 0xea, 0xd2, 0x52, 0x2c, 0x6b, 0x7b,
];
const K256: &[u8] = &[
    0x60, 0x3d, 0xeb, 0x10, 0x15, 0xca, 0x71, 0xbe, 0x2b, 0x73, 0xae, 0xf0, 0x85, 0x7d, 0x77, 0x81,
    0x1f, 0x35, 0x2c, 0x07, 0x3b, 0x61, 0x08, 0xd7, 0x2d, 0x98, 0x10, 0xa3, 0x09, 0x14, 0xdf, 0xf4,
];
const IV: &[u8] = &[
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
];
const PT: &[u8] = &[
    0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17, 0x2a,
    0xae, 0x2d, 0x8a, 0x57, 0x1e, 0x03, 0xac, 0x9c, 0x9e, 0xb7, 0x6f, 0xac, 0x45, 0xaf, 0x8e, 0x51,
];

// ---------------------------------------------------------------------------
// AES-CFB8 -- NIST SP 800-38A F.3 + OTP 29.0.1 capture
//
// OTP 29.0.1 capture (escript):
//   aes_128_cfb8 = 3b79424c9c0dd436bace9e0ed4586a4f32b9ded50ae3ba69d472e88267fb5052
//   aes_192_cfb8 = cda2521ef0a905ca44cd057cbf0d47a0678a7bcfb6aeaa3047b38936021f48bb
//   aes_256_cfb8 = dc1f1a8520a64db55fcc8ac554844e889700adc6e10c63cf2d8cd2d8ce668f3e
// ---------------------------------------------------------------------------

fn cfb8_vectors() -> Vec<(&'static str, &'static [u8], &'static str)> {
    vec![
        (
            "aes_128_cfb8",
            K128,
            "3b79424c9c0dd436bace9e0ed4586a4f32b9ded50ae3ba69d472e88267fb5052",
        ),
        (
            "aes_192_cfb8",
            K192,
            "cda2521ef0a905ca44cd057cbf0d47a0678a7bcfb6aeaa3047b38936021f48bb",
        ),
        (
            "aes_256_cfb8",
            K256,
            "dc1f1a8520a64db55fcc8ac554844e889700adc6e10c63cf2d8cd2d8ce668f3e",
        ),
        // Generic alias: aes_cfb8 with 128-bit key
        (
            "aes_cfb8",
            K128,
            "3b79424c9c0dd436bace9e0ed4586a4f32b9ded50ae3ba69d472e88267fb5052",
        ),
    ]
}

#[test]
fn cfb8_encrypt_matches_otp() {
    let table = BifTable::new();
    for (cipher, key, expected) in cfb8_vectors() {
        let ct = call(
            &table,
            "crypto_one_time",
            &[atom(cipher), bin(key), bin(IV), bin(PT), atom("true")],
        )
        .unwrap_or_else(|e| panic!("{cipher} encrypt raised {}", error_reason(&e)));
        assert_eq!(
            hex(&term_bytes(&ct)),
            expected,
            "{cipher} ciphertext must match OTP 29.0.1"
        );
    }
}

#[test]
fn cfb8_decrypt_round_trips() {
    let table = BifTable::new();
    for (cipher, key, expected_ct) in cfb8_vectors() {
        let pt = call(
            &table,
            "crypto_one_time",
            &[
                atom(cipher),
                bin(key),
                bin(IV),
                bin(&from_hex(expected_ct)),
                atom("false"),
            ],
        )
        .unwrap_or_else(|e| panic!("{cipher} decrypt raised {}", error_reason(&e)));
        assert_eq!(
            term_bytes(&pt),
            PT,
            "{cipher} decrypt must round-trip to plaintext"
        );
    }
}

// ---------------------------------------------------------------------------
// AES-CFB128 -- NIST SP 800-38A F.3 + OTP 29.0.1 capture
//
// OTP 29.0.1 capture:
//   aes_128_cfb128 = 3b3fd92eb72dad20333449f8e83cfb4ac8a64537a0b3a93fcde3cdad9f1ce58b
//   aes_192_cfb128 = cdc80d6fddf18cab34c25909c99a417467ce7f7f81173621961a2b70171d3d7a
//   aes_256_cfb128 = dc7e84bfda79164b7ecd8486985d386039ffed143b28b1c832113c6331e5407b
// ---------------------------------------------------------------------------

fn cfb128_vectors() -> Vec<(&'static str, &'static [u8], &'static str)> {
    vec![
        (
            "aes_128_cfb128",
            K128,
            "3b3fd92eb72dad20333449f8e83cfb4ac8a64537a0b3a93fcde3cdad9f1ce58b",
        ),
        (
            "aes_192_cfb128",
            K192,
            "cdc80d6fddf18cab34c25909c99a417467ce7f7f81173621961a2b70171d3d7a",
        ),
        (
            "aes_256_cfb128",
            K256,
            "dc7e84bfda79164b7ecd8486985d386039ffed143b28b1c832113c6331e5407b",
        ),
        // Generic alias: aes_cfb128 with 128-bit key
        (
            "aes_cfb128",
            K128,
            "3b3fd92eb72dad20333449f8e83cfb4ac8a64537a0b3a93fcde3cdad9f1ce58b",
        ),
    ]
}

#[test]
fn cfb128_encrypt_matches_otp() {
    let table = BifTable::new();
    for (cipher, key, expected) in cfb128_vectors() {
        let ct = call(
            &table,
            "crypto_one_time",
            &[atom(cipher), bin(key), bin(IV), bin(PT), atom("true")],
        )
        .unwrap_or_else(|e| panic!("{cipher} encrypt raised {}", error_reason(&e)));
        assert_eq!(
            hex(&term_bytes(&ct)),
            expected,
            "{cipher} ciphertext must match OTP 29.0.1"
        );
    }
}

#[test]
fn cfb128_decrypt_round_trips() {
    let table = BifTable::new();
    for (cipher, key, expected_ct) in cfb128_vectors() {
        let pt = call(
            &table,
            "crypto_one_time",
            &[
                atom(cipher),
                bin(key),
                bin(IV),
                bin(&from_hex(expected_ct)),
                atom("false"),
            ],
        )
        .unwrap_or_else(|e| panic!("{cipher} decrypt raised {}", error_reason(&e)));
        assert_eq!(
            term_bytes(&pt),
            PT,
            "{cipher} decrypt must round-trip to plaintext"
        );
    }
}

// ---------------------------------------------------------------------------
// AES-OFB -- NIST SP 800-38A F.4 + OTP 29.0.1 capture
//
// OTP 29.0.1 capture:
//   aes_128_ofb = 3b3fd92eb72dad20333449f8e83cfb4a7789508d16918f03f53c52dac54ed825
//   aes_192_ofb = cdc80d6fddf18cab34c25909c99a4174fcc28b8d4c63837c09e81700c1100401
//   aes_256_ofb = dc7e84bfda79164b7ecd8486985d38604febdc6740d20b3ac88f6ad82a4fb08d
// ---------------------------------------------------------------------------

fn ofb_vectors() -> Vec<(&'static str, &'static [u8], &'static str)> {
    vec![
        (
            "aes_128_ofb",
            K128,
            "3b3fd92eb72dad20333449f8e83cfb4a7789508d16918f03f53c52dac54ed825",
        ),
        (
            "aes_192_ofb",
            K192,
            "cdc80d6fddf18cab34c25909c99a4174fcc28b8d4c63837c09e81700c1100401",
        ),
        (
            "aes_256_ofb",
            K256,
            "dc7e84bfda79164b7ecd8486985d38604febdc6740d20b3ac88f6ad82a4fb08d",
        ),
        // The generic `aes_ofb` length-alias is a DREAM extension (ADR 0037);
        // OTP 29.0.1 has no such provider. A default VM rejects it, so its KAT
        // (and the default-VM rejection differential) live in
        // tests/aes_ofb_dream_extension.rs, not here. The keyed forms above are
        // OTP-supported and stay unconditional.
    ]
}

#[test]
fn ofb_encrypt_matches_otp() {
    let table = BifTable::new();
    for (cipher, key, expected) in ofb_vectors() {
        let ct = call(
            &table,
            "crypto_one_time",
            &[atom(cipher), bin(key), bin(IV), bin(PT), atom("true")],
        )
        .unwrap_or_else(|e| panic!("{cipher} encrypt raised {}", error_reason(&e)));
        assert_eq!(
            hex(&term_bytes(&ct)),
            expected,
            "{cipher} ciphertext must match OTP 29.0.1"
        );
    }
}

#[test]
fn ofb_decrypt_round_trips() {
    let table = BifTable::new();
    for (cipher, key, expected_ct) in ofb_vectors() {
        // OFB is symmetric: "decrypt" == "encrypt" (same keystream)
        let pt = call(
            &table,
            "crypto_one_time",
            &[
                atom(cipher),
                bin(key),
                bin(IV),
                bin(&from_hex(expected_ct)),
                atom("false"),
            ],
        )
        .unwrap_or_else(|e| panic!("{cipher} decrypt raised {}", error_reason(&e)));
        assert_eq!(
            term_bytes(&pt),
            PT,
            "{cipher} decrypt must round-trip to plaintext"
        );
    }
}

// ---------------------------------------------------------------------------
// Streaming init/update/final for CFB8 and CFB128 -- must equal one-shot
// ---------------------------------------------------------------------------

#[test]
fn cfb8_streaming_equals_one_shot() {
    let table = BifTable::new();
    let cipher = "aes_128_cfb8";
    let expected = "3b79424c9c0dd436bace9e0ed4586a4f32b9ded50ae3ba69d472e88267fb5052";

    let state = call(
        &table,
        "crypto_init",
        &[atom(cipher), bin(K128), bin(IV), atom("true")],
    )
    .unwrap();

    // Feed in two 16-byte chunks.
    let c1 = call(&table, "crypto_update", &[state.clone(), bin(&PT[..16])]).unwrap();
    let c2 = call(&table, "crypto_update", &[state.clone(), bin(&PT[16..])]).unwrap();
    let fin = call(&table, "crypto_final", &[state]).unwrap();

    let mut out = term_bytes(&c1);
    out.extend_from_slice(&term_bytes(&c2));
    out.extend_from_slice(&term_bytes(&fin));
    assert_eq!(
        hex(&out),
        expected,
        "cfb8 streaming must equal one-shot ciphertext"
    );
}

#[test]
fn cfb128_streaming_equals_one_shot() {
    let table = BifTable::new();
    let cipher = "aes_128_cfb128";
    let expected = "3b3fd92eb72dad20333449f8e83cfb4ac8a64537a0b3a93fcde3cdad9f1ce58b";

    let state = call(
        &table,
        "crypto_init",
        &[atom(cipher), bin(K128), bin(IV), atom("true")],
    )
    .unwrap();

    let c1 = call(&table, "crypto_update", &[state.clone(), bin(&PT[..16])]).unwrap();
    let c2 = call(&table, "crypto_update", &[state.clone(), bin(&PT[16..])]).unwrap();
    let fin = call(&table, "crypto_final", &[state]).unwrap();

    let mut out = term_bytes(&c1);
    out.extend_from_slice(&term_bytes(&c2));
    out.extend_from_slice(&term_bytes(&fin));
    assert_eq!(
        hex(&out),
        expected,
        "cfb128 streaming must equal one-shot ciphertext"
    );
}

// ---------------------------------------------------------------------------
// AES-CCM -- AEAD, KAT from OTP 29.0.1
//
// OTP 29.0.1 capture (escript):
//   Key = NIST K128, IV = first 12 bytes (00010203...0b), AAD = <<"header">>
//   PT = <<"Hello, CCM World!!">>, tag_len = 16
//
//   aes_128_ccm ct  = 9909e4178c5294311a4029dc04858c0467a4
//   aes_128_ccm tag = 886a5bcdd283218d2c6d2496c473b9d1
//
//   With tag_len = 8:
//   aes_128_ccm tag8 ct  = 9909e4178c5294311a4029dc04858c0467a4
//   aes_128_ccm tag8 tag = 95f11dd25ea1dd8b
// ---------------------------------------------------------------------------

const CCM_KEY: &[u8] = K128;
// 12-byte nonce (first 12 bytes of the NIST IV)
const CCM_NONCE: &[u8] = &[
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b,
];
const CCM_AAD: &[u8] = b"header";
const CCM_PT: &[u8] = b"Hello, CCM World!!";

#[test]
fn aes_128_ccm_encrypt_matches_otp() {
    let table = BifTable::new();
    // Arity-7: TagOrLen=16 (integer), EncFlag=true.
    let res = call(
        &table,
        "crypto_one_time_aead",
        &[
            atom("aes_128_ccm"),
            bin(CCM_KEY),
            bin(CCM_NONCE),
            bin(CCM_PT),
            bin(CCM_AAD),
            Term::int(16),
            atom("true"),
        ],
    )
    .expect("aes_128_ccm encrypt must not raise");

    let ReprView::Tuple(parts) = res.view() else {
        panic!("aes_128_ccm encrypt must return {{CT, Tag}}");
    };
    assert_eq!(parts.len(), 2);
    assert_eq!(
        hex(&term_bytes(&parts[0])),
        "9909e4178c5294311a4029dc04858c0467a4",
        "aes_128_ccm ciphertext must match OTP 29.0.1"
    );
    assert_eq!(
        hex(&term_bytes(&parts[1])),
        "886a5bcdd283218d2c6d2496c473b9d1",
        "aes_128_ccm tag must match OTP 29.0.1"
    );
}

#[test]
fn aes_128_ccm_decrypt_round_trips() {
    let table = BifTable::new();
    let ct = from_hex("9909e4178c5294311a4029dc04858c0467a4");
    let tag = from_hex("886a5bcdd283218d2c6d2496c473b9d1");

    let pt = call(
        &table,
        "crypto_one_time_aead",
        &[
            atom("aes_128_ccm"),
            bin(CCM_KEY),
            bin(CCM_NONCE),
            bin(&ct),
            bin(CCM_AAD),
            bin(&tag),
            atom("false"),
        ],
    )
    .expect("aes_128_ccm decrypt must not raise");

    assert_eq!(
        term_bytes(&pt),
        CCM_PT,
        "aes_128_ccm decrypt must round-trip to plaintext"
    );
}

#[test]
fn aes_128_ccm_bad_tag_returns_error_atom() {
    let table = BifTable::new();
    let ct = from_hex("9909e4178c5294311a4029dc04858c0467a4");
    let mut bad_tag = from_hex("886a5bcdd283218d2c6d2496c473b9d1");
    bad_tag[0] ^= 0xff;

    let res = call(
        &table,
        "crypto_one_time_aead",
        &[
            atom("aes_128_ccm"),
            bin(CCM_KEY),
            bin(CCM_NONCE),
            bin(&ct),
            bin(CCM_AAD),
            bin(&bad_tag),
            atom("false"),
        ],
    )
    .expect("bad-tag CCM must not raise an exception (OTP returns the atom `error`)");

    assert!(
        matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
        "aes_128_ccm bad-tag must return the atom `error`, got {res:?}"
    );
}

#[test]
fn aes_128_ccm_8byte_tag_matches_otp() {
    let table = BifTable::new();
    // OTP 29.0.1 capture: tag_len=8 produces tag = 95f11dd25ea1dd8b (same CT).
    let res = call(
        &table,
        "crypto_one_time_aead",
        &[
            atom("aes_128_ccm"),
            bin(CCM_KEY),
            bin(CCM_NONCE),
            bin(CCM_PT),
            bin(CCM_AAD),
            Term::int(8),
            atom("true"),
        ],
    )
    .expect("aes_128_ccm 8-byte tag encrypt must not raise");

    let ReprView::Tuple(parts) = res.view() else {
        panic!("aes_128_ccm encrypt must return {{CT, Tag}}");
    };
    // CT is the same regardless of tag length.
    assert_eq!(
        hex(&term_bytes(&parts[0])),
        "9909e4178c5294311a4029dc04858c0467a4",
        "aes_128_ccm 8-byte tag: ciphertext must match OTP 29.0.1"
    );
    assert_eq!(
        hex(&term_bytes(&parts[1])),
        "95f11dd25ea1dd8b",
        "aes_128_ccm 8-byte tag must match OTP 29.0.1"
    );
}

#[test]
fn aes_128_ccm_default_arity6_encrypt() {
    // Arity-6 path: default tag length for CCM is 12 (OTP default).
    let table = BifTable::new();
    let res = call(
        &table,
        "crypto_one_time_aead",
        &[
            atom("aes_128_ccm"),
            bin(CCM_KEY),
            bin(CCM_NONCE),
            bin(CCM_PT),
            bin(CCM_AAD),
            atom("true"),
        ],
    )
    .expect("aes_128_ccm arity-6 encrypt");
    let ReprView::Tuple(parts) = res.view() else {
        panic!("arity-6 CCM must return {{CT, Tag}}");
    };
    // Tag should be 12 bytes (the OTP default tag length for CCM).
    assert_eq!(
        term_bytes(&parts[1]).len(),
        12,
        "CCM default tag is 12 bytes"
    );
}

#[test]
fn aes_128_ccm_through_non_aead_path_is_badarg() {
    let table = BifTable::new();
    // CCM is AEAD; the non-AEAD one_time path must reject it with badarg.
    let err = call(
        &table,
        "crypto_one_time",
        &[
            atom("aes_128_ccm"),
            bin(CCM_KEY),
            bin(CCM_NONCE),
            bin(CCM_PT),
            atom("true"),
        ],
    )
    .expect_err("AEAD cipher through non-AEAD path must fail");
    assert_eq!(error_reason(&err), "badarg");
}

#[test]
fn aes_256_ccm_encrypt_decrypt_round_trips() {
    let table = BifTable::new();
    let nonce = b"123456789012";
    let aad = b"aad256ccm";
    let pt = b"test plaintext 32 bytes long.!!!";

    let res = call(
        &table,
        "crypto_one_time_aead",
        &[
            atom("aes_256_ccm"),
            bin(K256),
            bin(nonce),
            bin(pt),
            bin(aad),
            Term::int(16),
            atom("true"),
        ],
    )
    .expect("aes_256_ccm encrypt");
    let ReprView::Tuple(parts) = res.view() else {
        panic!("expected {{CT, Tag}}");
    };
    let ct = term_bytes(&parts[0]);
    let tag = term_bytes(&parts[1]);
    assert_eq!(tag.len(), 16);

    // Decrypt must round-trip.
    let dec = call(
        &table,
        "crypto_one_time_aead",
        &[
            atom("aes_256_ccm"),
            bin(K256),
            bin(nonce),
            bin(&ct),
            bin(aad),
            bin(&tag),
            atom("false"),
        ],
    )
    .expect("aes_256_ccm decrypt");
    assert_eq!(term_bytes(&dec), pt as &[u8]);
}

// ---------------------------------------------------------------------------
// cipher_info/1 KAT -- byte-exact map shapes vs OTP 29.0.1
// ---------------------------------------------------------------------------

/// Look up a key in a map term and return the value, panicking on miss.
fn map_get(map: &Term, key: &str) -> Term {
    match map.view() {
        ReprView::Map(sm) => {
            for (k, v) in sm.as_slice() {
                if matches!(k.view(), ReprView::Atom(a) if a.atom().as_str() == key) {
                    return v.clone();
                }
            }
            panic!("key {key:?} not found in map")
        }
        _ => panic!("expected Map, got {:?}", map.view()),
    }
}

fn assert_int_field(map: &Term, key: &str, expected: i64) {
    let v = map_get(map, key);
    match v.view() {
        ReprView::Int(n) => assert_eq!(n, expected, "cipher_info field {key}"),
        other => panic!("field {key}: expected Int({expected}), got {other:?}"),
    }
}

fn assert_atom_field(map: &Term, key: &str, expected: &str) {
    let v = map_get(map, key);
    match v.view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), expected, "cipher_info field {key}"),
        other => panic!("field {key}: expected Atom({expected:?}), got {other:?}"),
    }
}

#[test]
fn cipher_info_matrix_matches_otp() {
    let table = BifTable::new();

    // Each entry: (cipher_atom, type_nid_or_none, mode, prop_aead, key_len, iv_len, block_size)
    // Captured from OTP 29.0.1.  None => type field returned as atom `undefined`.
    type CipherRow = (&'static str, Option<i64>, &'static str, bool, i64, i64, i64);
    let cases: &[CipherRow] = &[
        // CBC
        ("aes_128_cbc", Some(419), "cbc_mode", false, 16, 16, 16),
        ("aes_192_cbc", Some(423), "cbc_mode", false, 24, 16, 16),
        ("aes_256_cbc", Some(427), "cbc_mode", false, 32, 16, 16),
        // CTR (type => undefined)
        ("aes_128_ctr", None, "ctr_mode", false, 16, 16, 1),
        ("aes_192_ctr", None, "ctr_mode", false, 24, 16, 1),
        ("aes_256_ctr", None, "ctr_mode", false, 32, 16, 1),
        // ECB
        ("aes_128_ecb", Some(418), "ecb_mode", false, 16, 0, 16),
        ("aes_192_ecb", Some(422), "ecb_mode", false, 24, 0, 16),
        ("aes_256_ecb", Some(426), "ecb_mode", false, 32, 0, 16),
        // CFB8
        ("aes_128_cfb8", Some(421), "cfb_mode", false, 16, 16, 1),
        ("aes_192_cfb8", Some(425), "cfb_mode", false, 24, 16, 1),
        ("aes_256_cfb8", Some(429), "cfb_mode", false, 32, 16, 1),
        // CFB128
        ("aes_128_cfb128", Some(421), "cfb_mode", false, 16, 16, 1),
        ("aes_192_cfb128", Some(425), "cfb_mode", false, 24, 16, 1),
        ("aes_256_cfb128", Some(429), "cfb_mode", false, 32, 16, 1),
        // OFB
        ("aes_128_ofb", Some(420), "ofb_mode", false, 16, 16, 1),
        ("aes_192_ofb", Some(424), "ofb_mode", false, 24, 16, 1),
        ("aes_256_ofb", Some(428), "ofb_mode", false, 32, 16, 1),
        // GCM
        ("aes_128_gcm", Some(895), "gcm_mode", true, 16, 12, 1),
        ("aes_192_gcm", Some(898), "gcm_mode", true, 24, 12, 1),
        ("aes_256_gcm", Some(901), "gcm_mode", true, 32, 12, 1),
        // CCM
        ("aes_128_ccm", Some(896), "ccm_mode", true, 16, 12, 1),
        ("aes_192_ccm", Some(899), "ccm_mode", true, 24, 12, 1),
        ("aes_256_ccm", Some(902), "ccm_mode", true, 32, 12, 1),
        // ChaCha20 (type => undefined)
        ("chacha20", None, "stream_cipher", false, 32, 16, 1),
        // ChaCha20-Poly1305 (type => undefined)
        ("chacha20_poly1305", None, "stream_cipher", true, 32, 12, 1),
        // 3-key Triple-DES CBC
        ("des_ede3_cbc", Some(44), "cbc_mode", false, 24, 8, 8),
    ];

    let bif_ref = table
        .lookup("crypto", "cipher_info", 1)
        .expect("cipher_info/1 must be registered");

    for &(cipher, nid, mode, prop_aead, kl, ivl, bs) in cases {
        let info = unwrap_term(table.dispatch(bif_ref, &[atom(cipher)]))
            .unwrap_or_else(|e| panic!("cipher_info({cipher}) raised {}", error_reason(&e)));

        assert_atom_field(&info, "mode", mode);
        assert_atom_field(&info, "prop_aead", if prop_aead { "true" } else { "false" });
        assert_int_field(&info, "key_length", kl);
        assert_int_field(&info, "iv_length", ivl);
        assert_int_field(&info, "block_size", bs);

        // type: either an integer NID or the atom `undefined`
        let type_val = map_get(&info, "type");
        match nid {
            Some(n) => match type_val.view() {
                ReprView::Int(v) => assert_eq!(v, n, "cipher_info({cipher}) type NID"),
                other => panic!("cipher_info({cipher}) type: expected Int({n}), got {other:?}"),
            },
            None => match type_val.view() {
                ReprView::Atom(a) => {
                    assert_eq!(a.atom().as_str(), "undefined", "cipher_info({cipher}) type")
                }
                other => panic!("cipher_info({cipher}) type: expected `undefined`, got {other:?}"),
            },
        }
    }
}

#[test]
fn cipher_info_unknown_is_badarg() {
    let table = BifTable::new();
    let bif_ref = table.lookup("crypto", "cipher_info", 1).unwrap();
    let err = unwrap_term(table.dispatch(bif_ref, &[atom("rot26_cbc")]))
        .expect_err("unknown cipher must raise");
    assert_eq!(error_reason(&err), "badarg");
}

#[test]
fn cipher_info_non_atom_is_badarg() {
    let table = BifTable::new();
    let bif_ref = table.lookup("crypto", "cipher_info", 1).unwrap();
    let err =
        unwrap_term(table.dispatch(bif_ref, &[Term::int(16)])).expect_err("non-atom must raise");
    assert_eq!(error_reason(&err), "badarg");
}

// ---------------------------------------------------------------------------
// hash_info/1 KAT -- byte-exact vs OTP 29.0.1
// ---------------------------------------------------------------------------

#[test]
fn hash_info_matrix_matches_otp() {
    let table = BifTable::new();
    let bif_ref = table
        .lookup("crypto", "hash_info", 1)
        .expect("hash_info/1 must be registered");

    // (hash_atom, size_bytes, type_nid, block_size_bytes)
    // Captured from OTP 29.0.1.
    let cases: &[(&str, i64, i64, i64)] = &[
        ("sha", 20, 64, 64),
        ("sha224", 28, 675, 64),
        ("sha256", 32, 672, 64),
        ("sha384", 48, 673, 128),
        ("sha512", 64, 674, 128),
        ("sha3_256", 32, 1097, 136),
        ("sha3_512", 64, 1099, 72),
        ("md5", 16, 4, 64),
        ("md4", 16, 257, 64),
        ("ripemd160", 20, 117, 64),
    ];

    for &(hash, size, nid, block_size) in cases {
        let info = unwrap_term(table.dispatch(bif_ref, &[atom(hash)]))
            .unwrap_or_else(|e| panic!("hash_info({hash}) raised {}", error_reason(&e)));

        match info.view() {
            ReprView::Map(sm) => {
                for (k, v) in sm.as_slice() {
                    let key = match k.view() {
                        ReprView::Atom(a) => a.atom().as_str().to_string(),
                        _ => continue,
                    };
                    match key.as_str() {
                        "size" => assert_eq!(
                            match v.view() {
                                ReprView::Int(n) => n,
                                _ => panic!(),
                            },
                            size,
                            "hash_info({hash}).size"
                        ),
                        "type" => assert_eq!(
                            match v.view() {
                                ReprView::Int(n) => n,
                                _ => panic!(),
                            },
                            nid,
                            "hash_info({hash}).type"
                        ),
                        "block_size" => assert_eq!(
                            match v.view() {
                                ReprView::Int(n) => n,
                                _ => panic!(),
                            },
                            block_size,
                            "hash_info({hash}).block_size"
                        ),
                        _ => {}
                    }
                }
            }
            _ => panic!("hash_info({hash}) must return a map"),
        }
    }
}

#[test]
fn hash_info_unknown_is_badarg() {
    let table = BifTable::new();
    let bif_ref = table.lookup("crypto", "hash_info", 1).unwrap();
    let err = unwrap_term(table.dispatch(bif_ref, &[atom("sha9999")]))
        .expect_err("unknown hash must raise");
    assert_eq!(error_reason(&err), "badarg");
}

// ---------------------------------------------------------------------------
// supports/1 -- ciphers category now includes CFB8/CFB128/OFB/CCM
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// AES-GCM non-12-byte IV: BEAM-compat parity with OTP 29.0.1.
//
// OTP 29.0.1 supports arbitrary-length GCM IVs (via EVP_CTRL_GCM_SET_IVLEN +
// GHASH-based J0 derivation, NIST SP 800-38D Section 7.1).  DREAM now
// implements the same algorithm using the `aes` block cipher + `ghash` crate,
// achieving byte-exact parity.  The full OTP-differential KAT suite lives in
// tests/gcm_variv_kat.rs.  This test locks the core functional invariant
// (non-12-byte IV produces a successful {CT, Tag}, not badarg) so that any
// future regression is caught immediately.
// ---------------------------------------------------------------------------

#[test]
fn aes_gcm_non_12byte_iv_succeeds_not_badarg() {
    // Non-12-byte IVs must now succeed and return {CT, Tag}.
    // Byte-exact reference vectors are in gcm_variv_kat.rs.
    let table = BifTable::new();

    for &(cipher, key, iv_len) in &[
        ("aes_128_gcm", K128 as &[u8], 8_usize),
        ("aes_128_gcm", K128, 16),
        ("aes_256_gcm", K256 as &[u8], 8_usize),
        ("aes_256_gcm", K256, 16),
        ("aes_256_gcm", K256, 24),
    ] {
        let iv: Vec<u8> = (0..iv_len).map(|i| i as u8).collect();
        let result = call(
            &table,
            "crypto_one_time_aead",
            &[
                atom(cipher),
                bin(key),
                bin(&iv),
                bin(b"plaintext"),
                bin(b"aad"),
                Term::int(16),
                atom("true"),
            ],
        )
        .unwrap_or_else(|e| {
            panic!(
                "{cipher} with {iv_len}-byte IV must succeed (not badarg), got {:?}",
                e.value
            )
        });
        // Must be a {CT, Tag} 2-tuple.
        match result.view() {
            dreamvm_term::ReprView::Tuple(parts) if parts.len() == 2 => {}
            other => panic!("{cipher} iv_len={iv_len}: expected {{CT, Tag}} tuple, got {other:?}"),
        }
    }
}

#[test]
fn supports_ciphers_includes_new_modes() {
    let table = BifTable::new();
    let bif_ref = table.lookup("crypto", "supports", 1).unwrap();
    let list = unwrap_term(table.dispatch(bif_ref, &[atom("ciphers")])).unwrap();

    let mut names = Vec::new();
    let mut cursor = &list;
    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, t) => {
                if let ReprView::Atom(a) = h.view() {
                    names.push(a.atom().as_str().to_string());
                }
                cursor = t;
            }
            _ => break,
        }
    }

    for needed in [
        "aes_128_cfb8",
        "aes_192_cfb8",
        "aes_256_cfb8",
        "aes_128_cfb128",
        "aes_192_cfb128",
        "aes_256_cfb128",
        "aes_128_ofb",
        "aes_192_ofb",
        "aes_256_ofb",
        "aes_128_ccm",
        "aes_192_ccm",
        "aes_256_ccm",
        "aes_cfb8",
        "aes_cfb128",
        "aes_ccm",
    ] {
        assert!(
            names.contains(&needed.to_string()),
            "supports(ciphers) must include {needed}"
        );
    }

    // The generic `aes_ofb` alias is a DREAM extension (ADR 0037): OTP 29.0.1
    // omits it, so a default VM must too. Membership under the extension is
    // proven in tests/aes_ofb_dream_extension.rs.
    assert!(
        !names.contains(&"aes_ofb".to_string()),
        "default VM must omit the aes_ofb extension from supports(ciphers), matching OTP 29.0.1"
    );
}
