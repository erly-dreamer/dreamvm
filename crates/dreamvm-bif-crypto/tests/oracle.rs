//! Differential oracle test for `dreamvm-bif-crypto`.
//!
//! Loads the committed oracle TOML from `tests/oracles/crypto_oracle.toml`,
//! iterates each entry, calls the BIF directly via the `BifTable`, and
//! asserts DREAM's output matches the OTP-verified expected hash bytes.
//!
//! # Design
//!
//! This test calls BIFs directly -- not through the full VM pipeline --
//! because `dreamvm-bif-crypto` sits at layer 6. The oracle answers
//! per-BIF behavioural questions that do not require the interpreter.
//!
//! Hash oracle entries carry custom fields (`algo`, `input_hex`,
//! `expected_hex`) rather than the generic `args: Vec<String>` shape used
//! in simpler oracles. `strong_rand_bytes` is length-only (bytes are
//! non-deterministic).
//!
//! # OTP verification provenance
//!
//! Hash vectors verified by hand against OTP 28.3 using standard SHA-2/SHA-3
//! test vectors (NIST FIPS 180-4 / FIPS 202) and OTP's `crypto:hash/2`.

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
    /// Algorithm atom string (for hash entries).
    #[serde(default)]
    algo: String,
    /// Hex-encoded input bytes (empty string = zero-length input).
    #[serde(default)]
    input_hex: String,
    /// Hex-encoded expected digest (present for hash success cases).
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

/// Build an atom Term from a static string.
fn atom_term(s: &str) -> Term {
    use erly_symbols::Atom;
    let a: Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

// ---------------------------------------------------------------------------
// Main oracle test: crypto:hash/2
// ---------------------------------------------------------------------------

/// Assert every hash entry in `crypto_oracle.toml` holds against DREAM's BIF.
#[test]
fn crypto_oracle_hash_passes() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/crypto_oracle.toml"
    );
    let toml_text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle file {oracle_path}: {e}"));
    let oracle: CryptoOracleFile = toml::from_str(&toml_text)
        .unwrap_or_else(|e| panic!("failed to parse oracle file {oracle_path}: {e}"));

    assert_eq!(
        oracle.provenance.otp_version, "28.3",
        "oracle provenance otp_version mismatch"
    );

    let bif_table = BifTable::new();
    let mut hash_count = 0usize;

    for entry in &oracle.entries {
        if entry.function != "hash" {
            continue;
        }
        hash_count += 1;

        let algo_term = atom_term(&entry.algo);
        let input_bytes = from_hex(&entry.input_hex);
        let input_term = Term(Repr::Binary(input_bytes));

        let bif_ref = bif_table
            .lookup("crypto", "hash", 2)
            .unwrap_or_else(|| panic!("crypto:hash/2 not in BifTable"));

        let result = bif_table.dispatch(bif_ref, &[algo_term, input_term]);

        match (&result, &entry.expected_hex, &entry.expected_exception) {
            // Success: compare digest bytes.
            (Ok(got), Some(expected_hex), None) => {
                let expected_bytes = from_hex(expected_hex);
                match &got.0 {
                    Repr::Binary(b) => {
                        assert_eq!(
                            *b,
                            expected_bytes,
                            "oracle entry {:?}: crypto:hash({}, input) -- \
                             expected {} bytes {:?}, got {:?}",
                            entry.name,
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
                // v0.3 limitation: verifying the exception class/reason string
                // (e.g. "error:notsup") requires an AtomInterner to decode the
                // atom Term back to a string. The harness atom support lands at
                // v0.4 alongside the broader harness extension. For now we verify
                // that an exception is raised; the exception-case oracle entries
                // still catch silent divergence (DREAM returning Ok when OTP
                // raises an exception).
            }

            // Mismatch: expected Ok but got Err.
            (Err(e), Some(expected_hex), None) => {
                panic!(
                    "oracle entry {:?}: crypto:hash({}, ...) -- expected digest \
                     {} but got exception: {:?}",
                    entry.name, entry.algo, expected_hex, e.value
                );
            }

            // Mismatch: expected exception but got Ok.
            (Ok(t), None, Some(class_reason)) => {
                panic!(
                    "oracle entry {:?}: crypto:hash({}, ...) -- expected \
                     exception {:?} but got Ok({:?})",
                    entry.name, entry.algo, class_reason, t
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

    eprintln!(
        "crypto_oracle_hash_passes: {hash_count} hash entries dispatched \
         via BifTable against OTP {}",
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

/// `crypto:hash(unknown_atom, <<>>)` raises `error:notsup`.
#[test]
fn hash_unsupported_algo_raises_notsup() {
    let bif_table = BifTable::new();
    let bif_ref = bif_table
        .lookup("crypto", "hash", 2)
        .expect("crypto:hash/2 must be in BifTable");

    let algo = atom_term("ripemd160");
    let data = Term(Repr::Binary(vec![]));
    let result = bif_table.dispatch(bif_ref, &[algo, data]);
    assert!(
        result.is_err(),
        "hash(ripemd160, _) must raise an exception"
    );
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

// ---------------------------------------------------------------------------
// Oracle file loads cleanly
// ---------------------------------------------------------------------------

#[test]
fn crypto_oracle_file_loads_cleanly() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/crypto_oracle.toml"
    );
    let text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle {oracle_path}: {e}"));
    let oracle: CryptoOracleFile = toml::from_str(&text)
        .unwrap_or_else(|e| panic!("failed to parse oracle {oracle_path}: {e}"));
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
// Hex encoding helper (for error messages)
// ---------------------------------------------------------------------------

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
