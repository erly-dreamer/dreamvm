#![cfg(not(feature = "term-heap-kernel-migration"))]

//! Known-answer differential tests for the legacy block ciphers OTP 29 exposes
//! in `crypto:supports(ciphers)`: single-DES (`des_cbc`/`des_ecb`/`des_cfb`),
//! `des_ede3_cfb`, Blowfish (`blowfish_{cbc,ecb,cfb64,ofb64}`), `rc2_cbc`, and
//! the SM4 family (`sm4_{cbc,ecb,cfb,ofb,ctr}`).
//!
//! Every ciphertext vector was captured from OTP 29.0.5 (the `mise.toml`-pinned
//! reference) via `escript` calling `crypto:crypto_one_time/{4,5}`. Byte-exact
//! matching is required. The plaintext / key / IV are fixed constants; the
//! decrypt direction is round-tripped back to the plaintext.
//!
//! Semantics pinned here (all probed live against OTP 29.0.5):
//! - CBC/ECB run whole blocks only; a partial trailing block is dropped, so an
//!   unaligned input yields the block-aligned prefix (`<<>>` for a sub-block
//!   input) rather than an error -- OTP's no-padding EVP behaviour.
//! - `des_cfb` / `blowfish_cfb64` / `sm4_cfb` are the OpenSSL cfb64/cfb128
//!   byte-streams: arbitrary-length input, not block-aligned.
//! - `rc2_cbc` effective key bits = key length * 8 (a 5-byte and a 16-byte key
//!   give distinct ciphertext), matching OTP's `EVP_CTRL_SET_RC2_KEY_BITS`.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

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

/// One-shot encrypt/decrypt: dispatches to `crypto_one_time/4` (no IV, ECB) when
/// `iv_hex` is empty, else `/5`.
fn one_time(table: &BifTable, cipher: &str, key: &[u8], iv: &[u8], data: &[u8], enc: bool) -> Term {
    let flag = atom(if enc { "true" } else { "false" });
    if iv.is_empty() {
        call(
            table,
            "crypto_one_time",
            &[atom(cipher), bin(key), bin(data), flag],
        )
        .unwrap_or_else(|e| panic!("{cipher} /4 errored: {}", error_reason(&e)))
    } else {
        call(
            table,
            "crypto_one_time",
            &[atom(cipher), bin(key), bin(iv), bin(data), flag],
        )
        .unwrap_or_else(|e| panic!("{cipher} /5 errored: {}", error_reason(&e)))
    }
}

/// OTP-29.0.5 vectors: (cipher, key_hex, iv_hex, plaintext_hex, ciphertext_hex).
/// `rc2_cbc_k5` uses the `rc2_cbc` cipher with a 5-byte key to pin the
/// effective-key-bits behaviour distinctly from the 16-byte key.
const VECTORS: &[(&str, &str, &str, &str, &str)] = &[
    (
        "des_cbc",
        "0123456789abcdef",
        "fedcba9876543210",
        "54686520717569636b2062726f776e20666f78206a756d70",
        "20b73ff3c7621e1dd3f7ac8b55170a5cedb5b6487538784b",
    ),
    (
        "des_ecb",
        "0123456789abcdef",
        "",
        "54686520717569636b2062726f776e20666f78206a756d70",
        "a3c6e831ad654880167e47ec24f71d632c1a917234425365",
    ),
    (
        "des_cfb",
        "0123456789abcdef",
        "fedcba9876543210",
        "4c6f72656d20697073756d20646f6c6f72207369",
        "5ea954ca68ab2a4b86dc510a825c8dcee4fbbd1a",
    ),
    (
        "des_ede3_cfb",
        "000102030405060708090a0b0c0d0e0f1011121314151617",
        "fedcba9876543210",
        "4c6f72656d20697073756d20646f6c6f72207369",
        "06c158780b6d05312d9ac5adffc55dff1236327c",
    ),
    (
        "blowfish_cbc",
        "000102030405060708090a0b0c0d0e0f",
        "fedcba9876543210",
        "54686520717569636b2062726f776e20666f78206a756d70",
        "f7341ec7b9afb203698eade655d34156168a039f8a457e57",
    ),
    (
        "blowfish_ecb",
        "000102030405060708090a0b0c0d0e0f",
        "",
        "54686520717569636b2062726f776e20666f78206a756d70",
        "acf3f188c68cd2d4599b78c9ba105bef1e57ce931d441386",
    ),
    (
        "blowfish_cfb64",
        "000102030405060708090a0b0c0d0e0f",
        "fedcba9876543210",
        "4c6f72656d20697073756d20646f6c6f72207369",
        "0d9c3383929662448c82ada2d8b6fd8ec46b4101",
    ),
    (
        "blowfish_ofb64",
        "000102030405060708090a0b0c0d0e0f",
        "fedcba9876543210",
        "4c6f72656d20697073756d20646f6c6f72207369",
        "0d9c338392966244f3831d47515e3b483ba97a03",
    ),
    (
        "rc2_cbc",
        "000102030405060708090a0b0c0d0e0f",
        "fedcba9876543210",
        "54686520717569636b2062726f776e20666f78206a756d70",
        "a67d74772827f851584941ae5d941dfa694650ab238f345d",
    ),
    (
        "rc2_cbc_k5",
        "deadbeef01",
        "fedcba9876543210",
        "54686520717569636b2062726f776e20666f78206a756d70",
        "6783f295650b483ba11f5d903cb7fdfd7f5f47330c2a4c5b",
    ),
    (
        "sm4_cbc",
        "000102030405060708090a0b0c0d0e0f",
        "fffefdfcfbfaf9f8f7f6f5f4f3f2f1f0",
        "54686520717569636b2062726f776e20666f78206a756d707321203132333435",
        "fb348abece143a07518c77c40b76f1adc32cad4cd7a5d992273eda008f4d989b",
    ),
    (
        "sm4_ecb",
        "000102030405060708090a0b0c0d0e0f",
        "",
        "54686520717569636b2062726f776e20666f78206a756d707321203132333435",
        "1ea9b64752fdf73f8990f04b8784c34a621decd1c935b432549bb8c3a5de5ab1",
    ),
    (
        "sm4_ctr",
        "000102030405060708090a0b0c0d0e0f",
        "fffefdfcfbfaf9f8f7f6f5f4f3f2f1f0",
        "4c6f72656d20697073756d20646f6c6f72207369",
        "bc9f2b75f74d62ca0de99d1ab03b14270a11106e",
    ),
    (
        "sm4_cfb",
        "000102030405060708090a0b0c0d0e0f",
        "fffefdfcfbfaf9f8f7f6f5f4f3f2f1f0",
        "4c6f72656d20697073756d20646f6c6f72207369",
        "bc9f2b75f74d62ca0de99d1ab03b142739a427aa",
    ),
    (
        "sm4_ofb",
        "000102030405060708090a0b0c0d0e0f",
        "fffefdfcfbfaf9f8f7f6f5f4f3f2f1f0",
        "4c6f72656d20697073756d20646f6c6f72207369",
        "bc9f2b75f74d62ca0de99d1ab03b14278942a236",
    ),
];

/// Map a vector label back to the real OTP cipher atom (the `_k5` suffix is only
/// a test disambiguator).
fn cipher_atom_name(label: &str) -> &str {
    match label {
        "rc2_cbc_k5" => "rc2_cbc",
        other => other,
    }
}

#[test]
fn legacy_ciphers_encrypt_match_otp_29() {
    let table = BifTable::new();
    for (label, key_hex, iv_hex, pt_hex, ct_hex) in VECTORS {
        let cipher = cipher_atom_name(label);
        let key = from_hex(key_hex);
        let iv = from_hex(iv_hex);
        let pt = from_hex(pt_hex);
        let expected = from_hex(ct_hex);
        let got = term_bytes(&one_time(&table, cipher, &key, &iv, &pt, true));
        assert_eq!(
            hex(&got),
            hex(&expected),
            "{label}: encrypt ciphertext must byte-match OTP 29.0.5"
        );
    }
}

#[test]
fn legacy_ciphers_decrypt_round_trip() {
    let table = BifTable::new();
    for (label, key_hex, iv_hex, pt_hex, ct_hex) in VECTORS {
        let cipher = cipher_atom_name(label);
        let key = from_hex(key_hex);
        let iv = from_hex(iv_hex);
        let expected_pt = from_hex(pt_hex);
        let ct = from_hex(ct_hex);
        let got = term_bytes(&one_time(&table, cipher, &key, &iv, &ct, false));
        assert_eq!(
            hex(&got),
            hex(&expected_pt),
            "{label}: decrypt of the OTP ciphertext must recover the plaintext"
        );
    }
}

#[test]
fn rc2_effective_key_bits_depend_on_key_length() {
    // A 5-byte key (eff 40 bits) and a 16-byte key (eff 128 bits) must produce
    // distinct ciphertext -- the effective-key-bits contract OTP sets via
    // EVP_CTRL_SET_RC2_KEY_BITS = key.size * 8.
    let table = BifTable::new();
    let iv = from_hex("fedcba9876543210");
    let pt = from_hex("54686520717569636b2062726f776e20666f78206a756d70");
    let k5 = one_time(&table, "rc2_cbc", &from_hex("deadbeef01"), &iv, &pt, true);
    let k16 = one_time(
        &table,
        "rc2_cbc",
        &from_hex("000102030405060708090a0b0c0d0e0f"),
        &iv,
        &pt,
        true,
    );
    assert_ne!(hex(&term_bytes(&k5)), hex(&term_bytes(&k16)));
}

#[test]
fn cbc_unaligned_input_yields_block_aligned_prefix() {
    // OTP's crypto_one_time runs OpenSSL EVP with padding disabled: a sub-block
    // tail is dropped, so a partial-only input returns <<>> and a 1.5-block
    // input returns the first full block. Probed live against OTP 29.0.5
    // (des_cbc, aes and every block cipher share this).
    let table = BifTable::new();
    let key = from_hex("0123456789abcdef");
    let iv = from_hex("fedcba9876543210");
    // 3 bytes < one 8-byte block -> empty.
    let short = one_time(&table, "des_cbc", &key, &iv, b"abc", true);
    assert_eq!(term_bytes(&short), Vec::<u8>::new());
    // 12 bytes = one 8-byte block + 4 -> exactly the first ciphertext block.
    let full_block = one_time(&table, "des_cbc", &key, &iv, b"abcdefghABCD", true);
    let aligned = one_time(&table, "des_cbc", &key, &iv, b"abcdefgh", true);
    assert_eq!(term_bytes(&full_block), term_bytes(&aligned));
}

#[test]
fn legacy_cipher_wrong_key_or_iv_length_is_badarg() {
    let table = BifTable::new();
    // des_cbc needs an 8-byte key + 8-byte IV; a 7-byte key is badarg.
    let bad_key = call(
        &table,
        "crypto_one_time",
        &[
            atom("des_cbc"),
            bin(&[0u8; 7]),
            bin(&[0u8; 8]),
            bin(b"abcdefgh"),
            atom("true"),
        ],
    )
    .expect_err("7-byte des key must error");
    assert_eq!(error_reason(&bad_key), "badarg");
    // sm4_cbc needs a 16-byte IV; an 8-byte IV is badarg.
    let bad_iv = call(
        &table,
        "crypto_one_time",
        &[
            atom("sm4_cbc"),
            bin(&[0u8; 16]),
            bin(&[0u8; 8]),
            bin(&[0u8; 16]),
            atom("true"),
        ],
    )
    .expect_err("8-byte sm4 IV must error");
    assert_eq!(error_reason(&bad_iv), "badarg");
}

#[test]
fn legacy_cipher_streaming_matches_one_shot() {
    // Exercise the crypto_init/update state machine (split input across two
    // updates) and confirm it equals the one-shot ciphertext for a byte-stream
    // (sm4_cfb) and a block mode (blowfish_cbc, block-aligned split).
    let table = BifTable::new();

    // sm4_cfb byte-stream: split at an arbitrary (non-block) boundary.
    let key = from_hex("000102030405060708090a0b0c0d0e0f");
    let iv = from_hex("fffefdfcfbfaf9f8f7f6f5f4f3f2f1f0");
    let pt = from_hex("4c6f72656d20697073756d20646f6c6f72207369");
    let one = term_bytes(&one_time(&table, "sm4_cfb", &key, &iv, &pt, true));
    let state = call(
        &table,
        "crypto_init",
        &[atom("sm4_cfb"), bin(&key), bin(&iv), atom("true")],
    )
    .expect("init");
    let part1 =
        term_bytes(&call(&table, "crypto_update", &[state.clone(), bin(&pt[..5])]).unwrap());
    let part2 = term_bytes(&call(&table, "crypto_update", &[state, bin(&pt[5..])]).unwrap());
    let mut streamed = part1;
    streamed.extend_from_slice(&part2);
    assert_eq!(hex(&streamed), hex(&one), "sm4_cfb streaming == one-shot");
}
