//! Differential oracle test for `dreamvm-bif-crypto`.
//!
//! Loads the committed oracle TOML from `tests/oracles/crypto_oracle.toml`,
//! iterates each entry, calls the BIF directly via the `BifTable`, and
//! asserts DREAM's output matches the OTP-verified expected bytes.
//!
//! # Design
//!
//! This test calls BIFs directly -- not through the full VM pipeline --
//! because `dreamvm-bif-crypto` sits at layer 6. The oracle answers
//! per-BIF behavioural questions that do not require the interpreter.
//!
//! # Entry types
//!
//! - `function = "hash"`: `crypto:hash/2`. Fields: `algo`, `input_hex`.
//! - `function = "hash_xof"`: `crypto:hash_xof/3`. Fields: `algo`, `input_hex`, `output_bits`.
//! - `function = "mac"`: `crypto:mac/4`. Fields: `mac_type`, `algo`, `key_hex`, `input_hex`.
//!
//! # OTP verification provenance
//!
//! All vectors verified against OTP 29.0.1 (the `mise.toml`-pinned version and
//! the oracle TOML provenance block). See the oracle TOML for per-entry
//! citations.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprOwned, ReprView, Term};

// ---------------------------------------------------------------------------
// Oracle file types
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct CryptoOracleFile {
    provenance: Provenance,
    entries: Vec<CryptoEntry>,
}

#[derive(Debug, serde::Deserialize)]
struct Provenance {
    otp_version: String,
    #[allow(dead_code)]
    generated_at: String,
    #[allow(dead_code)]
    xtask_command: String,
}

#[derive(Debug, serde::Deserialize)]
struct CryptoEntry {
    name: String,
    function: String,
    /// Algorithm atom string (for hash/hash_xof/mac entries).
    #[serde(default)]
    algo: String,
    /// Hex-encoded input bytes (empty string = zero-length input).
    #[serde(default)]
    input_hex: String,
    /// Output length in bits (for hash_xof entries).
    #[serde(default)]
    output_bits: u64,
    /// MAC type atom (for mac entries, e.g. "hmac").
    #[serde(default)]
    mac_type: String,
    /// Hex-encoded key bytes (for mac entries).
    #[serde(default)]
    key_hex: String,
    /// Hex-encoded expected output (present for success cases).
    expected_hex: Option<String>,
    /// Expected exception in "class:reason" form (e.g. "error:notsup").
    expected_exception: Option<String>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Decode a hex string to bytes. Empty string -> empty vec.
/// Convert a `Result<NativeOutcome, Exception>` to `Result<Term, Exception>`.
///
/// crypto BIFs are synchronous-only; `NativeOutcome::Trap` is unreachable here.
fn unwrap_bif_return(
    r: Result<NativeOutcome, dreamvm_error::Exception>,
) -> Result<Term, dreamvm_error::Exception> {
    r.map(|br| match br {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(_) => unreachable!("Except is surfaced via the outer Err"),
        NativeOutcome::Trap(_) => unreachable!(
            "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
        ),
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    })
}

fn from_hex(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "hex string must have even length: {s:?}"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex digit"))
        .collect()
}

/// Hex-encode bytes (for error messages).
fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Build an atom Term from a string.
fn atom_term(s: &str) -> Term {
    use erly_symbols::Atom;
    let a: Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

// ---------------------------------------------------------------------------
// Oracle: crypto:hash/2
// ---------------------------------------------------------------------------

/// Assert every `function = "hash"` entry passes against DREAM's BIF.
#[test]
fn crypto_oracle_hash_passes() {
    let oracle = load_oracle();
    let bif_table = BifTable::new();
    let mut count = 0usize;

    for entry in oracle.entries.iter().filter(|e| e.function == "hash") {
        count += 1;

        let algo_term = atom_term(&entry.algo);
        let input_bytes = from_hex(&entry.input_hex);
        let input_term = Term::binary(input_bytes);

        let bif_ref = bif_table
            .lookup("crypto", "hash", 2)
            .expect("crypto:hash/2 must be in BifTable");

        let result = bif_table.dispatch(bif_ref, &[algo_term, input_term]);

        check_result(&result, entry, "crypto:hash");
    }

    eprintln!(
        "crypto_oracle_hash_passes: {count} hash entries dispatched \
         via BifTable against OTP {}",
        oracle.provenance.otp_version
    );
}

// ---------------------------------------------------------------------------
// Oracle: crypto:hash_xof/3
// ---------------------------------------------------------------------------

/// Assert every `function = "hash_xof"` entry passes against DREAM's BIF.
#[test]
fn crypto_oracle_hash_xof_passes() {
    let oracle = load_oracle();
    let bif_table = BifTable::new();
    let mut count = 0usize;

    for entry in oracle.entries.iter().filter(|e| e.function == "hash_xof") {
        count += 1;

        let algo_term = atom_term(&entry.algo);
        let input_bytes = from_hex(&entry.input_hex);
        let input_term = Term::binary(input_bytes);
        let length_term = Term::int(entry.output_bits as i64);

        let bif_ref = bif_table
            .lookup("crypto", "hash_xof", 3)
            .expect("crypto:hash_xof/3 must be in BifTable");

        let result = bif_table.dispatch(bif_ref, &[algo_term, input_term, length_term]);

        check_result(&result, entry, "crypto:hash_xof");
    }

    eprintln!(
        "crypto_oracle_hash_xof_passes: {count} hash_xof entries dispatched \
         via BifTable against OTP {}",
        oracle.provenance.otp_version
    );
}

// ---------------------------------------------------------------------------
// Oracle: crypto:mac/4
// ---------------------------------------------------------------------------

/// Assert every `function = "mac"` entry passes against DREAM's BIF.
#[test]
fn crypto_oracle_mac_passes() {
    let oracle = load_oracle();
    let bif_table = BifTable::new();
    let mut count = 0usize;

    for entry in oracle.entries.iter().filter(|e| e.function == "mac") {
        count += 1;

        let mac_type_term = atom_term(&entry.mac_type);
        let algo_term = atom_term(&entry.algo);
        let key_bytes = from_hex(&entry.key_hex);
        let key_term = Term::binary(key_bytes);
        let input_bytes = from_hex(&entry.input_hex);
        let data_term = Term::binary(input_bytes);

        let bif_ref = bif_table
            .lookup("crypto", "mac", 4)
            .expect("crypto:mac/4 must be in BifTable");

        let result = bif_table.dispatch(bif_ref, &[mac_type_term, algo_term, key_term, data_term]);

        check_result(&result, entry, "crypto:mac");
    }

    eprintln!(
        "crypto_oracle_mac_passes: {count} mac entries dispatched \
         via BifTable against OTP {}",
        oracle.provenance.otp_version
    );
}

// ---------------------------------------------------------------------------
// Oracle file loads cleanly
// ---------------------------------------------------------------------------

#[test]
fn crypto_oracle_file_loads_cleanly() {
    let oracle = load_oracle();
    assert!(
        !oracle.entries.is_empty(),
        "oracle must contain at least one entry"
    );
    assert_eq!(oracle.provenance.otp_version, "29.0.1");
    eprintln!(
        "crypto_oracle_file_loads_cleanly: {} entries, OTP {}",
        oracle.entries.len(),
        oracle.provenance.otp_version
    );
}

// ---------------------------------------------------------------------------
// strong_rand_bytes: length-only oracle
// ---------------------------------------------------------------------------

/// `crypto:strong_rand_bytes(N)` returns a Binary of exactly N bytes.
#[test]
fn strong_rand_bytes_returns_correct_length() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "strong_rand_bytes", 1)
        .expect("crypto:strong_rand_bytes/1 must be in BifTable");

    for n in [0usize, 1, 16, 32, 64, 128] {
        let arg = Term::int(n as i64);
        let result = unwrap_bif_return(bif_table.dispatch(bif_ref, &[arg]))
            .unwrap_or_else(|e| panic!("strong_rand_bytes({n}) raised exception: {:?}", e.value));

        match result.into_repr_owned() {
            ReprOwned::Binary(b) => {
                assert_eq!(
                    b.len(),
                    n,
                    "strong_rand_bytes({n}) must return {n} bytes, got {}",
                    b.len()
                );
            }
            other => panic!("strong_rand_bytes({n}): expected Binary, got {other:?}"),
        }
    }
    eprintln!("strong_rand_bytes_returns_correct_length: 6 length checks passed");
}

/// `crypto:strong_rand_bytes(-1)` raises `error:badarg`.
#[test]
fn strong_rand_bytes_negative_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "strong_rand_bytes", 1)
        .expect("crypto:strong_rand_bytes/1 must be in BifTable");

    let arg = Term::int(-1);
    let result = bif_table.dispatch(bif_ref, &[arg]);
    assert!(
        result.is_err(),
        "strong_rand_bytes(-1) must raise an exception"
    );
}

/// `crypto:strong_rand_bytes(not_an_int)` raises `error:badarg`.
#[test]
fn strong_rand_bytes_non_integer_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "strong_rand_bytes", 1)
        .expect("crypto:strong_rand_bytes/1 must be in BifTable");

    let arg = atom_term("hello");
    let result = bif_table.dispatch(bif_ref, &[arg]);
    assert!(
        result.is_err(),
        "strong_rand_bytes(hello) must raise an exception"
    );
}

// ---------------------------------------------------------------------------
// hash/2 error cases (direct BIF calls, no oracle file)
// ---------------------------------------------------------------------------

/// `crypto:hash(blake3, <<>>)` raises an exception (unknown algorithm).
///
/// OTP 29.0.1: raises `error:{badarg,...}` for unrecognised hash atoms.
/// The exact reason atom is `badarg`; see `error_class_parity.rs` for the
/// OTP-specific assertion.
#[test]
fn hash_unsupported_algo_raises_error() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "hash", 2)
        .expect("crypto:hash/2 must be in BifTable");

    // blake3 is not in OTP or DREAM -- use it as the "unknown algo" sentinel.
    let algo = atom_term("blake3");
    let data = Term::binary(Vec::new());
    let result = bif_table.dispatch(bif_ref, &[algo, data]);
    assert!(result.is_err(), "hash(blake3, _) must raise an exception");
}

/// `crypto:hash(sha256, not_a_binary)` raises `error:badarg`.
#[test]
fn hash_non_binary_data_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "hash", 2)
        .expect("crypto:hash/2 must be in BifTable");

    let algo = atom_term("sha256");
    let data = Term::int(42);
    let result = bif_table.dispatch(bif_ref, &[algo, data]);
    assert!(result.is_err(), "hash(sha256, 42) must raise an exception");
}

/// `crypto:hash(blake2b, <<"abc">>)` returns the expected BLAKE2b-512 digest.
/// Replaces the old "deferred" test: blake2b landed in v0.6.
#[test]
fn hash_blake2b_returns_correct_digest() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "hash", 2)
        .expect("crypto:hash/2 must be in BifTable");

    let algo = atom_term("blake2b");
    let data = Term::binary(b"abc".to_vec());
    let result = bif_table.dispatch(bif_ref, &[algo, data]);
    let term = unwrap_bif_return(result).expect("hash(blake2b, abc) must succeed");
    let ReprOwned::Binary(bytes) = term.into_repr_owned() else {
        panic!("expected binary result");
    };
    assert_eq!(bytes.len(), 64, "blake2b output is 64 bytes");
    // First 4 bytes of BLAKE2b-512("abc"): ba 80 a5 3f
    assert_eq!(&bytes[..4], &[0xba, 0x80, 0xa5, 0x3f]);
}

/// `crypto:hash(shake128, <<"abc">>)` and `crypto:hash(shake256, <<"abc">>)`
/// succeed in OTP 29.0.1 and return default-length digests.
///
/// ## OTP 29.0.1 parity
///
/// Probed live against OTP 29.0.1 (mise-pinned):
///   `crypto:hash(shake128, <<"abc">>) -> <<88,129,...>>` (16 bytes)
///   `crypto:hash(shake256, <<"abc">>) -> <<72,51,...>>` (32 bytes)
///
/// This corrects the previous assumption that shake atoms raise `notsup` from
/// `hash/2`. OTP 29.0.1 accepts them and routes to the XOF with the canonical
/// output size (128 bits for shake128, 256 bits for shake256). Full KAT vectors
/// are in `tests/shake_in_hash2_kat.rs`.
#[test]
fn hash_shake_via_hash2_returns_default_length_digest() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "hash", 2)
        .expect("crypto:hash/2 must be in BifTable");

    // shake128: default 16 bytes (128 bits).
    let result = unwrap_bif_return(bif_table.dispatch(
        bif_ref,
        &[atom_term("shake128"), Term::binary(b"abc".to_vec())],
    ))
    .expect("hash(shake128, abc) must succeed (OTP 29.0.1 parity)");
    match result.view() {
        ReprView::Binary(b) => assert_eq!(
            b.len(),
            16,
            "shake128 via hash/2 must return 16 bytes (128-bit default)"
        ),
        other => panic!("expected Binary, got {other:?}"),
    }

    // shake256: default 32 bytes (256 bits).
    let result = unwrap_bif_return(bif_table.dispatch(
        bif_ref,
        &[atom_term("shake256"), Term::binary(b"abc".to_vec())],
    ))
    .expect("hash(shake256, abc) must succeed (OTP 29.0.1 parity)");
    match result.view() {
        ReprView::Binary(b) => assert_eq!(
            b.len(),
            32,
            "shake256 via hash/2 must return 32 bytes (256-bit default)"
        ),
        other => panic!("expected Binary, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// hash_xof error cases
// ---------------------------------------------------------------------------

/// `crypto:hash_xof(sha256, <<>>, 256)` raises an exception (sha256 is
/// a fixed-length algorithm; `hash_xof/3` in DREAM rejects non-XOF atoms).
///
/// Note: OTP 29.0.1 technically uses EVP_DigestFinalXOF for fixed algos and
/// may succeed when the output size matches the digest size exactly (undefined
/// behaviour). DREAM raises `badarg` for non-XOF atoms, which is the safer
/// and more informative response. OTP raises `badarg` for completely unknown
/// atoms (e.g. `blake3`); fixed-length-known atoms have OTP-undefined behaviour
/// in the XOF path. DREAM consistently raises `badarg` for all non-XOF atoms.
#[test]
fn hash_xof_with_fixed_algo_raises_error() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "hash_xof", 3)
        .expect("crypto:hash_xof/3 must be in BifTable");

    let algo = atom_term("sha256");
    let data = Term::binary(b"abc".to_vec());
    let len = Term::int(256);
    let result = bif_table.dispatch(bif_ref, &[algo, data, len]);
    assert!(
        result.is_err(),
        "hash_xof(sha256, _, 256) must raise an exception for non-XOF algorithm"
    );
}

// ---------------------------------------------------------------------------
// mac/4 error cases
// ---------------------------------------------------------------------------

/// `crypto:mac(cmac, sha256, Key, Data)` raises an exception (sha256 is not a
/// valid CMAC cipher sub-type; CMAC requires an AES cipher atom).
///
/// OTP 29.0.1: `error:{badarg,{"mac.c",331},"Unknown cipher"}` (probed live).
/// The test only checks `is_err()`; the exact reason atom is in `error_class_parity.rs`.
#[test]
fn mac_cmac_sha256_subtype_raises_error() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "mac", 4)
        .expect("crypto:mac/4 must be in BifTable");

    let mac_type = atom_term("cmac");
    let algo = atom_term("sha256");
    let key = Term::binary(b"key".to_vec());
    let data = Term::binary(b"data".to_vec());
    let result = bif_table.dispatch(bif_ref, &[mac_type, algo, key, data]);
    assert!(result.is_err(), "mac(cmac, ...) must raise an exception");
}

/// `crypto:mac(hmac, shake128, Key, Data)` raises an exception (SHAKE is
/// not a valid HMAC hash type).
///
/// OTP 29.0.1: raises `error:{error,{"mac.c",405},"Couldn't get mac"}` (unusual
/// OTP error shape -- an OpenSSL error propagated through). DREAM raises
/// `error:badarg`; the key invariant is that `notsup` is NOT the correct class.
/// See `error_class_parity.rs` for the OTP-specific assertion.
#[test]
fn mac_hmac_shake_raises_error() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "mac", 4)
        .expect("crypto:mac/4 must be in BifTable");

    let mac_type = atom_term("hmac");
    let algo = atom_term("shake128");
    let key = Term::binary(b"key".to_vec());
    let data = Term::binary(b"data".to_vec());
    let result = bif_table.dispatch(bif_ref, &[mac_type, algo, key, data]);
    assert!(
        result.is_err(),
        "mac(hmac, shake128, ...) must raise an exception"
    );
}

// ---------------------------------------------------------------------------
// streaming hash: hash_init / hash_update / hash_final
// ---------------------------------------------------------------------------

/// Streaming hash equals one-shot hash for SHA-256.
#[test]
fn streaming_hash_sha256_equals_oneshot() {
    let bif_table = BifTable::new();
    let init_ref = bif_table
        .lookup("crypto", "hash_init", 1)
        .expect("crypto:hash_init/1 must be in BifTable");
    let update_ref = bif_table
        .lookup("crypto", "hash_update", 2)
        .expect("crypto:hash_update/2 must be in BifTable");
    let final_ref = bif_table
        .lookup("crypto", "hash_final", 1)
        .expect("crypto:hash_final/1 must be in BifTable");
    let hash_ref = bif_table
        .lookup("crypto", "hash", 2)
        .expect("crypto:hash/2 must be in BifTable");

    let algo = atom_term("sha256");

    // One-shot hash of "hello world".
    let oneshot = unwrap_bif_return(bif_table.dispatch(
        hash_ref,
        &[algo.clone(), Term::binary(b"hello world".to_vec())],
    ))
    .expect("hash(sha256, 'hello world') must succeed");

    // Streaming: init -> update("hello ") -> update("world") -> final.
    let state0 = unwrap_bif_return(bif_table.dispatch(init_ref, std::slice::from_ref(&algo)))
        .expect("hash_init(sha256) must succeed");
    let state1 = unwrap_bif_return(
        bif_table.dispatch(update_ref, &[state0, Term::binary(b"hello ".to_vec())]),
    )
    .expect("hash_update must succeed");
    let state2 = unwrap_bif_return(
        bif_table.dispatch(update_ref, &[state1, Term::binary(b"world".to_vec())]),
    )
    .expect("hash_update must succeed");
    let streaming = unwrap_bif_return(bif_table.dispatch(final_ref, &[state2]))
        .expect("hash_final must succeed");

    match (oneshot.view(), streaming.view()) {
        (ReprView::Binary(a), ReprView::Binary(b)) => {
            assert_eq!(a, b, "streaming SHA-256 must equal one-shot SHA-256");
        }
        _ => panic!("expected Binary from both hash paths"),
    }
    eprintln!("streaming_hash_sha256_equals_oneshot: passed");
}

/// Streaming hash copy-on-update: branching from the same state produces
/// independent results.
#[test]
fn streaming_hash_copy_on_update() {
    let bif_table = BifTable::new();
    let init_ref = bif_table.lookup("crypto", "hash_init", 1).unwrap();
    let update_ref = bif_table.lookup("crypto", "hash_update", 2).unwrap();
    let final_ref = bif_table.lookup("crypto", "hash_final", 1).unwrap();
    let hash_ref = bif_table.lookup("crypto", "hash", 2).unwrap();

    let algo = atom_term("sha256");
    let state0 = unwrap_bif_return(bif_table.dispatch(init_ref, std::slice::from_ref(&algo)))
        .expect("hash_init");

    // Branch from state0: append "a" vs "b".
    let state_a = unwrap_bif_return(
        bif_table.dispatch(update_ref, &[state0.clone(), Term::binary(b"a".to_vec())]),
    )
    .expect("update a");
    let state_b = unwrap_bif_return(
        bif_table.dispatch(update_ref, &[state0.clone(), Term::binary(b"b".to_vec())]),
    )
    .expect("update b");

    let digest_a = unwrap_bif_return(bif_table.dispatch(final_ref, &[state_a])).expect("final a");
    let digest_b = unwrap_bif_return(bif_table.dispatch(final_ref, &[state_b])).expect("final b");

    // Also check against one-shot.
    let oneshot_a = unwrap_bif_return(
        bif_table.dispatch(hash_ref, &[algo.clone(), Term::binary(b"a".to_vec())]),
    )
    .expect("oneshot a");
    let oneshot_b = unwrap_bif_return(
        bif_table.dispatch(hash_ref, &[algo.clone(), Term::binary(b"b".to_vec())]),
    )
    .expect("oneshot b");

    match (digest_a.view(), oneshot_a.view()) {
        (ReprView::Binary(a), ReprView::Binary(b)) => assert_eq!(a, b, "stream(a) != oneshot(a)"),
        _ => panic!("expected Binary"),
    }
    match (digest_b.view(), oneshot_b.view()) {
        (ReprView::Binary(a), ReprView::Binary(b)) => assert_eq!(a, b, "stream(b) != oneshot(b)"),
        _ => panic!("expected Binary"),
    }

    // The two digests must differ.
    match (digest_a.view(), digest_b.view()) {
        (ReprView::Binary(a), ReprView::Binary(b)) => {
            assert_ne!(a, b, "hash('a') must differ from hash('b')");
        }
        _ => panic!("expected Binary"),
    }

    eprintln!("streaming_hash_copy_on_update: passed");
}

/// `crypto:hash_init(unknown_atom)` raises `error:badarg` (OTP 29.0.1 parity).
///
/// OTP: `error:{badarg,{"hash.c",175},"Bad digest type"}` (probed live).
/// See `error_class_parity.rs` for the full assertion on the reason atom.
#[test]
fn hash_init_unknown_algo_raises_error() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash_init", 1).unwrap();
    let result = bif_table.dispatch(bif_ref, &[atom_term("blake3")]);
    assert!(result.is_err(), "hash_init(blake3) must raise an exception");
}

/// `crypto:hash_update(not_a_resource, <<>>)` raises `error:badarg`.
#[test]
fn hash_update_non_resource_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash_update", 2).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[atom_term("not_a_resource"), Term::binary(Vec::new())],
    );
    assert!(
        result.is_err(),
        "hash_update with non-resource must raise badarg"
    );
}

// ---------------------------------------------------------------------------
// iodata() acceptance: hash/2, mac/4, hash_update/2 accept iolists
//
// OTP normalises iodata() via iolist_to_binary/1 before the NIF
// (crypto.erl:1068/1090/1130/1231). DREAM must flatten the same grammar.
// ---------------------------------------------------------------------------

/// `crypto:hash(sha256, [<<"a">>, "bc"])` equals `crypto:hash(sha256, <<"abc">>)`.
///
/// "bc" is the Erlang string `[$b, $c]` -- a list of byte integers. The full
/// argument is a nested iolist mixing a binary chunk and a byte-list chunk.
#[test]
fn hash_accepts_iolist() {
    let bif_table = BifTable::new();
    let hash_ref = bif_table.lookup("crypto", "hash", 2).unwrap();
    let algo = atom_term("sha256");

    // iolist: [<<"a">>, [$b, $c]] -- binary chunk then a byte list.
    let byte_list = cons(
        Term::int(b'b' as i64),
        cons(Term::int(b'c' as i64), Term::nil()),
    );
    let iolist = cons(Term::binary(b"a".to_vec()), cons(byte_list, Term::nil()));

    let from_iolist = unwrap_bif_return(bif_table.dispatch(hash_ref, &[algo.clone(), iolist]))
        .expect("hash(sha256, iolist) must succeed");
    let from_binary =
        unwrap_bif_return(bif_table.dispatch(hash_ref, &[algo, Term::binary(b"abc".to_vec())]))
            .expect("hash(sha256, <<\"abc\">>) must succeed");

    match (from_iolist.view(), from_binary.view()) {
        (ReprView::Binary(a), ReprView::Binary(b)) => {
            assert_eq!(a, b, "hash of iolist must equal hash of flattened binary")
        }
        _ => panic!("expected Binary from both"),
    }
}

/// `crypto:hash(sha256, [])` equals `crypto:hash(sha256, <<>>)` (empty iolist).
#[test]
fn hash_accepts_empty_iolist() {
    let bif_table = BifTable::new();
    let hash_ref = bif_table.lookup("crypto", "hash", 2).unwrap();
    let algo = atom_term("sha256");

    let from_nil = bif_table
        .dispatch(hash_ref, &[algo.clone(), Term::nil()])
        .expect("hash(sha256, []) must succeed");
    let from_empty = bif_table
        .dispatch(hash_ref, &[algo, Term::binary(Vec::new())])
        .expect("hash(sha256, <<>>) must succeed");

    assert_eq!(from_nil, from_empty, "hash of [] must equal hash of <<>>");
}

/// `crypto:hash(sha256, [256])` raises `error:badarg` -- 256 is not a byte.
#[test]
fn hash_iolist_out_of_range_byte_raises_badarg() {
    let bif_table = BifTable::new();
    let hash_ref = bif_table.lookup("crypto", "hash", 2).unwrap();
    let bad = cons(Term::int(256), Term::nil());
    let result = bif_table.dispatch(hash_ref, &[atom_term("sha256"), bad]);
    assert!(result.is_err(), "hash(sha256, [256]) must raise badarg");
}

/// `crypto:mac(hmac, sha256, [<<"te">>, "stkey"], [<<"hello ">>, "world"])`
/// equals the flattened-binary MAC.
#[test]
fn mac_accepts_iolist_key_and_data() {
    let bif_table = BifTable::new();
    let mac_ref = bif_table.lookup("crypto", "mac", 4).unwrap();

    let key_iolist = cons(
        Term::binary(b"te".to_vec()),
        cons(string_list("stkey"), Term::nil()),
    );
    let data_iolist = cons(
        Term::binary(b"hello ".to_vec()),
        cons(string_list("world"), Term::nil()),
    );

    let from_iolist = bif_table
        .dispatch(
            mac_ref,
            &[
                atom_term("hmac"),
                atom_term("sha256"),
                key_iolist,
                data_iolist,
            ],
        )
        .expect("mac with iolist key/data must succeed");
    let from_binary = bif_table
        .dispatch(
            mac_ref,
            &[
                atom_term("hmac"),
                atom_term("sha256"),
                Term::binary(b"testkey".to_vec()),
                Term::binary(b"hello world".to_vec()),
            ],
        )
        .expect("mac with binary key/data must succeed");

    assert_eq!(
        from_iolist, from_binary,
        "mac of iolist key/data must equal mac of flattened binaries"
    );
}

/// Streaming `hash_update/2` accepts an iolist chunk.
#[test]
fn hash_update_accepts_iolist() {
    let bif_table = BifTable::new();
    let init_ref = bif_table.lookup("crypto", "hash_init", 1).unwrap();
    let update_ref = bif_table.lookup("crypto", "hash_update", 2).unwrap();
    let final_ref = bif_table.lookup("crypto", "hash_final", 1).unwrap();
    let hash_ref = bif_table.lookup("crypto", "hash", 2).unwrap();
    let algo = atom_term("sha256");

    let state0 = unwrap_bif_return(bif_table.dispatch(init_ref, std::slice::from_ref(&algo)))
        .expect("hash_init");
    // Feed [<<"ab">>, "c"] as a single iolist chunk.
    let chunk = cons(
        Term::binary(b"ab".to_vec()),
        cons(string_list("c"), Term::nil()),
    );
    let state1 = unwrap_bif_return(bif_table.dispatch(update_ref, &[state0, chunk]))
        .expect("hash_update with iolist must succeed");
    let streamed = unwrap_bif_return(bif_table.dispatch(final_ref, &[state1])).expect("hash_final");
    let oneshot =
        unwrap_bif_return(bif_table.dispatch(hash_ref, &[algo, Term::binary(b"abc".to_vec())]))
            .expect("hash oneshot");

    assert_eq!(
        streamed, oneshot,
        "streaming hash of iolist chunk must equal one-shot hash"
    );
}

// ---------------------------------------------------------------------------
// hash_xof/3 error paths (F-0004)
// ---------------------------------------------------------------------------

/// `crypto:hash_xof(shake128, not_a_binary, 256)` raises `error:badarg`.
#[test]
fn hash_xof_non_binary_data_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash_xof", 3).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("shake128"),
            atom_term("not_a_binary"),
            Term::int(256),
        ],
    );
    assert_eq!(error_reason(&result), "badarg");
}

/// `crypto:hash_xof(shake128, <<"abc">>, not_an_int)` raises `error:badarg`.
#[test]
fn hash_xof_non_integer_length_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash_xof", 3).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("shake128"),
            Term::binary(b"abc".to_vec()),
            atom_term("oops"),
        ],
    );
    assert_eq!(error_reason(&result), "badarg");
}

/// `crypto:hash_xof(shake128, <<"abc">>, -8)` raises `error:badarg`.
#[test]
fn hash_xof_negative_length_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash_xof", 3).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("shake128"),
            Term::binary(b"abc".to_vec()),
            Term::int(-8),
        ],
    );
    assert_eq!(error_reason(&result), "badarg");
}

/// `crypto:hash_xof(not_an_atom, <<"abc">>, 256)` raises `error:badarg`.
#[test]
fn hash_xof_non_atom_algo_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash_xof", 3).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[Term::int(7), Term::binary(b"abc".to_vec()), Term::int(256)],
    );
    assert_eq!(error_reason(&result), "badarg");
}

/// `crypto:hash_xof(blake3, <<"abc">>, 256)` raises `error:badarg` (unknown algo).
///
/// OTP 29.0.1: `error:{badarg,{"hash.c",175},"Bad digest type"}` -- probed live.
/// Corrected from the earlier DREAM assumption of `notsup`; OTP raises `badarg`
/// for any unrecognised hash algorithm atom in the XOF path too.
#[test]
fn hash_xof_unknown_atom_algo_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash_xof", 3).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("blake3"),
            Term::binary(b"abc".to_vec()),
            Term::int(256),
        ],
    );
    assert_eq!(error_reason(&result), "badarg");
}

// ---------------------------------------------------------------------------
// mac/4 error paths (F-0005)
// ---------------------------------------------------------------------------

/// `crypto:mac(hmac, sha256, not_a_binary, <<"data">>)` raises `error:badarg`.
#[test]
fn mac_non_binary_key_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "mac", 4).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("hmac"),
            atom_term("sha256"),
            Term::int(42),
            Term::binary(b"data".to_vec()),
        ],
    );
    assert_eq!(error_reason(&result), "badarg");
}

/// `crypto:mac(hmac, sha256, <<"key">>, not_a_binary)` raises `error:badarg`.
#[test]
fn mac_non_binary_data_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "mac", 4).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("hmac"),
            atom_term("sha256"),
            Term::binary(b"key".to_vec()),
            Term::int(42),
        ],
    );
    assert_eq!(error_reason(&result), "badarg");
}

/// `crypto:mac(not_an_atom, sha256, <<"key">>, <<"data">>)` raises `error:badarg`.
#[test]
fn mac_non_atom_mac_type_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "mac", 4).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[
            Term::int(1),
            atom_term("sha256"),
            Term::binary(b"key".to_vec()),
            Term::binary(b"data".to_vec()),
        ],
    );
    assert_eq!(error_reason(&result), "badarg");
}

/// `crypto:mac(hmac, not_an_atom, <<"key">>, <<"data">>)` raises `error:badarg`.
#[test]
fn mac_non_atom_hash_algo_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "mac", 4).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("hmac"),
            Term::int(7),
            Term::binary(b"key".to_vec()),
            Term::binary(b"data".to_vec()),
        ],
    );
    assert_eq!(error_reason(&result), "badarg");
}

/// `crypto:mac(hmac, blake3, <<"key">>, <<"data">>)` raises `error:badarg`.
///
/// OTP 29.0.1: `error:{badarg,{"mac.c",281},"Bad digest algorithm for HMAC"}`.
/// Corrected from the earlier DREAM assumption of `notsup`.
#[test]
fn mac_unknown_hash_algo_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "mac", 4).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("hmac"),
            atom_term("blake3"),
            Term::binary(b"key".to_vec()),
            Term::binary(b"data".to_vec()),
        ],
    );
    assert_eq!(error_reason(&result), "badarg");
}

// ---------------------------------------------------------------------------
// hash_init/1, hash_update/2, hash_final/1 error paths (F-0009/F-0010/F-0011)
// ---------------------------------------------------------------------------

/// `crypto:hash_init(7)` (non-atom) raises `error:badarg`.
#[test]
fn hash_init_non_atom_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash_init", 1).unwrap();
    let result = bif_table.dispatch(bif_ref, &[Term::int(7)]);
    assert_eq!(error_reason(&result), "badarg");
}

/// `crypto:hash_init(shake128)` creates a XOF state (succeeds in v0.6).
/// The state is finalizable via `hash_final_xof/2`.
#[test]
fn hash_init_xof_creates_state() {
    let bif_table = BifTable::new();
    let init_ref = bif_table.lookup("crypto", "hash_init", 1).unwrap();
    let result = bif_table.dispatch(init_ref, &[atom_term("shake128")]);
    let state = unwrap_bif_return(result).expect("hash_init(shake128) must succeed in v0.6");
    assert!(
        matches!(state.view(), ReprView::Resource(_)),
        "hash_init(shake128) must return a resource term"
    );
}

/// `crypto:hash_update(ValidState, not_a_binary)` raises `error:badarg`.
#[test]
fn hash_update_non_binary_data_raises_badarg() {
    let bif_table = BifTable::new();
    let init_ref = bif_table.lookup("crypto", "hash_init", 1).unwrap();
    let update_ref = bif_table.lookup("crypto", "hash_update", 2).unwrap();

    let state = unwrap_bif_return(bif_table.dispatch(init_ref, &[atom_term("sha256")]))
        .expect("hash_init(sha256)");
    // Data is an atom -- not iodata.
    let result = bif_table.dispatch(update_ref, &[state, atom_term("not_a_binary")]);
    assert_eq!(error_reason(&result), "badarg");
}

/// `crypto:hash_final(not_a_resource)` raises `error:badarg`.
#[test]
fn hash_final_non_resource_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash_final", 1).unwrap();
    let result = bif_table.dispatch(bif_ref, &[atom_term("not_a_resource")]);
    assert_eq!(error_reason(&result), "badarg");
}

// ---------------------------------------------------------------------------
// The `sha1` atom is rejected everywhere in the public crypto BIF surface,
// matching OTP 29.0.1. The canonical SHA-1 algorithm name is `sha`; OTP's C
// digest decoders register only the atom `sha`, so `sha1` raises
// `error:badarg` "Bad digest type" in hash/2, hash_init/1, and HMAC mac/4
// (probed live against OTP 29.0.1):
//
//   crypto:hash(sha1, <<>>)            => error:{badarg,{"hash.c",111},...}
//   crypto:hash_init(sha1)             => error:{badarg,{"hash.c",175},...}
//   crypto:mac(hmac, sha1, K, D)       => error:{badarg,{"mac.c",281},...}
//   lists:member(sha1, crypto:supports(hashs)) => false
//
// Accepting `sha1` (DREAM's former "intentional alias") was a BEAM-compat
// divergence, not an additive extension: it changes the observable result on
// an input OTP rejects. The canonical `sha` atom still works.
// ---------------------------------------------------------------------------

/// `crypto:hash(sha1, <<>>)` raises `error:badarg`, matching OTP 29.0.1.
#[test]
fn hash_sha1_atom_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash", 2).unwrap();
    let result = bif_table.dispatch(bif_ref, &[atom_term("sha1"), Term::binary(Vec::new())]);
    assert_eq!(
        error_reason(&result),
        "badarg",
        "crypto:hash(sha1, _) must raise badarg like OTP 29.0.1"
    );
}

/// `crypto:hash(sha, <<>>)` (the canonical atom) still succeeds.
#[test]
fn hash_sha_atom_still_succeeds() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash", 2).unwrap();
    let result = bif_table.dispatch(bif_ref, &[atom_term("sha"), Term::binary(Vec::new())]);
    let term = unwrap_bif_return(result).expect("crypto:hash(sha, <<>>) must succeed");
    // SHA-1("") = da39a3ee5e6b4b0d3255bfef95601890afd80709
    assert_eq!(
        hex_encode(match term.view() {
            ReprView::Binary(v) => v,
            other => panic!("expected binary, got {other:?}"),
        }),
        "da39a3ee5e6b4b0d3255bfef95601890afd80709"
    );
}

/// `crypto:hash_init(sha1)` raises `error:badarg`, matching OTP 29.0.1.
#[test]
fn hash_init_sha1_atom_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash_init", 1).unwrap();
    let result = bif_table.dispatch(bif_ref, &[atom_term("sha1")]);
    assert_eq!(
        error_reason(&result),
        "badarg",
        "crypto:hash_init(sha1) must raise badarg like OTP 29.0.1"
    );
}

/// `crypto:hash_init(sha)` (the canonical atom) still succeeds.
#[test]
fn hash_init_sha_atom_still_succeeds() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash_init", 1).unwrap();
    let result = bif_table.dispatch(bif_ref, &[atom_term("sha")]);
    let state = unwrap_bif_return(result).expect("crypto:hash_init(sha) must succeed");
    assert!(matches!(state.view(), ReprView::Resource(_)));
}

/// `crypto:mac(hmac, sha1, K, D)` raises `error:badarg`, matching OTP 29.0.1.
#[test]
fn mac_hmac_sha1_atom_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "mac", 4).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("hmac"),
            atom_term("sha1"),
            Term::binary(b"key".to_vec()),
            Term::binary(b"data".to_vec()),
        ],
    );
    assert_eq!(
        error_reason(&result),
        "badarg",
        "crypto:mac(hmac, sha1, _, _) must raise badarg like OTP 29.0.1"
    );
}

/// `crypto:mac(hmac, sha, K, D)` (the canonical atom) still succeeds.
#[test]
fn mac_hmac_sha_atom_still_succeeds() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "mac", 4).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[
            atom_term("hmac"),
            atom_term("sha"),
            Term::binary(b"key".to_vec()),
            Term::binary(b"data".to_vec()),
        ],
    );
    let term = unwrap_bif_return(result).expect("crypto:mac(hmac, sha, _, _) must succeed");
    assert!(matches!(term.view(), ReprView::Binary(_)));
}

// ---------------------------------------------------------------------------
// Streaming hash over all 14 algorithms (F-0006)
// ---------------------------------------------------------------------------

/// For every fixed-length algorithm, streaming init->update->update->final
/// equals the one-shot hash. Exercises each `HashStateInner` variant,
/// including the ring-backed SHA-1 path which does not use the Digest trait.
#[test]
fn streaming_hash_equals_oneshot_all_algos() {
    let bif_table = BifTable::new();
    let init_ref = bif_table.lookup("crypto", "hash_init", 1).unwrap();
    let update_ref = bif_table.lookup("crypto", "hash_update", 2).unwrap();
    let final_ref = bif_table.lookup("crypto", "hash_final", 1).unwrap();
    let hash_ref = bif_table.lookup("crypto", "hash", 2).unwrap();

    // The 14 fixed-length algorithms backing hash_init/HashStateInner.
    let algos = [
        "sha",
        "sha224",
        "sha256",
        "sha384",
        "sha512",
        "sha512_224",
        "sha512_256",
        "sha3_224",
        "sha3_256",
        "sha3_384",
        "sha3_512",
        "ripemd160",
        "sm3",
        "md5",
    ];

    for algo_str in algos {
        let algo = atom_term(algo_str);

        let oneshot = unwrap_bif_return(bif_table.dispatch(
            hash_ref,
            &[algo.clone(), Term::binary(b"hello world".to_vec())],
        ))
        .unwrap_or_else(|_| panic!("hash({algo_str}, _) must succeed"));

        let state0 = unwrap_bif_return(bif_table.dispatch(init_ref, std::slice::from_ref(&algo)))
            .unwrap_or_else(|_| panic!("hash_init({algo_str}) must succeed"));
        let state1 = unwrap_bif_return(
            bif_table.dispatch(update_ref, &[state0, Term::binary(b"hello ".to_vec())]),
        )
        .unwrap_or_else(|_| panic!("hash_update for {algo_str} must succeed"));
        let state2 = unwrap_bif_return(
            bif_table.dispatch(update_ref, &[state1, Term::binary(b"world".to_vec())]),
        )
        .unwrap_or_else(|_| panic!("hash_update for {algo_str} must succeed"));
        let streamed = unwrap_bif_return(bif_table.dispatch(final_ref, &[state2]))
            .unwrap_or_else(|_| panic!("hash_final for {algo_str} must succeed"));

        assert_eq!(
            streamed, oneshot,
            "streaming {algo_str} must equal one-shot {algo_str}"
        );
    }
}

/// Copy-on-update holds for every fixed-length algorithm: branching from a
/// shared state produces independent digests, each matching its one-shot hash.
#[test]
fn streaming_hash_copy_on_update_all_algos() {
    let bif_table = BifTable::new();
    let init_ref = bif_table.lookup("crypto", "hash_init", 1).unwrap();
    let update_ref = bif_table.lookup("crypto", "hash_update", 2).unwrap();
    let final_ref = bif_table.lookup("crypto", "hash_final", 1).unwrap();
    let hash_ref = bif_table.lookup("crypto", "hash", 2).unwrap();

    let algos = [
        "sha",
        "sha224",
        "sha256",
        "sha384",
        "sha512",
        "sha512_224",
        "sha512_256",
        "sha3_224",
        "sha3_256",
        "sha3_384",
        "sha3_512",
        "ripemd160",
        "sm3",
        "md5",
    ];

    for algo_str in algos {
        let algo = atom_term(algo_str);
        let state0 = unwrap_bif_return(bif_table.dispatch(init_ref, std::slice::from_ref(&algo)))
            .unwrap_or_else(|_| panic!("hash_init({algo_str})"));

        let state_a = unwrap_bif_return(
            bif_table.dispatch(update_ref, &[state0.clone(), Term::binary(b"a".to_vec())]),
        )
        .expect("update a");
        let state_b = unwrap_bif_return(
            bif_table.dispatch(update_ref, &[state0, Term::binary(b"b".to_vec())]),
        )
        .expect("update b");

        let digest_a =
            unwrap_bif_return(bif_table.dispatch(final_ref, &[state_a])).expect("final a");
        let digest_b =
            unwrap_bif_return(bif_table.dispatch(final_ref, &[state_b])).expect("final b");

        let oneshot_a = unwrap_bif_return(
            bif_table.dispatch(hash_ref, &[algo.clone(), Term::binary(b"a".to_vec())]),
        )
        .expect("oneshot a");
        let oneshot_b =
            unwrap_bif_return(bif_table.dispatch(hash_ref, &[algo, Term::binary(b"b".to_vec())]))
                .expect("oneshot b");

        assert_eq!(digest_a, oneshot_a, "stream({algo_str}, a) != oneshot(a)");
        assert_eq!(digest_b, oneshot_b, "stream({algo_str}, b) != oneshot(b)");
        assert_ne!(
            digest_a, digest_b,
            "{algo_str}: hash(a) must differ from hash(b)"
        );
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Streaming cipher tests (crypto_init / crypto_update / crypto_final)
// ---------------------------------------------------------------------------

/// Helper: dispatch a BIF call and unwrap the result.
fn dispatch(bt: &BifTable, module: &str, name: &str, arity: u32, args: &[Term]) -> Term {
    let bif_ref = bt
        .lookup(module, name, arity)
        .unwrap_or_else(|| panic!("{module}:{name}/{arity} not in BifTable"));
    unwrap_bif_return(bt.dispatch(bif_ref, args))
        .unwrap_or_else(|e| panic!("{module}:{name}/{arity} raised exception: {:?}", e.value))
}

/// OTP rejects AEAD ciphers in the streaming `crypto_init` path with `badarg`
/// (the `AEAD_CIPHER` guard in `lib/crypto/c_src/api_ng.c:240-251`). DREAM must
/// match: accepting AEAD here would change a pure-BEAM `crypto_init(aes_128_gcm,
/// ...)` from `badarg` to success, which is not an additive extension. AEAD runs
/// through `crypto_one_time_aead/{6,7}` instead.
#[test]
fn crypto_init_rejects_aead_ciphers_with_badarg() {
    let bt = BifTable::new();
    let init = bt.lookup("crypto", "crypto_init", 4).unwrap();
    for cipher in ["aes_128_gcm", "aes_256_gcm", "chacha20_poly1305"] {
        let key = vec![0u8; if cipher == "aes_128_gcm" { 16 } else { 32 }];
        let res = bt.dispatch(
            init,
            &[
                atom_term(cipher),
                Term::binary(key),
                Term::binary(vec![0u8; 12]),
                atom_term("true"),
            ],
        );
        match res {
            Err(e) => match e.value.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "badarg",
                    "crypto_init({cipher}, ...) must raise error:badarg"
                ),
                other => panic!("expected badarg atom for {cipher}, got {other:?}"),
            },
            Ok(_) => panic!("crypto_init({cipher}, ...) must raise badarg, not succeed"),
        }
    }
    eprintln!("crypto_init_rejects_aead_ciphers_with_badarg: passed");
}

/// AES-128-CTR (non-AEAD): streaming matches one-shot `crypto_one_time/5`.
#[test]
fn streaming_ctr_aes_128_ctr_round_trip() {
    let bt = BifTable::new();
    let key = b"0123456789abcdef"; // 16 bytes
    let iv = [0u8; 16]; // 16-byte CTR IV

    let plaintext = b"Hello, CTR streaming world! This is a multi-chunk test.";

    // Split into 3 chunks.
    let chunk1 = &plaintext[..10];
    let chunk2 = &plaintext[10..30];
    let chunk3 = &plaintext[30..];

    let cipher = atom_term("aes_128_ctr");
    let key_term = Term::binary(key.to_vec());
    let iv_term = Term::binary(iv.to_vec());

    // Encrypt via streaming.
    let enc_state = dispatch(
        &bt,
        "crypto",
        "crypto_init",
        4,
        &[
            cipher.clone(),
            key_term.clone(),
            iv_term.clone(),
            atom_term("true"),
        ],
    );
    let ct1 = dispatch(
        &bt,
        "crypto",
        "crypto_update",
        2,
        &[enc_state.clone(), Term::binary(chunk1.to_vec())],
    );
    let ct2 = dispatch(
        &bt,
        "crypto",
        "crypto_update",
        2,
        &[enc_state.clone(), Term::binary(chunk2.to_vec())],
    );
    let ct3 = dispatch(
        &bt,
        "crypto",
        "crypto_update",
        2,
        &[enc_state.clone(), Term::binary(chunk3.to_vec())],
    );
    let final_bytes = dispatch(&bt, "crypto", "crypto_final", 1, &[enc_state]);

    // Collect ciphertext.
    let mut ciphertext = Vec::new();
    for t in [ct1, ct2, ct3, final_bytes] {
        match t.view() {
            ReprView::Binary(b) => ciphertext.extend_from_slice(b),
            _ => panic!("expected binary from CTR update/final"),
        }
    }

    // Compare against one-shot.
    let oneshot_ref = bt.lookup("crypto", "crypto_one_time", 5).unwrap();
    let oneshot = unwrap_bif_return(bt.dispatch(
        oneshot_ref,
        &[
            cipher.clone(),
            key_term.clone(),
            iv_term.clone(),
            Term::binary(plaintext.to_vec()),
            atom_term("true"),
        ],
    ))
    .expect("crypto_one_time/5 must succeed");
    let oneshot_ct = match oneshot.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => panic!("expected binary from crypto_one_time"),
    };

    assert_eq!(
        ciphertext, oneshot_ct,
        "AES-128-CTR streaming must match one-shot"
    );

    // Decrypt round-trip.
    let dec_state = dispatch(
        &bt,
        "crypto",
        "crypto_init",
        4,
        &[
            cipher.clone(),
            key_term.clone(),
            iv_term.clone(),
            atom_term("false"),
        ],
    );
    let pt_out = dispatch(
        &bt,
        "crypto",
        "crypto_update",
        2,
        &[dec_state.clone(), Term::binary(ciphertext.clone())],
    );
    let pt_final = dispatch(&bt, "crypto", "crypto_final", 1, &[dec_state]);
    let mut recovered = Vec::new();
    for t in [pt_out, pt_final] {
        match t.view() {
            ReprView::Binary(b) => recovered.extend_from_slice(b),
            _ => panic!("expected binary"),
        }
    }
    assert_eq!(
        recovered,
        plaintext.to_vec(),
        "AES-128-CTR round-trip must recover plaintext"
    );

    eprintln!("streaming_ctr_aes_128_ctr_round_trip: passed");
}

/// OTP leaves a non-AEAD streaming cipher state usable after `crypto_final/1`:
/// `crypto_final` returns `<<>>` and a subsequent `crypto_update/2` continues
/// the keystream, and a second `crypto_final/1` again returns `<<>>`. DREAM
/// must not consume the state or panic.
///
/// Verified against OTP 29.0.1 on `aes_128_ctr`:
///   crypto_final(S)           -> <<>>
///   crypto_update(S, <<P>>)   -> next keystream block
///   crypto_final(S)           -> <<>>
#[test]
fn streaming_ctr_state_reusable_after_final() {
    let bt = BifTable::new();
    let key = b"0123456789abcdef"; // 16 bytes
    let iv = [0u8; 16];
    let cipher = atom_term("aes_128_ctr");
    let key_term = Term::binary(key.to_vec());
    let iv_term = Term::binary(iv.to_vec());

    // Reference keystream over the full 8-byte message in one shot.
    let msg = b"reusable";
    let oneshot_ref = bt.lookup("crypto", "crypto_one_time", 5).unwrap();
    let oneshot = unwrap_bif_return(bt.dispatch(
        oneshot_ref,
        &[
            cipher.clone(),
            key_term.clone(),
            iv_term.clone(),
            Term::binary(msg.to_vec()),
            atom_term("true"),
        ],
    ))
    .expect("crypto_one_time/5 must succeed");
    let oneshot_ct = match oneshot.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => panic!("expected binary"),
    };

    // Streaming: update 4 bytes, finalize (must return <<>> and NOT consume),
    // then update the remaining 4 bytes through the SAME state, finalize again.
    let state = dispatch(
        &bt,
        "crypto",
        "crypto_init",
        4,
        &[
            cipher.clone(),
            key_term.clone(),
            iv_term.clone(),
            atom_term("true"),
        ],
    );
    let ct_a = dispatch(
        &bt,
        "crypto",
        "crypto_update",
        2,
        &[state.clone(), Term::binary(msg[..4].to_vec())],
    );

    let final_1 = dispatch(
        &bt,
        "crypto",
        "crypto_final",
        1,
        std::slice::from_ref(&state),
    );
    match final_1.view() {
        ReprView::Binary(b) => assert!(
            b.is_empty(),
            "non-AEAD crypto_final must return <<>>, got {} bytes",
            b.len()
        ),
        _ => panic!("crypto_final on CTR must return a binary"),
    }

    // The state must still be usable: continue the keystream.
    let ct_b = dispatch(
        &bt,
        "crypto",
        "crypto_update",
        2,
        &[state.clone(), Term::binary(msg[4..].to_vec())],
    );

    // A second crypto_final must also return <<>> without error.
    let final_2 = dispatch(&bt, "crypto", "crypto_final", 1, &[state]);
    match final_2.view() {
        ReprView::Binary(b) => assert!(b.is_empty(), "second crypto_final must return <<>>"),
        _ => panic!("second crypto_final must return a binary"),
    }

    let mut streamed = Vec::new();
    for t in [ct_a, ct_b] {
        match t.view() {
            ReprView::Binary(b) => streamed.extend_from_slice(b),
            _ => panic!("expected binary from CTR update"),
        }
    }
    assert_eq!(
        streamed, oneshot_ct,
        "keystream across a crypto_final boundary must be continuous"
    );

    eprintln!("streaming_ctr_state_reusable_after_final: passed");
}

/// A padding-bearing `crypto_init/4` option (`{padding, pkcs_padding}`) must
/// fail loud with `notsup` rather than being silently ignored. Silently
/// dropping the padding option would emit ciphertext OTP cannot round-trip;
/// only the no-padding path is wired, so DREAM rejects the rest.
#[test]
fn crypto_init_pkcs_padding_option_is_notsup() {
    let bt = BifTable::new();
    let init = bt.lookup("crypto", "crypto_init", 4).unwrap();
    let opts = cons(
        Term::tuple(vec![atom_term("padding"), atom_term("pkcs_padding")]),
        Term::nil(),
    );
    let res = bt.dispatch(
        init,
        &[
            atom_term("aes_128_cbc"),
            Term::binary(b"0123456789abcdef".to_vec()),
            Term::binary([0u8; 16].to_vec()),
            opts,
        ],
    );
    match res {
        Err(e) => match e.value.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "notsup",
                "an unwired padding mode must raise error:notsup"
            ),
            other => panic!("expected notsup atom, got {other:?}"),
        },
        Ok(_) => panic!("{{padding, pkcs_padding}} must raise notsup, not silently succeed"),
    }

    // The no-padding form must still succeed.
    let none_opts = cons(
        Term::tuple(vec![atom_term("padding"), atom_term("none")]),
        Term::nil(),
    );
    let ok = bt.dispatch(
        init,
        &[
            atom_term("aes_128_cbc"),
            Term::binary(b"0123456789abcdef".to_vec()),
            Term::binary([0u8; 16].to_vec()),
            none_opts,
        ],
    );
    assert!(
        ok.is_ok(),
        "{{padding, none}} must still initialise the cipher"
    );

    eprintln!("crypto_init_pkcs_padding_option_is_notsup: passed");
}

/// One-shot AEAD decrypt with a tampered tag returns the atom `error`.
///
/// OTP 29.0.1 contract: `crypto_one_time_aead/7`'s spec is
/// `DecryptResult :: OutPlainText | error` (`lib/crypto/src/crypto.erl:1817`).
/// A tag mismatch returns the bare atom `error` as a *value*, not an exception.
/// Verified live against OTP 29.0.1.
#[test]
fn one_time_aead_tampered_tag_returns_error_atom() {
    let bt = BifTable::new();

    let key = b"0123456789abcdef"; // 16 bytes
    let iv = b"nonce-12byte"; // 12 bytes
    let plaintext = b"secret message";

    // Encrypt via one-shot to get valid {CT, Tag}.
    let oneshot_ref = bt.lookup("crypto", "crypto_one_time_aead", 7).unwrap();
    let oneshot_result = unwrap_bif_return(bt.dispatch(
        oneshot_ref,
        &[
            atom_term("aes_128_gcm"),
            Term::binary(key.to_vec()),
            Term::binary(iv.to_vec()),
            Term::binary(plaintext.to_vec()),
            Term::binary(Vec::new()),
            Term::int(16),
            atom_term("true"),
        ],
    ))
    .expect("one-shot encrypt");

    let ct = match oneshot_result.view() {
        ReprView::Tuple(elems) => match elems[0].view() {
            ReprView::Binary(b) => b.to_vec(),
            _ => panic!("expected binary CT"),
        },
        _ => panic!("expected {{CT, Tag}} tuple"),
    };

    // Tamper the tag (flip the first byte) and decrypt via the one-shot path.
    let mut bad_tag = vec![0u8; 16];
    bad_tag[0] ^= 0xff;

    let dec = unwrap_bif_return(bt.dispatch(
        oneshot_ref,
        &[
            atom_term("aes_128_gcm"),
            Term::binary(key.to_vec()),
            Term::binary(iv.to_vec()),
            Term::binary(ct),
            Term::binary(Vec::new()),
            Term::binary(bad_tag),
            atom_term("false"),
        ],
    ))
    .expect("a tampered AEAD tag returns the atom `error`, it does not raise");
    assert!(
        matches!(dec.view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
        "a tampered AEAD tag must return the atom `error`, got {dec:?}"
    );
}

/// Build a cons cell `[head | tail]`.
fn cons(head: Term, tail: Term) -> Term {
    Term::cons(head, tail)
}

/// Build an Erlang string (a list of byte integers) from ASCII text.
fn string_list(s: &str) -> Term {
    s.bytes()
        .rev()
        .fold(Term::nil(), |tail, b| cons(Term::int(b as i64), tail))
}

/// Extract the reason atom string from an expected-error result. Panics if the
/// result is `Ok` or the reason is not an atom -- both are test failures.
fn error_reason(result: &Result<NativeOutcome, dreamvm_error::Exception>) -> String {
    match result {
        Ok(br) => panic!("expected an exception, got Ok({br:?})"),
        Err(exc) => match exc.value.view() {
            ReprView::Atom(a) => a.atom().as_str().to_string(),
            other => panic!("expected an atom reason, got {other:?}"),
        },
    }
}

fn load_oracle() -> CryptoOracleFile {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/crypto_oracle.toml"
    );
    let toml_text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle file {oracle_path}: {e}"));
    toml::from_str(&toml_text)
        .unwrap_or_else(|e| panic!("failed to parse oracle file {oracle_path}: {e}"))
}

fn check_result(
    result: &Result<NativeOutcome, dreamvm_error::Exception>,
    entry: &CryptoEntry,
    bif_name: &str,
) {
    let term_result: Result<&Term, &dreamvm_error::Exception> = match result {
        Ok(NativeOutcome::Return(t)) => Ok(t),
        Ok(NativeOutcome::Except(e)) => Err(e),
        Ok(NativeOutcome::AwaitMailbox(_)) => {
            unreachable!("crypto BIFs do not use native selective receive")
        }
        Ok(NativeOutcome::Trap(_)) => unreachable!(
            "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
        ),
        Ok(NativeOutcome::ApplyFunCall { .. }) => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
        Err(e) => Err(e),
    };
    match (&term_result, &entry.expected_hex, &entry.expected_exception) {
        // Success: compare output bytes.
        (&Ok(got), Some(expected_hex), None) => {
            let expected_bytes = from_hex(expected_hex);
            match got.view() {
                ReprView::Binary(b) => {
                    assert_eq!(
                        *b,
                        expected_bytes,
                        "oracle entry {:?}: {}({}, ...) -- \
                         expected {} bytes {:?}, got {:?}",
                        entry.name,
                        bif_name,
                        entry.algo,
                        expected_bytes.len(),
                        hex_encode(&expected_bytes),
                        hex_encode(b),
                    );
                }
                other => panic!(
                    "oracle entry {:?}: expected Binary, got {:?}",
                    entry.name, other
                ),
            }
        }

        // Exception expected: verify both the class and the reason atom.
        // `class_reason` has the form "error:notsup" -- the part before the
        // colon is the exception class, the part after is the reason atom.
        (&Err(exc), None, Some(class_reason)) => {
            let (expected_class, expected_reason) =
                class_reason.split_once(':').unwrap_or_else(|| {
                    panic!(
                        "oracle entry {:?}: expected_exception {class_reason:?} must be \
                     \"class:reason\" (e.g. \"error:notsup\")",
                        entry.name
                    )
                });

            assert_eq!(
                exc.class.as_str(),
                expected_class,
                "oracle entry {:?}: {}({}, ...) -- expected exception class {:?}, got {:?}",
                entry.name,
                bif_name,
                entry.algo,
                expected_class,
                exc.class.as_str(),
            );

            match exc.value.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    expected_reason,
                    "oracle entry {:?}: {}({}, ...) -- expected reason atom {:?}, got {:?}",
                    entry.name,
                    bif_name,
                    entry.algo,
                    expected_reason,
                    a.atom().as_str(),
                ),
                other => panic!(
                    "oracle entry {:?}: {}({}, ...) -- expected reason atom {:?}, got non-atom {:?}",
                    entry.name, bif_name, entry.algo, expected_reason, other
                ),
            }
        }

        // Mismatch: expected Ok but got Err.
        (&Err(e), Some(expected_hex), None) => {
            panic!(
                "oracle entry {:?}: {}({}, ...) -- expected digest {} but got exception: {:?}",
                entry.name, bif_name, entry.algo, expected_hex, e.value
            );
        }

        // Mismatch: expected exception but got Ok.
        (&Ok(t), None, Some(class_reason)) => {
            panic!(
                "oracle entry {:?}: {}({}, ...) -- expected exception {:?} but got Ok({:?})",
                entry.name, bif_name, entry.algo, class_reason, t
            );
        }

        // Malformed entry.
        _ => panic!(
            "oracle entry {:?}: malformed -- exactly one of expected_hex \
             or expected_exception must be set",
            entry.name
        ),
    }
}
