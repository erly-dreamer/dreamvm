//! Differential oracle test for `zlib:*` BIFs in `dreamvm-bif-erlang`.
//!
//! Loads the committed oracle TOML from
//! `tests/oracles/zlib_oracle.toml`, iterates each entry, and exercises
//! DREAM's zlib BIF implementations via direct `BifTable::dispatch` calls.
//!
//! # Oracle strategy
//!
//! For each one-shot compression function (`compress`, `gzip`, `zip`):
//!   (a) Call DREAM's compress on the input; verify the result round-trips
//!       through DREAM's own decompressor back to the original bytes.
//!   (b) Feed the OTP-committed compressed bytes into DREAM's decompressor;
//!       verify the result equals the original input. This is the cross-
//!       compatibility assertion: DREAM must be able to decompress bytes
//!       produced by OTP.
//!
//! For each one-shot decompression function (`uncompress`, `gunzip`, `unzip`):
//!   Feed the OTP-compressed bytes and assert the output equals the input.
//!
//! For error entries (`expected_exception`): assert DREAM raises the right
//! exception class and reason atom.
//!
//! # Design
//!
//! This test calls BIFs directly -- not through the full VM pipeline -- because
//! `dreamvm-bif-erlang` sits at layer 6. The oracle answers per-BIF behavioural
//! questions that do not require the interpreter.
//!
//! See ADR 0008 for the oracle curation policy.

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Oracle TOML types
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct ZlibOracleFile {
    provenance: Provenance,
    entries: Vec<ZlibEntry>,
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
struct ZlibEntry {
    name: String,
    /// The BIF name: "compress", "uncompress", "gzip", "gunzip", "zip", "unzip".
    function: String,
    /// Hex-encoded original (uncompressed) input bytes.
    /// Present for all entries except pure error entries.
    #[serde(default)]
    input_hex: String,
    /// Hex-encoded OTP-produced compressed bytes.
    compressed_hex: String,
    /// Expected exception in "class:reason" form (for error entries).
    #[serde(default)]
    expected_exception: Option<String>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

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

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn binary_term(bytes: Vec<u8>) -> Term {
    Term::binary(bytes)
}

/// Flatten a streaming `zlib` result. `zlib:deflate/2,3` and `inflate/2,3`
/// answer an `iolist()`, which every OTP example passes through
/// `iolist_to_binary/1`; the assertions here compare the bytes for the same
/// reason.
fn iolist_bytes(t: &Term) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Binary(b) => {
                out.extend_from_slice(b);
                return out;
            }
            ReprView::Nil => return out,
            ReprView::Cons(head, tail) => {
                out.extend_from_slice(&iolist_bytes(head));
                cur = tail.clone();
            }
            other => panic!("expected binary or iolist, got {other:?}"),
        }
    }
}

fn unwrap_bif_return(r: NativeOutcome) -> Term {
    match r {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(_) => {
            unreachable!("Except is surfaced via the outer Err, not this arm")
        }
        NativeOutcome::Trap(_) => {
            unreachable!("zlib BIFs are synchronous; Trap is impossible here")
        }
        NativeOutcome::Yielding(_) => {
            unreachable!("zlib BIFs do not yield CPU continuations")
        }
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    }
}

fn load_oracle() -> ZlibOracleFile {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/zlib_oracle.toml"
    );
    let text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle file {oracle_path}: {e}"));
    toml::from_str(&text)
        .unwrap_or_else(|e| panic!("failed to parse oracle file {oracle_path}: {e}"))
}

// ---------------------------------------------------------------------------
// Byte-exact compression output (the BEAM-compat assertion)
// ---------------------------------------------------------------------------

/// DREAM's `compress`/`gzip`/`zip` output must be byte-for-byte identical to
/// OTP's committed `compressed_hex`. The round-trip and cross-compat tests
/// below only prove DREAM produces *a* valid stream and can decode OTP's; they
/// never assert DREAM's own bytes match OTP. Tooling that compares or stores
/// compressed artifacts (`beam_lib:strip/1` writes a gzip-wrapped beam; release
/// tarballs; reproducible builds) depends on byte-identity with C BEAM, so the
/// deflate output is a hard BEAM-compat surface, not "close enough".
///
/// This catches a deflate backend that diverges from OTP's linked zlib. Such a
/// backend matches on small inputs but diverges once deflate's match-finding
/// has enough data to choose differently -- which is exactly why the oracle
/// carries the 2000-byte `*_large_2000` entries.
#[test]
fn zlib_oracle_compression_output_is_byte_exact_with_otp() {
    let oracle = load_oracle();
    let bif_table = BifTable::new();

    let mut count = 0usize;
    for entry in oracle
        .entries
        .iter()
        .filter(|e| matches!(e.function.as_str(), "compress" | "gzip" | "zip"))
    {
        count += 1;
        let input_bytes = from_hex(&entry.input_hex);
        let otp_compressed = from_hex(&entry.compressed_hex);

        let bif_ref = bif_table
            .lookup("zlib", &entry.function, 1)
            .unwrap_or_else(|| panic!("zlib:{}/1 must be in BifTable", entry.function));
        let produced =
            unwrap_bif_return(bif_table.dispatch(bif_ref, &[binary_term(input_bytes.clone())]));

        match produced.view() {
            ReprView::Binary(b) => assert_eq!(
                *b,
                otp_compressed,
                "entry {:?}: DREAM zlib:{}/1 output diverges from OTP byte-for-byte.\n  \
                 input  ({} bytes): {}\n  \
                 DREAM  ({} bytes): {}\n  \
                 OTP    ({} bytes): {}",
                entry.name,
                entry.function,
                input_bytes.len(),
                hex_encode(&input_bytes),
                b.len(),
                hex_encode(b),
                otp_compressed.len(),
                hex_encode(&otp_compressed),
            ),
            other => panic!(
                "entry {:?}: zlib:{}/1 returned non-binary: {other:?}",
                entry.name, entry.function
            ),
        }
    }

    assert!(count > 0, "no compress/gzip/zip entries found in oracle");
    eprintln!(
        "zlib_oracle_compression_output_is_byte_exact_with_otp: \
         {count} entries byte-matched OTP"
    );
}

// ---------------------------------------------------------------------------
// Oracle file sanity
// ---------------------------------------------------------------------------

#[test]
fn zlib_oracle_file_loads_cleanly() {
    let oracle = load_oracle();
    assert!(
        !oracle.entries.is_empty(),
        "oracle must contain at least one entry"
    );
    assert_eq!(oracle.provenance.otp_version, "29.0.5");
    eprintln!(
        "zlib_oracle_file_loads_cleanly: {} entries, OTP {}",
        oracle.entries.len(),
        oracle.provenance.otp_version
    );
}

// ---------------------------------------------------------------------------
// Oracle: zlib:compress/1 + zlib:uncompress/1
// ---------------------------------------------------------------------------

/// For each "compress" entry: DREAM's compress output round-trips through
/// DREAM's uncompress back to the original. Also, DREAM's uncompress of the
/// OTP-committed compressed bytes returns the original input (cross-compat).
#[test]
fn zlib_oracle_compress_roundtrip_and_cross_compat() {
    let oracle = load_oracle();
    let bif_table = BifTable::new();
    let compress_ref = bif_table
        .lookup("zlib", "compress", 1)
        .expect("zlib:compress/1 must be in BifTable");
    let uncompress_ref = bif_table
        .lookup("zlib", "uncompress", 1)
        .expect("zlib:uncompress/1 must be in BifTable");

    let mut count = 0usize;
    for entry in oracle.entries.iter().filter(|e| e.function == "compress") {
        count += 1;
        let input_bytes = from_hex(&entry.input_hex);

        // (a) DREAM compress -> DREAM uncompress -> original bytes.
        let compressed = unwrap_bif_return(
            bif_table.dispatch(compress_ref, &[binary_term(input_bytes.clone())]),
        );
        let roundtripped = unwrap_bif_return(bif_table.dispatch(uncompress_ref, &[compressed]));
        match roundtripped.view() {
            ReprView::Binary(b) => assert_eq!(
                *b,
                input_bytes,
                "entry {:?}: compress round-trip failed: \
                 expected input {}, got {}",
                entry.name,
                hex_encode(&input_bytes),
                hex_encode(b),
            ),
            other => panic!(
                "entry {:?}: uncompress returned non-binary: {other:?}",
                entry.name
            ),
        }

        // (b) OTP-compressed bytes -> DREAM uncompress -> original bytes.
        let otp_compressed_bytes = from_hex(&entry.compressed_hex);
        let cross_compat = unwrap_bif_return(
            bif_table.dispatch(uncompress_ref, &[binary_term(otp_compressed_bytes.clone())]),
        );
        match cross_compat.view() {
            ReprView::Binary(b) => assert_eq!(
                *b,
                input_bytes,
                "entry {:?}: cross-compat check failed: DREAM uncompress of \
                 OTP-compressed bytes yielded {}; expected {}",
                entry.name,
                hex_encode(b),
                hex_encode(&input_bytes),
            ),
            other => panic!(
                "entry {:?}: cross-compat uncompress returned non-binary: {other:?}",
                entry.name
            ),
        }
    }

    eprintln!(
        "zlib_oracle_compress_roundtrip_and_cross_compat: {count} entries passed \
         (round-trip + cross-compat with OTP)"
    );
}

/// For each "uncompress" entry: DREAM's uncompress of the OTP-committed
/// compressed bytes returns the expected original bytes.
#[test]
fn zlib_oracle_uncompress_passes() {
    let oracle = load_oracle();
    let bif_table = BifTable::new();
    let uncompress_ref = bif_table
        .lookup("zlib", "uncompress", 1)
        .expect("zlib:uncompress/1 must be in BifTable");

    let mut count = 0usize;
    for entry in oracle.entries.iter().filter(|e| e.function == "uncompress") {
        count += 1;

        // Error entries: assert DREAM raises the expected exception.
        if let Some(ref expected_exc) = entry.expected_exception {
            let compressed_bytes = from_hex(&entry.compressed_hex);
            let result =
                bif_table.dispatch(uncompress_ref, &[binary_term(compressed_bytes.clone())]);
            assert_err_matches(result, expected_exc, &entry.name, "zlib:uncompress");
            continue;
        }

        let input_bytes = from_hex(&entry.input_hex);
        let compressed_bytes = from_hex(&entry.compressed_hex);

        let result =
            unwrap_bif_return(bif_table.dispatch(uncompress_ref, &[binary_term(compressed_bytes)]));
        match result.view() {
            ReprView::Binary(b) => assert_eq!(
                *b, input_bytes,
                "entry {:?}: uncompress(OTP-compressed) != expected input",
                entry.name
            ),
            other => panic!(
                "entry {:?}: uncompress returned non-binary: {other:?}",
                entry.name
            ),
        }
    }

    eprintln!(
        "zlib_oracle_uncompress_passes: {count} entries checked \
         (including error cases)"
    );
}

// ---------------------------------------------------------------------------
// Oracle: zlib:gzip/1 + zlib:gunzip/1
// ---------------------------------------------------------------------------

/// For each "gzip" entry: DREAM's gzip output round-trips through DREAM's
/// gunzip back to the original. Also verify DREAM's gunzip of OTP-compressed
/// bytes returns the original input.
#[test]
fn zlib_oracle_gzip_roundtrip_and_cross_compat() {
    let oracle = load_oracle();
    let bif_table = BifTable::new();
    let gzip_ref = bif_table
        .lookup("zlib", "gzip", 1)
        .expect("zlib:gzip/1 must be in BifTable");
    let gunzip_ref = bif_table
        .lookup("zlib", "gunzip", 1)
        .expect("zlib:gunzip/1 must be in BifTable");

    let mut count = 0usize;
    for entry in oracle.entries.iter().filter(|e| e.function == "gzip") {
        count += 1;
        let input_bytes = from_hex(&entry.input_hex);

        // (a) DREAM gzip -> DREAM gunzip -> original.
        let compressed =
            unwrap_bif_return(bif_table.dispatch(gzip_ref, &[binary_term(input_bytes.clone())]));
        let roundtripped = unwrap_bif_return(bif_table.dispatch(gunzip_ref, &[compressed]));
        match roundtripped.view() {
            ReprView::Binary(b) => assert_eq!(
                *b, input_bytes,
                "entry {:?}: gzip round-trip failed",
                entry.name
            ),
            other => panic!(
                "entry {:?}: gunzip returned non-binary: {other:?}",
                entry.name
            ),
        }

        // (b) OTP gzip bytes -> DREAM gunzip -> original.
        let otp_bytes = from_hex(&entry.compressed_hex);
        let cross_compat =
            unwrap_bif_return(bif_table.dispatch(gunzip_ref, &[binary_term(otp_bytes)]));
        match cross_compat.view() {
            ReprView::Binary(b) => assert_eq!(
                *b, input_bytes,
                "entry {:?}: gunzip(OTP-gzip-bytes) != expected input",
                entry.name
            ),
            other => panic!(
                "entry {:?}: cross-compat gunzip returned non-binary: {other:?}",
                entry.name
            ),
        }
    }

    eprintln!("zlib_oracle_gzip_roundtrip_and_cross_compat: {count} entries passed");
}

/// For each "gunzip" entry: DREAM's gunzip of OTP-committed bytes equals input.
/// Error entries assert the right exception.
#[test]
fn zlib_oracle_gunzip_passes() {
    let oracle = load_oracle();
    let bif_table = BifTable::new();
    let gunzip_ref = bif_table
        .lookup("zlib", "gunzip", 1)
        .expect("zlib:gunzip/1 must be in BifTable");

    let mut count = 0usize;
    for entry in oracle.entries.iter().filter(|e| e.function == "gunzip") {
        count += 1;

        if let Some(ref expected_exc) = entry.expected_exception {
            let compressed_bytes = from_hex(&entry.compressed_hex);
            let result = bif_table.dispatch(gunzip_ref, &[binary_term(compressed_bytes)]);
            assert_err_matches(result, expected_exc, &entry.name, "zlib:gunzip");
            continue;
        }

        let input_bytes = from_hex(&entry.input_hex);
        let compressed_bytes = from_hex(&entry.compressed_hex);
        let result =
            unwrap_bif_return(bif_table.dispatch(gunzip_ref, &[binary_term(compressed_bytes)]));
        match result.view() {
            ReprView::Binary(b) => assert_eq!(
                *b, input_bytes,
                "entry {:?}: gunzip(OTP-gzip-bytes) != expected input",
                entry.name
            ),
            other => panic!(
                "entry {:?}: gunzip returned non-binary: {other:?}",
                entry.name
            ),
        }
    }

    eprintln!("zlib_oracle_gunzip_passes: {count} entries checked (including error cases)");
}

// ---------------------------------------------------------------------------
// Oracle: zlib:zip/1 + zlib:unzip/1 (raw deflate)
// ---------------------------------------------------------------------------

/// For each "zip" entry: DREAM's zip output round-trips through DREAM's unzip
/// back to the original. Also verify DREAM's unzip of OTP-compressed bytes.
#[test]
fn zlib_oracle_zip_roundtrip_and_cross_compat() {
    let oracle = load_oracle();
    let bif_table = BifTable::new();
    let zip_ref = bif_table
        .lookup("zlib", "zip", 1)
        .expect("zlib:zip/1 must be in BifTable");
    let unzip_ref = bif_table
        .lookup("zlib", "unzip", 1)
        .expect("zlib:unzip/1 must be in BifTable");

    let mut count = 0usize;
    for entry in oracle.entries.iter().filter(|e| e.function == "zip") {
        count += 1;
        let input_bytes = from_hex(&entry.input_hex);

        // (a) DREAM zip -> DREAM unzip -> original.
        let compressed =
            unwrap_bif_return(bif_table.dispatch(zip_ref, &[binary_term(input_bytes.clone())]));
        let roundtripped = unwrap_bif_return(bif_table.dispatch(unzip_ref, &[compressed]));
        match roundtripped.view() {
            ReprView::Binary(b) => assert_eq!(
                *b, input_bytes,
                "entry {:?}: zip round-trip failed",
                entry.name
            ),
            other => panic!(
                "entry {:?}: unzip returned non-binary: {other:?}",
                entry.name
            ),
        }

        // (b) OTP zip bytes -> DREAM unzip -> original.
        let otp_bytes = from_hex(&entry.compressed_hex);
        let cross_compat =
            unwrap_bif_return(bif_table.dispatch(unzip_ref, &[binary_term(otp_bytes)]));
        match cross_compat.view() {
            ReprView::Binary(b) => assert_eq!(
                *b, input_bytes,
                "entry {:?}: unzip(OTP-zip-bytes) != expected input",
                entry.name
            ),
            other => panic!(
                "entry {:?}: cross-compat unzip returned non-binary: {other:?}",
                entry.name
            ),
        }
    }

    eprintln!("zlib_oracle_zip_roundtrip_and_cross_compat: {count} entries passed");
}

/// For each "unzip" entry: DREAM's unzip of OTP-committed bytes equals input.
#[test]
fn zlib_oracle_unzip_passes() {
    let oracle = load_oracle();
    let bif_table = BifTable::new();
    let unzip_ref = bif_table
        .lookup("zlib", "unzip", 1)
        .expect("zlib:unzip/1 must be in BifTable");

    let mut count = 0usize;
    for entry in oracle.entries.iter().filter(|e| e.function == "unzip") {
        count += 1;

        if let Some(ref expected_exc) = entry.expected_exception {
            let compressed_bytes = from_hex(&entry.compressed_hex);
            let result = bif_table.dispatch(unzip_ref, &[binary_term(compressed_bytes)]);
            assert_err_matches(result, expected_exc, &entry.name, "zlib:unzip");
            continue;
        }

        let input_bytes = from_hex(&entry.input_hex);
        let compressed_bytes = from_hex(&entry.compressed_hex);
        let result =
            unwrap_bif_return(bif_table.dispatch(unzip_ref, &[binary_term(compressed_bytes)]));
        match result.view() {
            ReprView::Binary(b) => assert_eq!(
                *b, input_bytes,
                "entry {:?}: unzip(OTP-zip-bytes) != expected input",
                entry.name
            ),
            other => panic!(
                "entry {:?}: unzip returned non-binary: {other:?}",
                entry.name
            ),
        }
    }

    eprintln!("zlib_oracle_unzip_passes: {count} entries checked (including error cases)");
}

// ---------------------------------------------------------------------------
// Streaming round-trip tests (constructed-input; not OTP-committed bytes)
// ---------------------------------------------------------------------------

/// Streaming deflate/inflate round-trip for the default zlib format.
///
/// This exercises the streaming BIFs (`open`, `deflateInit`, `deflate` with
/// `finish`, `deflateEnd`, `inflateInit`, `inflate`, `inflateEnd`, `close`)
/// on the same data path as a round-trip. Not OTP-byte-committed because the
/// streaming output is compressed data; the property under test is correctness,
/// not exact byte identity.
#[test]
fn zlib_streaming_deflate_inflate_roundtrip() {
    let bif_table = BifTable::new();

    let open_ref = bif_table.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif_table.lookup("zlib", "close", 1).expect("zlib:close/1");
    let deflate_init_ref = bif_table
        .lookup("zlib", "deflateInit", 1)
        .expect("zlib:deflateInit/1");
    let deflate_ref = bif_table
        .lookup("zlib", "deflate", 3)
        .expect("zlib:deflate/3");
    let deflate_end_ref = bif_table
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let inflate_init_ref = bif_table
        .lookup("zlib", "inflateInit", 1)
        .expect("zlib:inflateInit/1");
    let inflate_ref = bif_table
        .lookup("zlib", "inflate", 2)
        .expect("zlib:inflate/2");
    let inflate_end_ref = bif_table
        .lookup("zlib", "inflateEnd", 1)
        .expect("zlib:inflateEnd/1");

    let input_data = b"streaming deflate/inflate round-trip test data";
    let finish_atom = atom_term("finish");

    let z = unwrap_bif_return(bif_table.dispatch(open_ref, &[]));

    unwrap_bif_return(bif_table.dispatch(deflate_init_ref, std::slice::from_ref(&z)));

    let compressed = unwrap_bif_return(bif_table.dispatch(
        deflate_ref,
        &[
            z.clone(),
            binary_term(input_data.to_vec()),
            finish_atom.clone(),
        ],
    ));

    unwrap_bif_return(bif_table.dispatch(deflate_end_ref, std::slice::from_ref(&z)));

    unwrap_bif_return(bif_table.dispatch(inflate_init_ref, std::slice::from_ref(&z)));

    let decompressed = unwrap_bif_return(bif_table.dispatch(inflate_ref, &[z.clone(), compressed]));

    assert_eq!(
        iolist_bytes(&decompressed),
        input_data,
        "streaming round-trip must recover original bytes"
    );

    unwrap_bif_return(bif_table.dispatch(inflate_end_ref, std::slice::from_ref(&z)));
    unwrap_bif_return(bif_table.dispatch(close_ref, &[z]));

    eprintln!("zlib_streaming_deflate_inflate_roundtrip: passed");
}

/// Streaming gzip round-trip using `deflateInit/6` with `WindowBits = 31`
/// (the gzip window flag: 16 + 15).
#[test]
fn zlib_streaming_gzip_roundtrip() {
    let bif_table = BifTable::new();

    let open_ref = bif_table.lookup("zlib", "open", 0).expect("zlib:open/0");
    let deflate_init_6_ref = bif_table
        .lookup("zlib", "deflateInit", 6)
        .expect("zlib:deflateInit/6");
    let deflate_ref = bif_table
        .lookup("zlib", "deflate", 3)
        .expect("zlib:deflate/3");
    let deflate_end_ref = bif_table
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let inflate_init_2_ref = bif_table
        .lookup("zlib", "inflateInit", 2)
        .expect("zlib:inflateInit/2");
    let inflate_ref = bif_table
        .lookup("zlib", "inflate", 2)
        .expect("zlib:inflate/2");
    let inflate_end_ref = bif_table
        .lookup("zlib", "inflateEnd", 1)
        .expect("zlib:inflateEnd/1");
    let close_ref = bif_table.lookup("zlib", "close", 1).expect("zlib:close/1");

    let input_data = b"gzip streaming round-trip";

    let z = unwrap_bif_return(bif_table.dispatch(open_ref, &[]));

    // deflateInit(Z, default, deflated, 31, 8, default)
    // WindowBits = 31 = 16 + 15 -> gzip format.
    unwrap_bif_return(bif_table.dispatch(
        deflate_init_6_ref,
        &[
            z.clone(),
            atom_term("default"),  // level
            atom_term("deflated"), // method
            Term::int(31),         // window_bits: gzip
            Term::int(8),          // mem_level (ignored by flate2)
            atom_term("default"),  // strategy (ignored by flate2)
        ],
    ));

    let compressed = unwrap_bif_return(bif_table.dispatch(
        deflate_ref,
        &[
            z.clone(),
            binary_term(input_data.to_vec()),
            atom_term("finish"),
        ],
    ));

    unwrap_bif_return(bif_table.dispatch(deflate_end_ref, std::slice::from_ref(&z)));

    // inflateInit(Z, 31) -- auto-detect gzip.
    unwrap_bif_return(bif_table.dispatch(inflate_init_2_ref, &[z.clone(), Term::int(31)]));

    let decompressed = unwrap_bif_return(bif_table.dispatch(inflate_ref, &[z.clone(), compressed]));

    assert_eq!(
        iolist_bytes(&decompressed),
        input_data,
        "gzip streaming round-trip must recover original bytes"
    );

    unwrap_bif_return(bif_table.dispatch(inflate_end_ref, std::slice::from_ref(&z)));
    unwrap_bif_return(bif_table.dispatch(close_ref, &[z]));

    eprintln!("zlib_streaming_gzip_roundtrip: passed");
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    let a = erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom");
    Term::atom(a)
}

/// Assert that a BIF dispatch result is an Err with the expected exception.
///
/// `expected` is a string of the form "class:reason_atom"
/// (e.g. "error:data_error").
fn assert_err_matches(result: NativeOutcome, expected: &str, entry_name: &str, bif_name: &str) {
    let (expected_class, expected_reason) = expected.split_once(':').unwrap_or_else(|| {
        panic!(
            "entry {entry_name:?}: malformed expected_exception {expected:?}; \
                 must be \"class:reason\""
        )
    });

    match result {
        NativeOutcome::Except(exc) => {
            assert_eq!(
                exc.class.as_str(),
                expected_class,
                "entry {entry_name:?}: {bif_name} raised class {:?}, expected {:?}",
                exc.class.as_str(),
                expected_class,
            );
            match exc.value.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    expected_reason,
                    "entry {entry_name:?}: {bif_name} raised reason {:?}, expected {:?}",
                    a.atom().as_str(),
                    expected_reason,
                ),
                other => {
                    panic!("entry {entry_name:?}: {bif_name} raised non-atom reason: {other:?}")
                }
            }
        }
        br => panic!(
            "entry {entry_name:?}: {bif_name} expected exception {expected:?} but succeeded: {br:?}"
        ),
    }
}
