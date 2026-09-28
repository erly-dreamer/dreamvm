#![cfg(not(feature = "term-heap-kernel-migration"))]

//! Differential oracle for `dreamvm-bif-crypto` symmetric ciphers.
//!
//! Every known-answer vector here was captured from OTP 29.0.5 (the
//! `mise.toml`-pinned reference) via `escript` calling `crypto:*`, with
//! binaries hex-encoded through `binary:encode_hex/1`. Crypto must be
//! byte-exact: a single wrong ciphertext, tag, or MAC byte is a silent
//! security-relevant compatibility break, so these assert exact bytes.
//!
//! Covered surface (everything `crypto:supports(ciphers)` advertises in
//! DREAM, plus the AEAD pair and the streaming init/update/final path):
//!
//! - `crypto:crypto_one_time/5` for `aes_{128,192,256}_{cbc,ctr}` and the
//!   `aes_cbc`/`aes_ctr` key-length aliases.
//! - `crypto:crypto_one_time_aead/6,7` for `aes_{128,192,256}_gcm`,
//!   `aes_gcm`, and `chacha20_poly1305` (ciphertext + tag, and the
//!   decrypt round-trip including bad-tag rejection).
//! - The streaming `crypto_init`/`crypto_update`/`crypto_final` path,
//!   asserting it equals the one-shot ciphertext.
//! - Error shapes: short IV, short key, non-block-aligned CBC input, AEAD
//!   through the non-AEAD path.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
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
        _ => unreachable!("crypto cipher BIFs are synchronous, non-HO"),
    })
}

/// Dispatch a crypto BIF by name/arity through the real `BifTable`.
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

/// Reason atom of an `error:Reason` exception, for error-shape diffing.
fn error_reason(e: &Exception) -> String {
    match e.value.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        // Some reasons are `{Reason, _}` tuples; report the head atom.
        ReprView::Tuple(parts) if !parts.is_empty() => match parts[0].view() {
            ReprView::Atom(a) => a.atom().as_str().to_string(),
            other => format!("{other:?}"),
        },
        other => format!("{other:?}"),
    }
}

// Standard fixtures shared with the OTP capture escripts.
const K16: &[u8] = b"0123456789abcdef";
const K24: &[u8] = b"0123456789abcdef01234567";
const K32: &[u8] = b"0123456789abcdef0123456789abcdef";
const IV16: &[u8] = b"abcdef0123456789";
const PT32: &[u8] = b"0123456789abcdef0123456789abcdef"; // block-aligned

// ---------------------------------------------------------------------------
// crypto_one_time/5 -- block + stream ciphers, KAT vs OTP 29.0.5
// ---------------------------------------------------------------------------

/// `(cipher_atom, key, iv, expected_ciphertext_hex)` captured from OTP.
fn one_time_vectors() -> Vec<(&'static str, &'static [u8], &'static [u8], &'static str)> {
    vec![
        (
            "aes_128_cbc",
            K16,
            IV16,
            "465ad66115cf0cb58482681d57f0133b384a8fce417514ce757d2f8984a53244",
        ),
        (
            "aes_192_cbc",
            K24,
            IV16,
            "5d2f4865c9650c44e996e89f9fcb1912d4ea721b54c6f60bb677d4c8e3b9c298",
        ),
        (
            "aes_256_cbc",
            K32,
            IV16,
            "d0755b117780f3fd25176a11abafaedca81af0ed99125f6bb957963539c98171",
        ),
        (
            "aes_128_ctr",
            K16,
            IV16,
            "3faadba7a5fe17e5d87bce71836884f1817c2047fc61e7692e7f12c6f63b2449",
        ),
        (
            "aes_192_ctr",
            K24,
            IV16,
            "be762b86e0dc1da4f8157b979e29fa1d00fa222de97986cc4679c32348b0597d",
        ),
        (
            "aes_256_ctr",
            K32,
            IV16,
            "20526f5acff326be9e35ead2bed88daf834fc6a9744e8ce8c9fb7579ade05b64",
        ),
        // Generic key-length aliases resolve to the 128-bit variant for K16.
        (
            "aes_cbc",
            K16,
            IV16,
            "465ad66115cf0cb58482681d57f0133b384a8fce417514ce757d2f8984a53244",
        ),
        (
            "aes_ctr",
            K16,
            IV16,
            "3faadba7a5fe17e5d87bce71836884f1817c2047fc61e7692e7f12c6f63b2449",
        ),
    ]
}

#[test]
fn crypto_one_time_matches_otp() {
    let table = BifTable::new();
    for (cipher, key, iv, expected) in one_time_vectors() {
        let ct = call(
            &table,
            "crypto_one_time",
            &[atom(cipher), bin(key), bin(iv), bin(PT32), atom("true")],
        )
        .unwrap_or_else(|e| panic!("crypto_one_time {cipher} raised {}", error_reason(&e)));
        assert_eq!(
            hex(&term_bytes(&ct)),
            expected,
            "crypto_one_time({cipher}) ciphertext must match OTP 29.0.5"
        );

        // Decrypt must round-trip back to the plaintext.
        let pt = call(
            &table,
            "crypto_one_time",
            &[
                atom(cipher),
                bin(key),
                bin(iv),
                bin(&from_hex(expected)),
                atom("false"),
            ],
        )
        .unwrap_or_else(|e| {
            panic!(
                "crypto_one_time {cipher} decrypt raised {}",
                error_reason(&e)
            )
        });
        assert_eq!(
            term_bytes(&pt),
            PT32,
            "crypto_one_time({cipher}) decrypt must round-trip"
        );
    }
}

// ---------------------------------------------------------------------------
// des_ede3_cbc -- 3-key Triple DES, the cipher beam_lib uses to encrypt and
// decrypt debug_info (`crypto:crypto_one_time(des_ede3_cbc, Key, IVec, Bin, _)`,
// lib/stdlib/src/beam_lib.erl:1412 + compile.erl's encrypt path). 24-byte key,
// 8-byte IV, 8-byte block. KAT captured from OTP 29.0.5 via escript.
// ---------------------------------------------------------------------------

const DES3_KEY: &[u8] = &[
    0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01,
    0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23,
];
const DES3_IV: &[u8] = &[0x12, 0x34, 0x56, 0x78, 0x90, 0xab, 0xcd, 0xef];

#[test]
fn des_ede3_cbc_matches_otp() {
    let table = BifTable::new();
    // (plaintext, expected_ciphertext_hex) captured from OTP 29.0.5.
    let vectors: &[(&[u8], &str)] = &[
        (b"ABCDEFGH01234567", "a5f872e615b629958172fe33122468b9"),
        (b"12345678", "0ef4c6ee956e0863"),
    ];
    for (pt, expected) in vectors {
        let ct = call(
            &table,
            "crypto_one_time",
            &[
                atom("des_ede3_cbc"),
                bin(DES3_KEY),
                bin(DES3_IV),
                bin(pt),
                atom("true"),
            ],
        )
        .unwrap_or_else(|e| panic!("des_ede3_cbc encrypt raised {}", error_reason(&e)));
        assert_eq!(
            hex(&term_bytes(&ct)),
            *expected,
            "des_ede3_cbc ciphertext must match OTP 29.0.5"
        );

        // Decrypt must round-trip.
        let dec = call(
            &table,
            "crypto_one_time",
            &[
                atom("des_ede3_cbc"),
                bin(DES3_KEY),
                bin(DES3_IV),
                bin(&from_hex(expected)),
                atom("false"),
            ],
        )
        .unwrap_or_else(|e| panic!("des_ede3_cbc decrypt raised {}", error_reason(&e)));
        assert_eq!(
            term_bytes(&dec),
            *pt,
            "des_ede3_cbc decrypt must round-trip to the plaintext"
        );
    }
}

#[test]
fn des_ede3_cbc_bad_key_len_is_badarg() {
    let table = BifTable::new();
    // des_ede3_cbc demands a 24-byte key; a 16-byte key is rejected by OTP.
    let err = call(
        &table,
        "crypto_one_time",
        &[
            atom("des_ede3_cbc"),
            bin(K16),
            bin(DES3_IV),
            bin(b"12345678"),
            atom("true"),
        ],
    )
    .expect_err("16-byte key for des_ede3_cbc must fail");
    assert_eq!(error_reason(&err), "badarg");
}

#[test]
fn des_ede3_cbc_short_iv_is_badarg() {
    let table = BifTable::new();
    // 8-byte IV is correct; a 16-byte IV is wrong for an 8-byte-block cipher.
    let err = call(
        &table,
        "crypto_one_time",
        &[
            atom("des_ede3_cbc"),
            bin(DES3_KEY),
            bin(IV16),
            bin(b"12345678"),
            atom("true"),
        ],
    )
    .expect_err("16-byte IV for des_ede3_cbc must fail");
    assert_eq!(error_reason(&err), "badarg");
}

// ---------------------------------------------------------------------------
// Streaming init/update/final must equal the one-shot ciphertext
// ---------------------------------------------------------------------------

#[test]
fn streaming_equals_one_shot() {
    let table = BifTable::new();
    for (cipher, key, iv, expected) in one_time_vectors() {
        let state = call(
            &table,
            "crypto_init",
            &[atom(cipher), bin(key), bin(iv), atom("true")],
        )
        .unwrap_or_else(|e| panic!("crypto_init {cipher} raised {}", error_reason(&e)));

        // Feed the plaintext in two block-aligned chunks (16 + 16) to prove
        // the running IV / keystream carries across update calls.
        let chunk1 = call(&table, "crypto_update", &[state.clone(), bin(&PT32[..16])])
            .unwrap_or_else(|e| panic!("crypto_update {cipher} raised {}", error_reason(&e)));
        let chunk2 = call(&table, "crypto_update", &[state.clone(), bin(&PT32[16..])])
            .unwrap_or_else(|e| panic!("crypto_update {cipher} raised {}", error_reason(&e)));
        let fin = call(&table, "crypto_final", &[state])
            .unwrap_or_else(|e| panic!("crypto_final {cipher} raised {}", error_reason(&e)));

        let mut out = term_bytes(&chunk1);
        out.extend_from_slice(&term_bytes(&chunk2));
        out.extend_from_slice(&term_bytes(&fin));
        assert_eq!(
            hex(&out),
            expected,
            "streaming({cipher}) must equal one-shot ciphertext"
        );
    }
}

// ---------------------------------------------------------------------------
// AEAD: crypto_one_time_aead/6,7 KAT vs OTP
// ---------------------------------------------------------------------------

/// `(cipher, key, iv, expected_ct_hex, expected_tag_hex)` from OTP, AAD = "aad".
type AeadVec = (
    &'static str,
    &'static [u8],
    &'static [u8],
    &'static str,
    &'static str,
);

fn aead_vectors() -> Vec<AeadVec> {
    vec![
        (
            "aes_128_gcm",
            K16,
            b"123456789012",
            "f66070c6df5bb19c09a8fa1e6c437d1354fbe1e9a1ae34064cb16309e7e5652b",
            "f5ba1fda54d2c8c52ec7044cc3e27553",
        ),
        (
            "aes_192_gcm",
            K24,
            b"123456789012",
            "9888681d9a38f9aab461079aa6f28659ce36afb04dc374847e7cd88e5cb25e68",
            "de736de9f1f07c879647b0072f3becdb",
        ),
        (
            "aes_256_gcm",
            K32,
            b"123456789012",
            "b96bfbc0924d06696ba66087658b66f5a6dbdb410cc92ea77f6465974909c217",
            "bc0a2147942e0405731756dd9d49e6ed",
        ),
        (
            "chacha20_poly1305",
            K32,
            b"123456789012",
            "7eed1bc1fe490888d6772c01c0d2c39b85df5e7bce5bb26c87e30d47dcbfe4bf",
            "cd894c2409daa07d59118e8a4a7b0590",
        ),
    ]
}

#[test]
fn crypto_one_time_aead_matches_otp() {
    let table = BifTable::new();
    let aad = b"aad";
    for (cipher, key, iv, expected_ct, expected_tag) in aead_vectors() {
        // Encrypt: arity-6 (default 16-byte tag).
        let res = call(
            &table,
            "crypto_one_time_aead",
            &[
                atom(cipher),
                bin(key),
                bin(iv),
                bin(PT32),
                bin(aad),
                atom("true"),
            ],
        )
        .unwrap_or_else(|e| panic!("aead {cipher} encrypt raised {}", error_reason(&e)));
        let ReprView::Tuple(parts) = res.view() else {
            panic!("aead encrypt must return {{CipherText, Tag}}");
        };
        assert_eq!(parts.len(), 2);
        assert_eq!(
            hex(&term_bytes(&parts[0])),
            expected_ct,
            "aead({cipher}) ciphertext must match OTP 29.0.5"
        );
        assert_eq!(
            hex(&term_bytes(&parts[1])),
            expected_tag,
            "aead({cipher}) tag must match OTP 29.0.5"
        );

        // Decrypt: arity-7 with the tag binary must round-trip.
        let pt = call(
            &table,
            "crypto_one_time_aead",
            &[
                atom(cipher),
                bin(key),
                bin(iv),
                bin(&from_hex(expected_ct)),
                bin(aad),
                bin(&from_hex(expected_tag)),
                atom("false"),
            ],
        )
        .unwrap_or_else(|e| panic!("aead {cipher} decrypt raised {}", error_reason(&e)));
        assert_eq!(
            term_bytes(&pt),
            PT32,
            "aead({cipher}) decrypt must round-trip"
        );

        // Bad tag returns the atom `error` as a *value*, not an exception.
        // OTP 29.0.5 contract: `DecryptResult :: OutPlainText | error`
        // (crypto.erl:1817). Verified live: a corrupted tag yields `error`.
        let mut bad_tag = from_hex(expected_tag);
        bad_tag[0] ^= 0xff;
        let res = call(
            &table,
            "crypto_one_time_aead",
            &[
                atom(cipher),
                bin(key),
                bin(iv),
                bin(&from_hex(expected_ct)),
                bin(aad),
                bin(&bad_tag),
                atom("false"),
            ],
        )
        .unwrap_or_else(|e| {
            panic!(
                "aead {cipher} bad-tag must not raise, got {}",
                error_reason(&e)
            )
        });
        assert!(
            matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
            "aead({cipher}) bad-tag failure must return the atom `error`, got {res:?}"
        );
    }
}

// `aes_gcm` alias resolves the variant by key length; assert it equals the
// explicit-variant ciphertext + tag for a 256-bit key.
#[test]
fn aes_gcm_alias_matches_aes_256_gcm() {
    let table = BifTable::new();
    let aad = b"aad";
    let iv = b"123456789012";
    let res = call(
        &table,
        "crypto_one_time_aead",
        &[
            atom("aes_gcm"),
            bin(K32),
            bin(iv),
            bin(PT32),
            bin(aad),
            atom("true"),
        ],
    )
    .expect("aes_gcm alias must encrypt");
    let ReprView::Tuple(parts) = res.view() else {
        panic!("expected {{CT, Tag}}");
    };
    assert_eq!(
        hex(&term_bytes(&parts[0])),
        "b96bfbc0924d06696ba66087658b66f5a6dbdb410cc92ea77f6465974909c217"
    );
    assert_eq!(
        hex(&term_bytes(&parts[1])),
        "bc0a2147942e0405731756dd9d49e6ed"
    );
}

// ---------------------------------------------------------------------------
// Error shapes -- diffed against OTP behaviour
// ---------------------------------------------------------------------------

#[test]
fn cbc_short_iv_is_badarg() {
    let table = BifTable::new();
    let err = call(
        &table,
        "crypto_one_time",
        &[
            atom("aes_128_cbc"),
            bin(K16),
            bin(b"short"),
            bin(PT32),
            atom("true"),
        ],
    )
    .expect_err("8-byte IV for CBC must fail");
    assert_eq!(error_reason(&err), "badarg");
}

#[test]
fn cbc_non_block_aligned_input_returns_block_aligned_prefix() {
    let table = BifTable::new();
    // 15 bytes is not a multiple of the 16-byte AES block. OTP runs OpenSSL EVP
    // with padding disabled, so a sub-block input returns the block-aligned
    // prefix -- here `<<>>` (zero whole blocks) -- NOT `badarg`. Probed live
    // against OTP 29.0.5. See tests/aes_unaligned_oracle.rs for the full sweep.
    let ct = call(
        &table,
        "crypto_one_time",
        &[
            atom("aes_128_cbc"),
            bin(K16),
            bin(IV16),
            bin(b"not_block_align"),
            atom("true"),
        ],
    )
    .expect("sub-block CBC input must return the prefix, not raise");
    assert!(
        term_bytes(&ct).is_empty(),
        "15-byte input yields the empty block-aligned prefix"
    );
}

#[test]
fn unknown_cipher_is_structured_badarg() {
    let table = BifTable::new();
    let err = call(
        &table,
        "crypto_one_time",
        &[
            atom("rot13_cbc"),
            bin(K16),
            bin(IV16),
            bin(PT32),
            atom("true"),
        ],
    )
    .expect_err("unknown cipher must fail");
    // OTP 29 raises {badarg,{"api_ng.c",244},"Unknown cipher"}.
    assert_eq!(error_reason(&err), "badarg");
}

#[test]
fn aead_cipher_through_non_aead_path_is_badarg() {
    let table = BifTable::new();
    // OTP's AEAD_CIPHER guard rejects GCM in crypto_one_time/crypto_init.
    let err = call(
        &table,
        "crypto_one_time",
        &[
            atom("aes_128_gcm"),
            bin(K16),
            bin(b"123456789012"),
            bin(PT32),
            atom("true"),
        ],
    )
    .expect_err("AEAD cipher in non-AEAD one_time must fail");
    assert_eq!(error_reason(&err), "badarg");
}
