//! Differential KAT battery from the `crypto` one-shot sweep (vs OTP 29.0.5).
//!
//! Every hex vector here was captured live from OTP 29.0.5 (the
//! `mise.toml`-pinned reference) via `escript` calling `crypto:*` and hex-
//! encoding the result with `binary:encode_hex/2`. Crypto must be byte-exact:
//! a single wrong byte is a silent security-relevant compatibility break, so
//! these assert exact bytes / exact result terms.
//!
//! Surface added by the one-shot sweep and pinned here:
//!
//! - `crypto:crypto_one_time(aes_{128,192,256}_ecb, ...)` (and the `aes_ecb`
//!   key-length alias) -- ECB block cipher, no IV, block-aligned, round-trip.
//! - `crypto:crypto_one_time(chacha20, ...)` -- standalone ChaCha20 stream
//!   cipher with the OpenSSL 16-byte IV layout (`[32-bit counter LE][nonce]`),
//!   including a non-zero initial counter and a multi-block (>64 byte) message
//!   that exercises the counter advance, plus an odd-length round-trip.
//! - `crypto:hash(md4, ...)` -- MD4 (RFC 1320; OTP `md4` atom).
//! - `crypto:mac(cmac, aes_128_cbc, ...)` and `crypto:mac(poly1305, ...)` KATs.
//! - `crypto:mod_pow/3` -- zero-result encodes as `<<>>` (not `<<0>>`), and a
//!   zero modulus raises `error:badarg` (not the atom `error`). Both probed
//!   live against OTP 29.0.5.
//! - `crypto:bytes_to_integer/1` preserves the `undefined` sentinel used for
//!   optional key material.
//! - `crypto:rand_uniform/2` accepts mixed small-integer and bignum bounds
//!   without narrowing either endpoint.
//! - AEAD decrypt tag mismatch returns the atom `error` as a value (the
//!   `DecryptResult :: OutPlainText | error` contract) -- the GCM/ChaCha20-
//!   Poly1305 bad-tag value cases live in `cipher_oracle.rs` / `oracle.rs`.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;
use num_bigint::BigInt;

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
        _ => unreachable!("crypto one-shot BIFs are synchronous, non-HO"),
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
        other => format!("{other:?}"),
    }
}

// Shared fixtures (identical to the OTP capture escript).
const K16: &[u8] = b"0123456789abcdef";
const K24: &[u8] = b"0123456789abcdef01234567";
const K32: &[u8] = b"0123456789abcdef0123456789abcdef";
const IV16: &[u8] = b"abcdef0123456789";
const PT16: &[u8] = b"sixteen-byte msg";

// ---------------------------------------------------------------------------
// AES-ECB one-shot KAT + round-trip
// ---------------------------------------------------------------------------

/// `crypto:crypto_one_time(aes_*_ecb, Key, Data, Enc)` matches OTP 29.0.5
/// byte-for-byte for all three key sizes, plus the `aes_ecb` key-length alias.
/// ECB is the /4 form (no IV).
#[test]
fn aes_ecb_one_shot_matches_otp() {
    let table = BifTable::new();
    // (cipher, key, expected_ct_hex) captured from OTP 29.0.5.
    let cases: &[(&str, &[u8], &str)] = &[
        ("aes_128_ecb", K16, "9e438e1f1959a42866ad5d525434558e"),
        ("aes_192_ecb", K24, "c1988e93c65a86f58c98c89dcbbcbf1d"),
        ("aes_256_ecb", K32, "9e96dbcff1db626da9b1ce0183bc27c8"),
        // `aes_ecb` resolves AES-128 from the 16-byte key length.
        ("aes_ecb", K16, "9e438e1f1959a42866ad5d525434558e"),
    ];
    for (cipher, key, expected) in cases {
        let ct = call(
            &table,
            "crypto_one_time",
            &[atom(cipher), bin(key), bin(PT16), atom("true")],
        )
        .unwrap_or_else(|e| panic!("{cipher} encrypt raised {}", error_reason(&e)));
        assert_eq!(
            hex(&term_bytes(&ct)),
            *expected,
            "{cipher} ciphertext must match OTP 29.0.5"
        );
        // Decrypt round-trip recovers the plaintext.
        let pt = call(
            &table,
            "crypto_one_time",
            &[atom(cipher), bin(key), ct, atom("false")],
        )
        .unwrap_or_else(|e| panic!("{cipher} decrypt raised {}", error_reason(&e)));
        assert_eq!(
            term_bytes(&pt),
            PT16,
            "{cipher} round-trip must recover plaintext"
        );
    }
}

/// ECB with a sub-block input returns the block-aligned prefix (`<<>>` here),
/// NOT `badarg`: OTP runs OpenSSL EVP with padding disabled, which drops a
/// trailing partial block. Probed live against OTP 29.0.5
/// (`crypto:crypto_one_time(aes_128_ecb, K16, <<"abc">>, true) =:= <<>>`). The
/// full unaligned sweep across CBC/ECB/CFB128/OFB/3DES lives in
/// `tests/aes_unaligned_oracle.rs`.
#[test]
fn aes_ecb_sub_block_input_returns_empty_prefix() {
    let table = BifTable::new();
    let ct = call(
        &table,
        "crypto_one_time",
        &[atom("aes_128_ecb"), bin(K16), bin(b"abc"), atom("true")],
    )
    .expect("sub-block ECB input must return the (empty) prefix, not raise");
    assert!(
        term_bytes(&ct).is_empty(),
        "sub-block ECB input yields the empty block-aligned prefix"
    );
}

// ---------------------------------------------------------------------------
// ChaCha20 standalone one-shot KAT
// ---------------------------------------------------------------------------

/// `crypto:crypto_one_time(chacha20, Key, IV, Data, Enc)` matches OTP 29.0.5
/// for the OpenSSL 16-byte IV layout (`[32-bit counter LE][96-bit nonce]`),
/// including a non-zero initial counter and a >64-byte message (counter
/// advance), and round-trips an odd-length message.
#[test]
fn chacha20_one_shot_matches_otp() {
    let table = BifTable::new();

    // Counter 0, nonce = IV16[4..16].
    let ct = call(
        &table,
        "crypto_one_time",
        &[
            atom("chacha20"),
            bin(K32),
            bin(IV16),
            bin(PT16),
            atom("true"),
        ],
    )
    .unwrap_or_else(|e| panic!("chacha20 raised {}", error_reason(&e)));
    assert_eq!(
        hex(&term_bytes(&ct)),
        "3149e477828f7db2ea5d0ec5cbaf8344",
        "chacha20 (counter 0) must match OTP 29.0.5"
    );

    // Non-zero initial block counter (5) packed little-endian in the IV head.
    let mut iv_ctr = 5u32.to_le_bytes().to_vec();
    iv_ctr.extend_from_slice(b"abcdef012345");
    let ct_ctr = call(
        &table,
        "crypto_one_time",
        &[
            atom("chacha20"),
            bin(K32),
            bin(&iv_ctr),
            bin(PT16),
            atom("true"),
        ],
    )
    .unwrap_or_else(|e| panic!("chacha20 ctr5 raised {}", error_reason(&e)));
    assert_eq!(
        hex(&term_bytes(&ct_ctr)),
        "177819a75d7b22a4e71d5b59567e7d21",
        "chacha20 with initial counter 5 must match OTP 29.0.5"
    );

    // 128-byte message: spans 2 ChaCha20 blocks, exercising the counter advance.
    let long: Vec<u8> = b"0123456789abcdef"
        .iter()
        .cycle()
        .take(128)
        .copied()
        .collect();
    let ct_long = call(
        &table,
        "crypto_one_time",
        &[
            atom("chacha20"),
            bin(K32),
            bin(IV16),
            bin(&long),
            atom("true"),
        ],
    )
    .unwrap_or_else(|e| panic!("chacha20 long raised {}", error_reason(&e)));
    assert_eq!(
        hex(&term_bytes(&ct_long)),
        "7211ae30d3df25a8b01d1bc288a69545e3eeeaeac1a3332b7edf56cfcbf74d535bb45a9c\
         63af29182870d8eb8fd6577374653f9ef396b6f2f1caad4471f2ca40df5dd1bbe07cae21\
         49aad3c1dbe50cbd8208e053e9600b54292e94e5f16a3320ebdb58ec7c0c6017b4e4f85b\
         bd78cb6762e84e86f1eb8eaa4eed961978035777",
        "chacha20 multi-block keystream must match OTP 29.0.5"
    );

    // Odd-length round-trip (stream cipher: any length).
    let odd = b"odd-length payload!!";
    let enc = call(
        &table,
        "crypto_one_time",
        &[
            atom("chacha20"),
            bin(K32),
            bin(IV16),
            bin(odd),
            atom("true"),
        ],
    )
    .expect("chacha20 odd encrypt");
    let dec = call(
        &table,
        "crypto_one_time",
        &[atom("chacha20"), bin(K32), bin(IV16), enc, atom("false")],
    )
    .expect("chacha20 odd decrypt");
    assert_eq!(
        term_bytes(&dec),
        odd,
        "chacha20 round-trip must recover plaintext"
    );
}

/// ChaCha20 requires a 32-byte key (OTP: "Bad key size" `error:badarg`).
#[test]
fn chacha20_short_key_raises_badarg() {
    let table = BifTable::new();
    let err = call(
        &table,
        "crypto_one_time",
        &[
            atom("chacha20"),
            bin(K16),
            bin(IV16),
            bin(PT16),
            atom("true"),
        ],
    )
    .expect_err("chacha20 with a 16-byte key must raise");
    assert_eq!(error_reason(&err), "badarg");
}

// ---------------------------------------------------------------------------
// MD4 hash KAT
// ---------------------------------------------------------------------------

/// `crypto:hash(md4, ...)` matches OTP 29.0.5 (and RFC 1320). `md4` is
/// advertised in `crypto:supports(hashs)`, so it must produce real output.
#[test]
fn md4_hash_matches_otp() {
    let table = BifTable::new();
    let abc = unwrap_term(table.dispatch(
        table.lookup("crypto", "hash", 2).unwrap(),
        &[atom("md4"), bin(b"abc")],
    ))
    .expect("hash(md4, abc)");
    assert_eq!(hex(&term_bytes(&abc)), "a448017aaf21d8525fc10ae87aa6729d");

    let empty = unwrap_term(table.dispatch(
        table.lookup("crypto", "hash", 2).unwrap(),
        &[atom("md4"), bin(b"")],
    ))
    .expect("hash(md4, <<>>)");
    assert_eq!(hex(&term_bytes(&empty)), "31d6cfe0d16ae931b73c59d7e0c089c0");
}

// ---------------------------------------------------------------------------
// CMAC + Poly1305 KAT
// ---------------------------------------------------------------------------

/// `crypto:mac(cmac, aes_128_cbc, ...)` matches OTP 29.0.5. The empty-message
/// case is the RFC 4493 example-key K1 derivation anchor.
#[test]
fn cmac_aes128_matches_otp() {
    let table = BifTable::new();
    let key = from_hex("2b7e151628aed2a6abf7158809cf4f3c");
    let empty = call(
        &table,
        "mac",
        &[atom("cmac"), atom("aes_128_cbc"), bin(&key), bin(b"")],
    )
    .expect("cmac empty");
    assert_eq!(hex(&term_bytes(&empty)), "bb1d6929e95937287fa37d129b756746");

    let hello = call(
        &table,
        "mac",
        &[
            atom("cmac"),
            atom("aes_128_cbc"),
            bin(&key),
            bin(b"hello world"),
        ],
    )
    .expect("cmac hello");
    assert_eq!(hex(&term_bytes(&hello)), "51c8d6fecbc3d0c8a16feee9f450fb55");
}

/// `crypto:mac(poly1305, Key, Data)` matches the RFC 8439 2.5.2 vector
/// (cross-checked against OTP 29.0.5).
#[test]
fn poly1305_rfc8439_matches_otp() {
    let table = BifTable::new();
    let key = from_hex("85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b");
    // mac/3 form: crypto:mac(poly1305, Key, Data). The SubType is `undefined`
    // (poly1305 takes no sub-algorithm); the BIF is mac/4 with hash_algo ignored
    // for poly1305, so pass `undefined` as the sub-type.
    let mac = call(
        &table,
        "mac",
        &[
            atom("poly1305"),
            atom("undefined"),
            bin(&key),
            bin(b"Cryptographic Forum Research Group"),
        ],
    )
    .expect("poly1305");
    assert_eq!(hex(&term_bytes(&mac)), "a8061dc1305136c6c22b8baf0c0127a9");
}

// ---------------------------------------------------------------------------
// mod_pow/3 result encoding + zero-modulus error class
// ---------------------------------------------------------------------------

/// `crypto:mod_pow/3` encodes results as the minimal big-endian binary, with a
/// zero result as `<<>>` (probed: `mod_pow(6,2,9) =:= <<>>`), and raises
/// `error:badarg` on a zero modulus (probed: `mod_pow(4,13,0)` raises). An
/// earlier DREAM version returned `<<0>>` and the atom `error` respectively --
/// both BEAM-compat divergences from OTP 29.0.5.
///
/// Extended KAT table probed against OTP 29.0.5 (`crypto:mod_pow(B,E,M)`):
/// - 2^10 mod 1000 = 24 = <<24>>
/// - 3^13 mod 17   = 12 = <<12>>
/// - 65537^65537 mod 0xfffffffd = 0xcfc7d1f4 = <<0xcf, 0xc7, 0xd1, 0xf4>>
/// - 0^5 mod 7     = 0  = <<>>
/// - 5^0 mod 7     = 1  = <<1>>
/// - 5^3 mod 1     = 0  = <<>>
#[test]
fn mod_pow_result_encoding_matches_otp() {
    let table = BifTable::new();

    // Non-zero result: 4^13 mod 497 = 445 = 0x01bd.
    let nonzero = call(
        &table,
        "mod_pow",
        &[Term::int(4), Term::int(13), Term::int(497)],
    )
    .expect("mod_pow non-zero");
    assert_eq!(hex(&term_bytes(&nonzero)), "01bd");

    // Zero result: 6^2 mod 9 = 0 -> <<>>, NOT <<0>>.
    let zero = call(
        &table,
        "mod_pow",
        &[Term::int(6), Term::int(2), Term::int(9)],
    )
    .expect("mod_pow zero result");
    assert!(
        term_bytes(&zero).is_empty(),
        "a zero mod_pow result must encode as <<>>, got {:?}",
        term_bytes(&zero)
    );

    // Zero modulus: OTP raises error:badarg (OpenSSL rejects a zero modulus).
    let err = call(
        &table,
        "mod_pow",
        &[Term::int(4), Term::int(13), Term::int(0)],
    )
    .expect_err("mod_pow with zero modulus must raise");
    assert_eq!(error_reason(&err), "badarg");
}

/// Extended byte-exact KAT table for `crypto:mod_pow/3` vs OTP 29.0.5.
///
/// Each vector is `(base, exponent, modulus, expected_hex)` captured from
/// `crypto:mod_pow/3` on OTP 29.0.5 with `binary:encode_hex/2`.
#[test]
fn mod_pow_extended_kats_match_otp() {
    type Kat = (i64, i64, i64, &'static str);
    const KATS: &[Kat] = &[
        // 2^10 mod 1000 = 1024 mod 1000 = 24 = <<24>>
        (2, 10, 1000, "18"),
        // 3^13 mod 17 = 1594323 mod 17 = 12 = <<0c>>
        (3, 13, 17, "0c"),
        // base=0, exp=5, mod=7 -> 0 mod 7 = 0 -> <<>>
        (0, 5, 7, ""),
        // base=5, exp=0, mod=7 -> 1 mod 7 = 1 -> <<01>>
        (5, 0, 7, "01"),
        // base=5, exp=3, mod=1 -> 125 mod 1 = 0 -> <<>>
        (5, 3, 1, ""),
        // base=2, exp=10, mod=1024 -> 0 (since 2^10 == 1024) -> <<>>
        (2, 10, 1024, ""),
        // Binary key_integer() form: same result.
        // (verified inline via the integer form above; binary form tested below)
    ];

    let table = BifTable::new();
    for (b, e, m, expected) in KATS {
        let result = call(
            &table,
            "mod_pow",
            &[Term::int(*b), Term::int(*e), Term::int(*m)],
        )
        .unwrap_or_else(|err| panic!("mod_pow({b},{e},{m}) failed: {err:?}"));
        let got = hex(&term_bytes(&result));
        assert_eq!(
            got, *expected,
            "mod_pow({b},{e},{m}) expected {expected} got {got}"
        );
    }

    // 65537^65537 mod 0xfffffffd = 0xcfc7d1f4 (OTP 29.0.5 live capture).
    let r = call(
        &table,
        "mod_pow",
        &[
            Term::int(65537),
            Term::int(65537),
            Term::int(0xffff_fffd_i64),
        ],
    )
    .expect("65537^65537 mod 0xfffffffd");
    assert_eq!(
        hex(&term_bytes(&r)),
        "cfc7d1f4",
        "65537^65537 mod 0xfffffffd byte mismatch vs OTP 29.0.5"
    );
}

/// Binary `key_integer()` form: `mod_pow/3` also accepts binaries (big-endian
/// unsigned) for all three arguments. OTP 29.0.5 probed.
#[test]
fn mod_pow_binary_key_integer_form_matches_otp() {
    let table = BifTable::new();
    // 2^10 mod 1000 = 24, using binary args (big-endian unsigned).
    let base = bin(&[2u8]);
    let exp = bin(&[10u8]);
    let modulus = bin(&[3u8, 232u8]); // 1000 = 0x03e8
    let result = call(&table, "mod_pow", &[base, exp, modulus]).expect("mod_pow binary form");
    assert_eq!(
        hex(&term_bytes(&result)),
        "18",
        "mod_pow binary form 2^10 mod 1000 expected 24 (0x18)"
    );
}

// ---------------------------------------------------------------------------
// rand_uniform/2 and strong_rand_range/1 -- contract battery
//
// These are non-deterministic so we assert the distribution contract rather
// than byte-exact output. Probed against OTP 29.0.5 for error shape.
// ---------------------------------------------------------------------------

/// `crypto:strong_rand_range(N)` returns a non-negative integer in [0, N).
/// The result is always an integer (not a binary) when the input is an integer.
/// Contract probed against OTP 29.0.5.
#[test]
fn strong_rand_range_contract_matches_otp() {
    let table = BifTable::new();
    let srr = table
        .lookup("crypto", "strong_rand_range", 1)
        .expect("strong_rand_range/1 must be registered");

    // OTP: strong_rand_range(N) -> 0 <= X < N, for any pos_integer() N.
    for n in [1i64, 2, 10, 100, 1_000_000] {
        let result = table.dispatch(srr, &[Term::int(n)]).expect("dispatch ok");
        let v = match result {
            dreamvm_error::NativeOutcome::Return(t) => t,
            _ => panic!("expected Term"),
        };
        let x = match v.view() {
            ReprView::Int(i) => i,
            ReprView::BigInt(b) => {
                use num_traits::ToPrimitive;
                b.to_i64().unwrap()
            }
            other => panic!("expected integer, got {other:?}"),
        };
        assert!(
            x >= 0 && x < n,
            "strong_rand_range({n}) = {x}, expected [0,{n})"
        );
    }

    // Range=0 -> badarg (OTP: error(badarg, [Range])).
    let err = table
        .dispatch(srr, &[Term::int(0)])
        .expect_err("range 0 must fail");
    assert_eq!(
        error_reason(&err),
        "badarg",
        "strong_rand_range(0) must be error:badarg"
    );

    // Negative -> badarg.
    let err2 = table
        .dispatch(srr, &[Term::int(-1)])
        .expect_err("negative range must fail");
    assert_eq!(error_reason(&err2), "badarg");
}

/// `crypto:rand_uniform(Lo, Hi)` returns an integer in [Lo, Hi).
/// Raises error:badarg when Lo >= Hi. Probed against OTP 29.0.5.
#[test]
fn rand_uniform_contract_matches_otp() {
    let table = BifTable::new();
    let ru = table
        .lookup("crypto", "rand_uniform", 2)
        .expect("rand_uniform/2 must be registered");

    // OTP: rand_uniform(Lo, Hi) -> Lo <= X < Hi.
    for (lo, hi) in [(0i64, 1), (0, 100), (5, 15), (-10, 10)] {
        let result = table
            .dispatch(ru, &[Term::int(lo), Term::int(hi)])
            .expect("dispatch ok");
        let v = match result {
            dreamvm_error::NativeOutcome::Return(t) => t,
            _ => panic!("expected Term"),
        };
        let x = match v.view() {
            ReprView::Int(i) => i,
            ReprView::BigInt(b) => {
                use num_traits::ToPrimitive;
                b.to_i64().unwrap()
            }
            other => panic!("expected integer, got {other:?}"),
        };
        assert!(
            x >= lo && x < hi,
            "rand_uniform({lo},{hi}) = {x}, expected [{lo},{hi})"
        );
    }

    // Lo >= Hi -> badarg. OTP: rand_uniform_pos(From, To) when From >= To -> error(badarg).
    let err = table
        .dispatch(ru, &[Term::int(10), Term::int(5)])
        .expect_err("lo > hi must fail");
    assert_eq!(error_reason(&err), "badarg", "lo > hi must be error:badarg");

    let err2 = table
        .dispatch(ru, &[Term::int(7), Term::int(7)])
        .expect_err("lo == hi must fail");
    assert_eq!(
        error_reason(&err2),
        "badarg",
        "lo == hi must be error:badarg"
    );
}

/// OTP 29.0.5 treats small integers and bignums as the same integer domain.
/// These mixed bounds were probed live against the pinned runtime.
#[test]
fn rand_uniform_mixed_full_width_bounds_match_otp() {
    let table = BifTable::new();
    let hi: BigInt = BigInt::from(1u8) << 256usize;
    let positive = call(
        &table,
        "rand_uniform",
        &[Term::int(0), Term::bigint_or_int(hi.clone())],
    )
    .expect("mixed smallint/bignum range");
    let positive = match positive.view() {
        ReprView::Int(value) => BigInt::from(value),
        ReprView::BigInt(value) => value.clone(),
        other => panic!("expected integer, got {other:?}"),
    };
    assert!(positive >= BigInt::from(0));
    assert!(positive < hi);

    let lo: BigInt = -(BigInt::from(1u8) << 192usize);
    let negative = call(
        &table,
        "rand_uniform",
        &[Term::bigint_or_int(lo.clone()), Term::int(1)],
    )
    .expect("mixed bignum/smallint range");
    let negative = match negative.view() {
        ReprView::Int(value) => BigInt::from(value),
        ReprView::BigInt(value) => value.clone(),
        other => panic!("expected integer, got {other:?}"),
    };
    assert!(negative >= lo);
    assert!(negative < BigInt::from(1));
}

/// OTP 29.0.5 returns the absent-key sentinel unchanged.
#[test]
fn bytes_to_integer_preserves_undefined_like_otp() {
    let table = BifTable::new();
    let undefined = atom("undefined");
    assert_eq!(
        call(&table, "bytes_to_integer", std::slice::from_ref(&undefined))
            .expect("undefined is valid optional key material"),
        undefined
    );
}
