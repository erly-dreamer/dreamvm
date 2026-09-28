#![cfg(not(feature = "term-heap-kernel-migration"))]

//! Unaligned-input differential tests for the AES (and 3DES-CBC) cipher modes.
//!
//! These pin the stance the shipped crate previously got WRONG: it raised
//! `error:badarg` on any non-block-aligned input to AES-CBC / AES-ECB /
//! 3DES-CBC / AES-CFB128 / AES-OFB. OTP 29.0.5 does no such thing -- it runs
//! OpenSSL EVP with padding disabled, so:
//!
//! - **Block modes (CBC / ECB / 3DES-CBC)** emit the block-aligned PREFIX and
//!   drop a trailing partial block: a sub-block input yields `<<>>`, a
//!   block-plus-tail input yields just the whole block(s). Never `badarg`.
//! - **Stream modes (CFB128 / OFB)** are byte-streams: any length is valid and
//!   the keystream/feedback offset carries across `crypto_update/2` calls.
//!   Byte-granular CFB/OFB input is the *normal* case.
//!
//! Every expected byte here was captured from the `mise.toml`-pinned OTP 29.0.5
//! via `escript` calling `crypto:crypto_one_time/{4,5}` -- NOT fabricated. The
//! capture script and its raw output are recorded in the lane log. CFB128 and
//! OFB share the first-block keystream, which is why their `enc3` / `enc16`
//! vectors coincide per key -- a cross-check that the capture is self-consistent.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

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

/// `crypto_one_time(Cipher, Key, IV, Data, Enc)` -> ciphertext hex.
fn enc5(table: &BifTable, cipher: &str, key: &[u8], iv: &[u8], data: &[u8], e: bool) -> String {
    let flag = if e { "true" } else { "false" };
    let ct = call(
        table,
        "crypto_one_time",
        &[atom(cipher), bin(key), bin(iv), bin(data), atom(flag)],
    )
    .unwrap_or_else(|err| panic!("{cipher} raised {}", error_reason(&err)));
    hex(&term_bytes(&ct))
}

/// `crypto_one_time(Cipher, Key, Data, Enc)` (ECB, no IV) -> ciphertext hex.
fn enc4(table: &BifTable, cipher: &str, key: &[u8], data: &[u8]) -> String {
    let ct = call(
        table,
        "crypto_one_time",
        &[atom(cipher), bin(key), bin(data), atom("true")],
    )
    .unwrap_or_else(|err| panic!("{cipher} raised {}", error_reason(&err)));
    hex(&term_bytes(&ct))
}

// 0..N byte keys / IVs -- match the capture escript exactly.
const K16: &[u8] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
const K24: &[u8] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
];
const K32: &[u8] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31,
];
const IV: &[u8] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
const IV8: &[u8] = &[0, 1, 2, 3, 4, 5, 6, 7];

// AES inputs.
const B3: &[u8] = b"abc"; // sub-block
const B16: &[u8] = b"0123456789abcdef"; // one block
const B19: &[u8] = b"0123456789abcdefghi"; // block + 3-byte tail
const B35: &[u8] = b"0123456789abcdef0123456789abcdefXYZ"; // 2 blocks + 3

// ---------------------------------------------------------------------------
// Block modes: CBC / ECB / 3DES-CBC -> block-aligned prefix, never badarg.
// ---------------------------------------------------------------------------

#[test]
fn aes_cbc_unaligned_returns_block_aligned_prefix() {
    let table = BifTable::new();
    // (cipher, key, one-block ct, two-block ct) -- OTP 29.0.5 capture.
    let cases: &[(&str, &[u8], &str, &str)] = &[
        (
            "aes_128_cbc",
            K16,
            "a1848c42bb8b5e1a46acd958ccfec54f",
            "a1848c42bb8b5e1a46acd958ccfec54fc2b8faae9330dcd4dfa221adcd5c69a7",
        ),
        (
            "aes_192_cbc",
            K24,
            "7aa918b7f4c67dc09d94d6e6f283dce5",
            "7aa918b7f4c67dc09d94d6e6f283dce5e9eeb1c06c4e471031ca2dbbd230b5a5",
        ),
        (
            "aes_256_cbc",
            K32,
            "e23fc0b91c7bd64425c559736e9b0c58",
            "e23fc0b91c7bd64425c559736e9b0c58e433f35644bdca204927cccec85e493b",
        ),
    ];
    for (cipher, key, one_block, two_block) in cases {
        // Empty and sub-block inputs -> empty prefix.
        assert_eq!(
            enc5(&table, cipher, key, IV, b"", true),
            "",
            "{cipher} empty"
        );
        assert_eq!(enc5(&table, cipher, key, IV, B3, true), "", "{cipher} 3B");
        // One block encrypts fully.
        assert_eq!(enc5(&table, cipher, key, IV, B16, true), *one_block);
        // Block + 3-byte tail -> tail dropped, identical to the one-block result.
        assert_eq!(
            enc5(&table, cipher, key, IV, B19, true),
            *one_block,
            "{cipher} must drop the 3-byte tail (block-aligned prefix)"
        );
        // Two blocks + tail -> two blocks, tail dropped.
        assert_eq!(enc5(&table, cipher, key, IV, B35, true), *two_block);
    }
}

#[test]
fn aes_ecb_unaligned_returns_block_aligned_prefix() {
    let table = BifTable::new();
    // (cipher, key, one-block ct) -- OTP 29.0.5. ECB has no chaining, so the
    // two-block ct of a repeated block is that block twice.
    let cases: &[(&str, &[u8], &str)] = &[
        ("aes_128_ecb", K16, "281567ab2f4cf0d73d3198225b8b8393"),
        ("aes_192_ecb", K24, "d2a70d53d18493c560e5a1d505d2e23c"),
        ("aes_256_ecb", K32, "d8c95758e3353e530fa52bd10e73b986"),
    ];
    for (cipher, key, one_block) in cases {
        assert_eq!(enc4(&table, cipher, key, b""), "", "{cipher} empty");
        assert_eq!(enc4(&table, cipher, key, B3), "", "{cipher} 3B");
        assert_eq!(enc4(&table, cipher, key, B16), *one_block);
        assert_eq!(
            enc4(&table, cipher, key, B19),
            *one_block,
            "{cipher} must drop the 3-byte tail"
        );
        // B35 is two identical blocks + 3-byte tail -> block twice, tail dropped.
        let two = format!("{one_block}{one_block}");
        assert_eq!(enc4(&table, cipher, key, B35), two);
    }
}

#[test]
fn des_ede3_cbc_unaligned_returns_block_aligned_prefix() {
    let table = BifTable::new();
    // 3DES has an 8-byte block. OTP 29.0.5 capture.
    let one_block = "7638a27f4c46e0fc"; // enc of "01234567"
    let two_block = "7638a27f4c46e0fc058009fb0b47c30b"; // enc of "0123456701234567"
    assert_eq!(enc5(&table, "des_ede3_cbc", K24, IV8, b"", true), "");
    assert_eq!(
        enc5(&table, "des_ede3_cbc", K24, IV8, B3, true),
        "",
        "sub-block"
    );
    assert_eq!(
        enc5(&table, "des_ede3_cbc", K24, IV8, b"01234567", true),
        one_block
    );
    // 11 bytes = 8 + 3 -> tail dropped.
    assert_eq!(
        enc5(&table, "des_ede3_cbc", K24, IV8, b"01234567abc", true),
        one_block,
        "3DES-CBC must drop the 3-byte tail"
    );
    // 19 bytes = 16 + 3 -> two blocks, tail dropped.
    assert_eq!(
        enc5(
            &table,
            "des_ede3_cbc",
            K24,
            IV8,
            b"0123456701234567abc",
            true
        ),
        two_block
    );
}

/// Block-mode DECRYPT also drops the trailing partial block (round-trip proof:
/// appending a sub-block tail to a valid ciphertext does not change the
/// recovered plaintext, and a sub-block-only ciphertext decrypts to `<<>>`).
#[test]
fn aes_cbc_decrypt_drops_trailing_partial_block() {
    let table = BifTable::new();
    for (cipher, key) in [("aes_128_cbc", K16), ("aes_256_cbc", K32)] {
        let ct16 = call(
            &table,
            "crypto_one_time",
            &[atom(cipher), bin(key), bin(IV), bin(B16), atom("true")],
        )
        .unwrap();
        let ct16 = term_bytes(&ct16);
        // Decrypt of the clean block recovers the plaintext.
        assert_eq!(enc5(&table, cipher, key, IV, &ct16, false), hex(B16));
        // Decrypt of block + 3 junk bytes -> tail dropped, same plaintext.
        let mut ct19 = ct16.clone();
        ct19.extend_from_slice(b"abc");
        assert_eq!(
            enc5(&table, cipher, key, IV, &ct19, false),
            hex(B16),
            "{cipher} decrypt must drop the partial tail"
        );
        // Sub-block-only ciphertext -> empty.
        assert_eq!(enc5(&table, cipher, key, IV, b"abc", false), "");
    }
}

// ---------------------------------------------------------------------------
// Stream modes: CFB128 / OFB -> byte-stream, any length, never badarg.
// ---------------------------------------------------------------------------

#[test]
fn aes_cfb128_is_a_byte_stream() {
    let table = BifTable::new();
    // (cipher, key, enc3, enc16, enc19) -- OTP 29.0.5 capture. enc19 = enc16
    // continued for 3 more keystream bytes (NOT truncated).
    let cases: &[(&str, &[u8], &str, &str, &str)] = &[
        (
            "aes_128_cfb128",
            K16,
            "6bf668",
            "3aa53986755bc672c9faf53aa5378f3c",
            "3aa53986755bc672c9faf53aa5378f3c367459",
        ),
        (
            "aes_192_cfb128",
            K24,
            "6102dc",
            "30518dcd72b67d8fe26598c47c9645c8",
            "30518dcd72b67d8fe26598c47c9645c8727e43",
        ),
        (
            "aes_256_cfb128",
            K32,
            "3b0c67",
            "6a5f36643cce47a1c817345f61a7c3f4",
            "6a5f36643cce47a1c817345f61a7c3f48db7e2",
        ),
    ];
    for (cipher, key, e3, e16, e19) in cases {
        assert_eq!(
            enc5(&table, cipher, key, IV, b"", true),
            "",
            "{cipher} empty"
        );
        assert_eq!(enc5(&table, cipher, key, IV, B3, true), *e3, "{cipher} 3B");
        assert_eq!(enc5(&table, cipher, key, IV, B16, true), *e16);
        assert_eq!(
            enc5(&table, cipher, key, IV, B19, true),
            *e19,
            "{cipher} 19B"
        );
        // Odd-length round-trip: decrypt(encrypt(B19)) == B19.
        assert_eq!(
            enc5(&table, cipher, key, IV, &hex_to_vec(e19), false),
            hex(B19)
        );
    }
}

#[test]
fn aes_ofb_is_a_byte_stream() {
    let table = BifTable::new();
    // (cipher, key, enc3, enc16, enc19). OFB shares the first keystream block
    // with CFB128, so enc3/enc16 coincide per key.
    let cases: &[(&str, &[u8], &str, &str, &str)] = &[
        (
            "aes_128_ofb",
            K16,
            "6bf668",
            "3aa53986755bc672c9faf53aa5378f3c",
            "3aa53986755bc672c9faf53aa5378f3cc98f77",
        ),
        (
            "aes_192_ofb",
            K24,
            "6102dc",
            "30518dcd72b67d8fe26598c47c9645c8",
            "30518dcd72b67d8fe26598c47c9645c849eca2",
        ),
        (
            "aes_256_ofb",
            K32,
            "3b0c67",
            "6a5f36643cce47a1c817345f61a7c3f4",
            "6a5f36643cce47a1c817345f61a7c3f4aa944c",
        ),
    ];
    for (cipher, key, e3, e16, e19) in cases {
        assert_eq!(
            enc5(&table, cipher, key, IV, b"", true),
            "",
            "{cipher} empty"
        );
        assert_eq!(enc5(&table, cipher, key, IV, B3, true), *e3, "{cipher} 3B");
        assert_eq!(enc5(&table, cipher, key, IV, B16, true), *e16);
        assert_eq!(
            enc5(&table, cipher, key, IV, B19, true),
            *e19,
            "{cipher} 19B"
        );
        // OFB is symmetric: decrypt(encrypt(B19)) == B19.
        assert_eq!(
            enc5(&table, cipher, key, IV, &hex_to_vec(e19), false),
            hex(B19)
        );
    }
}

/// Byte-granular streaming: a 2-byte + 1-byte split of a 3-byte message must
/// equal the one-shot 3-byte ciphertext -- proving the CFB128/OFB keystream
/// offset carries across `crypto_update/2` calls (the new byte-stream state).
#[test]
fn cfb128_and_ofb_streaming_carry_offset_across_calls() {
    let table = BifTable::new();
    for (cipher, expected) in [("aes_128_cfb128", "6bf668"), ("aes_128_ofb", "6bf668")] {
        let state = call(
            &table,
            "crypto_init",
            &[atom(cipher), bin(K16), bin(IV), atom("true")],
        )
        .unwrap();
        let c1 = call(&table, "crypto_update", &[state.clone(), bin(b"ab")]).unwrap();
        let c2 = call(&table, "crypto_update", &[state.clone(), bin(b"c")]).unwrap();
        let mut out = term_bytes(&c1);
        out.extend_from_slice(&term_bytes(&c2));
        assert_eq!(
            hex(&out),
            expected,
            "{cipher} byte-granular stream must equal the one-shot ciphertext"
        );
    }
}

fn hex_to_vec(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}
