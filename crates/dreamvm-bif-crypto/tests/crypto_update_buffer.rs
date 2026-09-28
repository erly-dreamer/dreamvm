#![cfg(not(feature = "term-heap-kernel-migration"))]

//! `crypto_update/2` partial-block buffering for the block cipher modes.
//!
//! OpenSSL's `EVP_CipherUpdate` (which OTP's `ng_crypto_update` drives,
//! `lib/crypto/c_src/api_ng.c:409-497`) buffers a sub-block remainder on the
//! cipher context and prepends it to the next update, emitting only whole
//! blocks. So a caller that splits a cipher stream on non-block boundaries gets
//! the SAME bytes as a single `crypto_one_time` call over the concatenation.
//!
//! DREAM's block-mode states used to drop the cross-update partial block, so a
//! misaligned split diverged from OTP. These tests pin the fix: for every block
//! mode (AES-CBC/ECB, 3DES-CBC, and the legacy DES/Blowfish/RC2/SM4 CBC/ECB
//! families), both encrypt and decrypt, a chunked `crypto_init` + N x
//! `crypto_update` stream reproduces the one-shot bytes across sub-block,
//! aligned, multi-block-plus-tail, byte-at-a-time, and empty-first splits.
//!
//! The one-shot path is the OTP-differential anchor (KAT-pinned in
//! `cipher_oracle.rs` / `cipher_mode_kat.rs` / `legacy_ciphers.rs`), so
//! chunked == one-shot here transitively pins chunked == OTP. The buffering
//! semantics were also probed live against OTP 29.0.5 (chunked iolist byte-eq
//! one-shot for all these modes, both directions).

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn atom(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("valid atom"))
}

fn bin(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}

fn term_bytes(t: &Term) -> Vec<u8> {
    match t.view() {
        ReprView::Binary(v) => v.to_vec(),
        other => panic!("expected Binary, got {other:?}"),
    }
}

fn unwrap_term(r: Result<NativeOutcome, Exception>) -> Term {
    match r.expect("crypto BIF must succeed") {
        NativeOutcome::Return(t) => t,
        _ => unreachable!("crypto BIFs are synchronous"),
    }
}

fn call(table: &BifTable, name: &str, args: &[Term]) -> Term {
    let bif_ref = table
        .lookup("crypto", name, args.len() as u32)
        .unwrap_or_else(|| panic!("crypto:{name}/{} must be registered", args.len()));
    unwrap_term(table.dispatch(bif_ref, args))
}

/// One-shot reference: `crypto_one_time/{4,5}` over the whole input.
fn one_time(
    table: &BifTable,
    cipher: &str,
    key: &[u8],
    iv: Option<&[u8]>,
    data: &[u8],
    enc: bool,
) -> Vec<u8> {
    let flag = atom(if enc { "true" } else { "false" });
    let out = match iv {
        Some(iv) => call(
            table,
            "crypto_one_time",
            &[atom(cipher), bin(key), bin(iv), bin(data), flag],
        ),
        None => call(
            table,
            "crypto_one_time",
            &[atom(cipher), bin(key), bin(data), flag],
        ),
    };
    term_bytes(&out)
}

/// Chunked stream: `crypto_init` then one `crypto_update` per split, concat.
fn chunked(
    table: &BifTable,
    cipher: &str,
    key: &[u8],
    iv: Option<&[u8]>,
    data: &[u8],
    splits: &[usize],
    enc: bool,
) -> Vec<u8> {
    assert_eq!(
        splits.iter().sum::<usize>(),
        data.len(),
        "splits must cover data"
    );
    let flag = atom(if enc { "true" } else { "false" });
    let state = match iv {
        Some(iv) => call(
            table,
            "crypto_init",
            &[atom(cipher), bin(key), bin(iv), flag],
        ),
        None => call(table, "crypto_init", &[atom(cipher), bin(key), flag]),
    };
    let mut out = Vec::new();
    let mut off = 0;
    for &n in splits {
        let chunk = &data[off..off + n];
        let piece = call(table, "crypto_update", &[state.clone(), bin(chunk)]);
        out.extend_from_slice(&term_bytes(&piece));
        off += n;
    }
    out
}

/// 48-byte plaintext: a multiple of both the 16-byte (AES/SM4) and 8-byte
/// (DES/3DES/Blowfish/RC2) block sizes, so `crypto_one_time` emits all 48 bytes
/// for every block mode.
const PT48: &[u8] = b"The quick brown fox jumps over the lazy dog!!!!!";

/// Split patterns over the 48-byte input. The buffering property holds for ANY
/// split (block size independent), so one set exercises both 8- and 16-byte
/// blocks: sub-block-first, over-a-block-then-complete, aligned, tail-then-one,
/// and empty-first.
fn split_patterns() -> Vec<Vec<usize>> {
    vec![
        vec![48],                           // single call == one-shot
        vec![3, 13, 32],                    // sub-block, complete-to-32, two blocks
        vec![17, 15, 16],                   // over a block, complete, aligned
        vec![16, 16, 16],                   // fully aligned
        vec![47, 1],                        // multi-block + 1-byte tail, then flush
        vec![0, 48],                        // empty first update
        vec![1; 48],                        // byte-at-a-time
        vec![5, 5, 5, 5, 5, 5, 5, 5, 5, 3], // ragged
    ]
}

struct BlockCipher {
    name: &'static str,
    key: &'static [u8],
    iv: Option<&'static [u8]>,
}

const IV16: &[u8] = &[0xA5; 16];
const IV8: &[u8] = &[0x5A; 8];

fn block_ciphers() -> Vec<BlockCipher> {
    vec![
        // AES-CBC (all key sizes).
        BlockCipher {
            name: "aes_128_cbc",
            key: &[0x11; 16],
            iv: Some(IV16),
        },
        BlockCipher {
            name: "aes_192_cbc",
            key: &[0x22; 24],
            iv: Some(IV16),
        },
        BlockCipher {
            name: "aes_256_cbc",
            key: &[0x33; 32],
            iv: Some(IV16),
        },
        // AES-ECB (no IV).
        BlockCipher {
            name: "aes_128_ecb",
            key: &[0x44; 16],
            iv: None,
        },
        BlockCipher {
            name: "aes_256_ecb",
            key: &[0x55; 32],
            iv: None,
        },
        // 3DES-CBC (8-byte block).
        BlockCipher {
            name: "des_ede3_cbc",
            key: &[0x66; 24],
            iv: Some(IV8),
        },
        // Legacy block families.
        BlockCipher {
            name: "des_cbc",
            key: &[0x77; 8],
            iv: Some(IV8),
        },
        BlockCipher {
            name: "des_ecb",
            key: &[0x18; 8],
            iv: None,
        },
        BlockCipher {
            name: "blowfish_cbc",
            key: &[0x29; 16],
            iv: Some(IV8),
        },
        BlockCipher {
            name: "blowfish_ecb",
            key: &[0x3A; 16],
            iv: None,
        },
        BlockCipher {
            name: "rc2_cbc",
            key: &[0x4B; 8],
            iv: Some(IV8),
        },
        BlockCipher {
            name: "sm4_cbc",
            key: &[0x5C; 16],
            iv: Some(IV16),
        },
        BlockCipher {
            name: "sm4_ecb",
            key: &[0x6D; 16],
            iv: None,
        },
    ]
}

#[test]
fn chunked_encrypt_equals_one_shot_all_block_modes() {
    let table = BifTable::new();
    for c in block_ciphers() {
        let reference = one_time(&table, c.name, c.key, c.iv, PT48, true);
        assert_eq!(
            reference.len(),
            PT48.len(),
            "{}: one-shot must emit all bytes",
            c.name
        );
        for splits in split_patterns() {
            let got = chunked(&table, c.name, c.key, c.iv, PT48, &splits, true);
            assert_eq!(
                got, reference,
                "{}: chunked encrypt with splits {:?} must equal one-shot",
                c.name, splits
            );
        }
    }
}

#[test]
fn chunked_decrypt_equals_one_shot_all_block_modes() {
    let table = BifTable::new();
    for c in block_ciphers() {
        // Decrypt the one-shot ciphertext; chunked splits of the ciphertext must
        // reproduce the one-shot plaintext (and round-trip to PT48).
        let ct = one_time(&table, c.name, c.key, c.iv, PT48, true);
        let reference = one_time(&table, c.name, c.key, c.iv, &ct, false);
        assert_eq!(
            reference, PT48,
            "{}: decrypt round-trip must recover plaintext",
            c.name
        );
        for splits in split_patterns() {
            let got = chunked(&table, c.name, c.key, c.iv, &ct, &splits, false);
            assert_eq!(
                got, reference,
                "{}: chunked decrypt with splits {:?} must equal one-shot",
                c.name, splits
            );
        }
    }
}

#[test]
fn aligned_update_unchanged_and_sub_block_buffers() {
    // Guards the aligned fast path AND the sub-block buffering explicitly:
    // a 3-byte update emits nothing (buffered), a following 13-byte update emits
    // the completed 16-byte block, and the concatenation equals one-shot.
    let table = BifTable::new();
    let key = &[0x11; 16];
    let state = call(
        &table,
        "crypto_init",
        &[atom("aes_128_cbc"), bin(key), bin(IV16), atom("true")],
    );
    let o1 = call(&table, "crypto_update", &[state.clone(), bin(&PT48[0..3])]);
    assert!(
        term_bytes(&o1).is_empty(),
        "sub-block update must buffer, emit <<>>"
    );
    let o2 = call(&table, "crypto_update", &[state.clone(), bin(&PT48[3..16])]);
    assert_eq!(
        term_bytes(&o2).len(),
        16,
        "completing update must emit one block"
    );
    // Aligned 16-byte update after a flush emits exactly one block, no copy path.
    let o3 = call(
        &table,
        "crypto_update",
        &[state.clone(), bin(&PT48[16..32])],
    );
    assert_eq!(
        term_bytes(&o3).len(),
        16,
        "aligned update must emit one block"
    );

    let mut got = term_bytes(&o1);
    got.extend_from_slice(&term_bytes(&o2));
    got.extend_from_slice(&term_bytes(&o3));
    let reference = one_time(&table, "aes_128_cbc", key, Some(IV16), &PT48[0..32], true);
    assert_eq!(
        got, reference,
        "buffered stream must equal one-shot over 32 bytes"
    );
}

#[test]
fn crypto_final_discards_a_dangling_block_when_padding_is_omitted() {
    // A boolean flag does not set the padding option. OTP deliberately drops
    // the incomplete block in this default mode; explicit `{padding, none}`
    // instead raises during finalization.
    let table = BifTable::new();
    let key = &[0x11; 16];
    let state = call(
        &table,
        "crypto_init",
        &[atom("aes_128_cbc"), bin(key), bin(IV16), atom("true")],
    );
    let o1 = call(&table, "crypto_update", &[state.clone(), bin(b"abc")]);
    assert!(term_bytes(&o1).is_empty(), "sub-block update buffers");
    let fin = call(&table, "crypto_final", &[state]);
    assert!(
        term_bytes(&fin).is_empty(),
        "omitted padding discards the dangling residual"
    );
}

#[test]
fn stream_modes_unaffected_by_buffering() {
    // Stream modes (CTR/CFB/OFB/ChaCha20/RC4) carry a byte offset and must still
    // match one-shot across a misaligned split -- the buffering path must not
    // intercept them.
    let table = BifTable::new();
    let stream = [
        BlockCipher {
            name: "aes_128_ctr",
            key: &[0x11; 16],
            iv: Some(IV16),
        },
        BlockCipher {
            name: "aes_128_cfb8",
            key: &[0x22; 16],
            iv: Some(IV16),
        },
        BlockCipher {
            name: "aes_128_cfb128",
            key: &[0x33; 16],
            iv: Some(IV16),
        },
        BlockCipher {
            name: "aes_128_ofb",
            key: &[0x44; 16],
            iv: Some(IV16),
        },
        BlockCipher {
            name: "chacha20",
            key: &[0x55; 32],
            iv: Some(&[0x01; 16]),
        },
        BlockCipher {
            name: "rc4",
            key: &[0x66; 16],
            iv: None,
        },
    ];
    for c in stream {
        let reference = one_time(&table, c.name, c.key, c.iv, PT48, true);
        let got = chunked(&table, c.name, c.key, c.iv, PT48, &[3, 13, 32], true);
        assert_eq!(
            got, reference,
            "{}: stream-mode chunked must equal one-shot",
            c.name
        );
    }
}
