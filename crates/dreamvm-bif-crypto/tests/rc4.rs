#![cfg(not(feature = "term-heap-kernel-migration"))]

//! RC4 (ARC4) stream cipher differential parity vs OTP 29.0.5.
//!
//! RC4 is in OTP 29's `crypto:supports(ciphers)` and DREAM previously raised
//! `notsup`. It is a no-IV, key-only stream cipher driven by the /4 (no-IV)
//! `crypto_one_time` form and the streaming API. Implemented inline (KSA + PRGA)
//! -- no crate dependency. Every vector is captured from the `mise.toml`-pinned
//! OTP 29.0.5; byte-exact matching is required.
//!
//! ```erlang
//! crypto:crypto_one_time(rc4, <<"Secret">>, <<"Attack at dawn">>, true).
//! ```
//!
//! Encryption and decryption are the same XOR, so the encrypt flag is
//! irrelevant. The 300-byte vector exercises the keystream past position 256
//! (the S-box wrap), and the split-streaming test proves the S-box + (i, j)
//! carry across `crypto_update/2` calls.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprOwned, Term};
use erly_symbols::Atom;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn atom_term(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("valid atom"))
}

fn binary_bytes(t: Term) -> Vec<u8> {
    match t.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("expected Binary, got {other:?}"),
    }
}

/// `crypto:crypto_one_time(rc4, Key, Data, true)` -> ciphertext bytes.
fn one_time(tbl: &BifTable, key: &[u8], data: &[u8]) -> Vec<u8> {
    let bif = tbl
        .lookup("crypto", "crypto_one_time", 4)
        .expect("crypto_one_time/4 registered");
    match tbl.dispatch(
        bif,
        &[
            atom_term("rc4"),
            Term::binary(key.to_vec()),
            Term::binary(data.to_vec()),
            atom_term("true"),
        ],
    ) {
        Ok(NativeOutcome::Return(t)) => binary_bytes(t),
        other => panic!("crypto_one_time(rc4): {other:?}"),
    }
}

#[test]
fn rc4_known_answer_vectors_match_otp() {
    let tbl = BifTable::new();
    // (key, plaintext, OTP ciphertext hex)
    let vectors: &[(&[u8], &[u8], &str)] = &[
        (b"Key", b"Plaintext", "BBF316E8D940AF0AD3"),
        (b"Wiki", b"pedia", "1021BF0420"),
        (b"Secret", b"Attack at dawn", "45A01F645FC35B383552544B9BF5"),
    ];
    for (key, pt, ct_hex) in vectors {
        let ct = one_time(&tbl, key, pt);
        assert_eq!(
            ct,
            unhex(ct_hex),
            "RC4({key:?}, {pt:?}) must match OTP 29.0.5"
        );
        // RC4 is symmetric: decrypting the ciphertext with the same key recovers
        // the plaintext (fresh state each call).
        let round = one_time(&tbl, key, &ct);
        assert_eq!(&round, pt, "RC4 must round-trip (symmetric XOR)");
    }
}

#[test]
fn rc4_keystream_past_256_bytes_matches_otp() {
    // A 300-byte all-zero message reveals 300 raw keystream bytes, exercising the
    // PRGA past the 256-byte S-box wrap. OTP 29.0.5 vector.
    let tbl = BifTable::new();
    let ct = one_time(&tbl, b"LongKeyMaterial123", &[0u8; 300]);
    const V4: &str = "103593F30306464BD0B584694BC37E26A763FFA2BD906D7AE3E62E22D0F5CD07\
5DE6E08BA0DC21C986F2E6ECF349E987C0D54E076D129B30FDED580943E7ED35B238B8CF6265A4FE59FD2BFE812522D3\
0757113FFFE67472783966B61F8DFE1BD2B868A979BC2D847A6D0A5338F4E0B14953DFB1684E827828479686D0A9216C\
084A29872CE6D9467A4AD29B5A1EF7E31640DB4DC158F06C91EF2ABFBC726990BD8A4135CA9DE609353D08966968CAF6\
A5D162AE9CB054930006E7668CBD58C5226BBE12F7B8B6DF25A7594F6243E2C6327D4914DF3A1CA1EE2B6D775C3FE14F\
D8B516B9A281FF6FC89BE60F9CA73F587B6F17E64CF66A4D09D0E5735DAEF1AF3F02C5BB6A4D0C598400884009C2E43B\
1E0C300DCE40E3C2AAFABDDAB2FBA1F09699A86F02037851F748B949";
    assert_eq!(ct, unhex(V4), "RC4 keystream past 256 bytes must match OTP");
}

#[test]
fn rc4_streaming_split_equals_one_shot() {
    // The streaming S-box + (i, j) must carry across crypto_update/2 calls:
    // crypto_update(S, "Attack ") ++ crypto_update(S, "at dawn") == one-shot.
    let tbl = BifTable::new();
    let init = tbl
        .lookup("crypto", "crypto_init", 3)
        .expect("crypto_init/3 registered");
    let state = match tbl.dispatch(
        init,
        &[
            atom_term("rc4"),
            Term::binary(b"Secret".to_vec()),
            atom_term("true"),
        ],
    ) {
        Ok(NativeOutcome::Return(t)) => t,
        other => panic!("crypto_init(rc4): {other:?}"),
    };
    let update = tbl
        .lookup("crypto", "crypto_update", 2)
        .expect("crypto_update/2 registered");
    let mut out = Vec::new();
    for chunk in [&b"Attack "[..], &b"at dawn"[..]] {
        match tbl.dispatch(update, &[state.clone(), Term::binary(chunk.to_vec())]) {
            Ok(NativeOutcome::Return(t)) => out.extend(binary_bytes(t)),
            other => panic!("crypto_update(rc4): {other:?}"),
        }
    }
    assert_eq!(
        out,
        unhex("45A01F645FC35B383552544B9BF5"),
        "split streaming RC4 must equal the one-shot ciphertext"
    );
}

#[test]
fn rc4_empty_key_is_badarg() {
    // Documented micro-divergence: OTP/OpenSSL "accept" an empty RC4 key via an
    // out-of-bounds read (UB) in the key schedule; DREAM rejects it with badarg
    // rather than fabricate keystream. No real caller uses an empty RC4 key.
    let tbl = BifTable::new();
    let bif = tbl
        .lookup("crypto", "crypto_one_time", 4)
        .expect("crypto_one_time/4 registered");
    let r = tbl.dispatch(
        bif,
        &[
            atom_term("rc4"),
            Term::binary(Vec::new()),
            Term::binary(b"x".to_vec()),
            atom_term("true"),
        ],
    );
    match r {
        Err(e) => match e.value.into_repr_owned() {
            ReprOwned::Atom(a) => assert_eq!(a.atom().as_str(), "badarg"),
            other => panic!("expected badarg atom, got {other:?}"),
        },
        other => panic!("expected badarg, got {other:?}"),
    }
}
