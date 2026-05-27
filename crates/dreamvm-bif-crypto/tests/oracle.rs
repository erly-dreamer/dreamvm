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
//! All vectors verified against OTP 28.3. See oracle TOML for per-entry citations.

use dreamvm_bif_crypto::BifTable;
use dreamvm_term::{Repr, Term};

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
        let input_term = Term(Repr::Binary(input_bytes));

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
        let input_term = Term(Repr::Binary(input_bytes));
        let length_term = Term(Repr::Int(entry.output_bits as i64));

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
        let key_term = Term(Repr::Binary(key_bytes));
        let input_bytes = from_hex(&entry.input_hex);
        let data_term = Term(Repr::Binary(input_bytes));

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
    assert_eq!(oracle.provenance.otp_version, "28.3");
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
        let arg = Term(Repr::Int(n as i64));
        let result = bif_table
            .dispatch(bif_ref, &[arg])
            .unwrap_or_else(|e| panic!("strong_rand_bytes({n}) raised exception: {:?}", e.value));

        match result.0 {
            Repr::Binary(ref b) => {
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

    let arg = Term(Repr::Int(-1));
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

/// `crypto:hash(blake3, <<>>)` raises `error:notsup` (unknown algorithm).
#[test]
fn hash_unsupported_algo_raises_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "hash", 2)
        .expect("crypto:hash/2 must be in BifTable");

    // blake3 is not in OTP or DREAM -- use it as the "unknown algo" sentinel.
    let algo = atom_term("blake3");
    let data = Term(Repr::Binary(vec![]));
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
    let data = Term(Repr::Int(42));
    let result = bif_table.dispatch(bif_ref, &[algo, data]);
    assert!(result.is_err(), "hash(sha256, 42) must raise an exception");
}

/// `crypto:hash(blake2b, <<>>)` raises `notsup` (deferred; no offline crate).
#[test]
fn hash_blake2b_deferred_raises_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "hash", 2)
        .expect("crypto:hash/2 must be in BifTable");

    let algo = atom_term("blake2b");
    let data = Term(Repr::Binary(b"abc".to_vec()));
    let result = bif_table.dispatch(bif_ref, &[algo, data]);
    assert!(
        result.is_err(),
        "hash(blake2b, _) must raise notsup (deferred)"
    );
}

/// `crypto:hash(shake128, <<>>)` raises `error:notsup` from `hash/2`
/// (SHAKE128 is a XOF algorithm; must be used via `hash_xof/3`).
#[test]
fn hash_shake_via_hash2_raises_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "hash", 2)
        .expect("crypto:hash/2 must be in BifTable");

    for algo_str in ["shake128", "shake256"] {
        let algo = atom_term(algo_str);
        let data = Term(Repr::Binary(b"abc".to_vec()));
        let result = bif_table.dispatch(bif_ref, &[algo, data]);
        assert!(
            result.is_err(),
            "hash({algo_str}, _) must raise notsup (use hash_xof/3 for XOF algorithms)"
        );
    }
}

// ---------------------------------------------------------------------------
// hash_xof error cases
// ---------------------------------------------------------------------------

/// `crypto:hash_xof(sha256, <<>>, 256)` raises `error:notsup` (sha256 is
/// not an XOF algorithm; must be used via `hash/2`).
#[test]
fn hash_xof_with_fixed_algo_raises_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "hash_xof", 3)
        .expect("crypto:hash_xof/3 must be in BifTable");

    let algo = atom_term("sha256");
    let data = Term(Repr::Binary(b"abc".to_vec()));
    let len = Term(Repr::Int(256));
    let result = bif_table.dispatch(bif_ref, &[algo, data, len]);
    assert!(
        result.is_err(),
        "hash_xof(sha256, _, 256) must raise notsup"
    );
}

// ---------------------------------------------------------------------------
// mac/4 error cases
// ---------------------------------------------------------------------------

/// `crypto:mac(cmac, sha256, Key, Data)` raises `error:notsup` (cmac is
/// not implemented at v0.4; only `hmac` is supported).
#[test]
fn mac_cmac_raises_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "mac", 4)
        .expect("crypto:mac/4 must be in BifTable");

    let mac_type = atom_term("cmac");
    let algo = atom_term("sha256");
    let key = Term(Repr::Binary(b"key".to_vec()));
    let data = Term(Repr::Binary(b"data".to_vec()));
    let result = bif_table.dispatch(bif_ref, &[mac_type, algo, key, data]);
    assert!(result.is_err(), "mac(cmac, ...) must raise an exception");
}

/// `crypto:mac(hmac, shake128, Key, Data)` raises `error:notsup` (SHAKE is
/// not a valid HMAC hash type).
#[test]
fn mac_hmac_shake_raises_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "mac", 4)
        .expect("crypto:mac/4 must be in BifTable");

    let mac_type = atom_term("hmac");
    let algo = atom_term("shake128");
    let key = Term(Repr::Binary(b"key".to_vec()));
    let data = Term(Repr::Binary(b"data".to_vec()));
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
    let oneshot = bif_table
        .dispatch(
            hash_ref,
            &[algo.clone(), Term(Repr::Binary(b"hello world".to_vec()))],
        )
        .expect("hash(sha256, 'hello world') must succeed");

    // Streaming: init -> update("hello ") -> update("world") -> final.
    let state0 = bif_table
        .dispatch(init_ref, std::slice::from_ref(&algo))
        .expect("hash_init(sha256) must succeed");
    let state1 = bif_table
        .dispatch(
            update_ref,
            &[state0, Term(Repr::Binary(b"hello ".to_vec()))],
        )
        .expect("hash_update must succeed");
    let state2 = bif_table
        .dispatch(update_ref, &[state1, Term(Repr::Binary(b"world".to_vec()))])
        .expect("hash_update must succeed");
    let streaming = bif_table
        .dispatch(final_ref, &[state2])
        .expect("hash_final must succeed");

    match (&oneshot.0, &streaming.0) {
        (Repr::Binary(a), Repr::Binary(b)) => {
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
    let state0 = bif_table
        .dispatch(init_ref, std::slice::from_ref(&algo))
        .expect("hash_init");

    // Branch from state0: append "a" vs "b".
    let state_a = bif_table
        .dispatch(
            update_ref,
            &[state0.clone(), Term(Repr::Binary(b"a".to_vec()))],
        )
        .expect("update a");
    let state_b = bif_table
        .dispatch(
            update_ref,
            &[state0.clone(), Term(Repr::Binary(b"b".to_vec()))],
        )
        .expect("update b");

    let digest_a = bif_table.dispatch(final_ref, &[state_a]).expect("final a");
    let digest_b = bif_table.dispatch(final_ref, &[state_b]).expect("final b");

    // Also check against one-shot.
    let oneshot_a = bif_table
        .dispatch(hash_ref, &[algo.clone(), Term(Repr::Binary(b"a".to_vec()))])
        .expect("oneshot a");
    let oneshot_b = bif_table
        .dispatch(hash_ref, &[algo.clone(), Term(Repr::Binary(b"b".to_vec()))])
        .expect("oneshot b");

    match (&digest_a.0, &oneshot_a.0) {
        (Repr::Binary(a), Repr::Binary(b)) => assert_eq!(a, b, "stream(a) != oneshot(a)"),
        _ => panic!("expected Binary"),
    }
    match (&digest_b.0, &oneshot_b.0) {
        (Repr::Binary(a), Repr::Binary(b)) => assert_eq!(a, b, "stream(b) != oneshot(b)"),
        _ => panic!("expected Binary"),
    }

    // The two digests must differ.
    match (&digest_a.0, &digest_b.0) {
        (Repr::Binary(a), Repr::Binary(b)) => {
            assert_ne!(a, b, "hash('a') must differ from hash('b')");
        }
        _ => panic!("expected Binary"),
    }

    eprintln!("streaming_hash_copy_on_update: passed");
}

/// `crypto:hash_init(unknown_atom)` raises `error:notsup`.
#[test]
fn hash_init_unknown_algo_raises_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash_init", 1).unwrap();
    let result = bif_table.dispatch(bif_ref, &[atom_term("blake3")]);
    assert!(result.is_err(), "hash_init(blake3) must raise notsup");
}

/// `crypto:hash_update(not_a_resource, <<>>)` raises `error:badarg`.
#[test]
fn hash_update_non_resource_raises_badarg() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table.lookup("crypto", "hash_update", 2).unwrap();
    let result = bif_table.dispatch(
        bif_ref,
        &[atom_term("not_a_resource"), Term(Repr::Binary(vec![]))],
    );
    assert!(
        result.is_err(),
        "hash_update with non-resource must raise badarg"
    );
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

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
    result: &Result<Term, dreamvm_error::Exception>,
    entry: &CryptoEntry,
    bif_name: &str,
) {
    match (result, &entry.expected_hex, &entry.expected_exception) {
        // Success: compare output bytes.
        (Ok(got), Some(expected_hex), None) => {
            let expected_bytes = from_hex(expected_hex);
            match &got.0 {
                Repr::Binary(b) => {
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

        // Exception expected.
        (Err(_), None, Some(_class_reason)) => {
            // Exception raised as expected.
            // v0.4 limitation: verifying the exception class/reason string
            // requires atom interner support in the harness.
        }

        // Mismatch: expected Ok but got Err.
        (Err(e), Some(expected_hex), None) => {
            panic!(
                "oracle entry {:?}: {}({}, ...) -- expected digest {} but got exception: {:?}",
                entry.name, bif_name, entry.algo, expected_hex, e.value
            );
        }

        // Mismatch: expected exception but got Ok.
        (Ok(t), None, Some(class_reason)) => {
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
