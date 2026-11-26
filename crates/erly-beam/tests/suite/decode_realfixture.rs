//! Real-fixture tests for the IFF container parser.
//!
//! Fixture provenance (reused from crates/erly-symbols/tests/fixtures/):
//!
//! - `test_simple.beam`: Erlang module compiled from test_simple.erl. Uses the
//!   OTP 28+ long-form AtU8 encoding (32-bit count word is negative; per-atom
//!   lengths use BEAM's variable-length tag-u encoding).
//! - `cross_lang_calls_gleam.beam`: Erlang module that calls a Gleam module;
//!   contains both Erlang-style and Gleam-style atoms in its atom table. Also
//!   uses OTP 28+ long-form AtU8 encoding.
//!
//! Local fixtures (`crates/erly-beam-format/tests/fixtures/`):
//!
//! - `elixir_simple.beam`: Elixir module compiled from elixir_simple.ex by
//!   Elixir 1.19.4 on OTP 28. Exercises the :elixir_erl Dbgi backend and the
//!   `DebugInfo::Elixir` variant.
//!
//! The fixtures are embedded with `include_bytes!` rather than opened at
//! runtime so tests stay sans-io and work in any working directory.

use erly_beam::{DebugInfo, Export, LineFile, ParsedBeam};

const TEST_SIMPLE: &[u8] = include_bytes!("../../../erly-symbols/tests/fixtures/test_simple.beam");

const CROSS_LANG_GLEAM: &[u8] =
    include_bytes!("../../../erly-symbols/tests/fixtures/cross_lang_calls_gleam.beam");

const ELIXIR_SIMPLE: &[u8] = include_bytes!("../fixtures/elixir_simple.beam");

const OTP29_MD5_CHUNKS: &[u8] = include_bytes!("../fixtures/otp29_md5_chunks.beam");

const OTP29_MD5_CHUNKS_ATOMS: &[&str] = &[
    "otp29_md5_chunks",
    "make",
    "entry",
    "line",
    "point",
    "x",
    "y",
    "module_info",
    "erlang",
    "get_module_info",
    "true",
];

// Expected atom tables (1-based order, 0-indexed in the returned slice).
const TEST_SIMPLE_ATOMS: &[&str] = &[
    "test_simple",
    "hello",
    "world",
    "add",
    "erlang",
    "+",
    "module_info",
    "get_module_info",
];

const CROSS_LANG_ATOMS: &[&str] = &[
    "cross_lang_calls_gleam",
    "ok_call",
    "example",
    "add",
    "wrong_call",
    "foo",
    "module_info",
    "erlang",
    "get_module_info",
];

#[test]
fn test_simple_parses_successfully() {
    let parsed = ParsedBeam::parse(TEST_SIMPLE).expect("test_simple.beam should parse");
    assert!(
        !parsed.chunks().is_empty(),
        "expected at least one chunk in test_simple.beam"
    );
    assert!(
        !parsed.atoms().is_empty(),
        "expected atoms in test_simple.beam"
    );
    // The module name is always atom index 0 (1-based index 1 in OTP convention).
    assert_eq!(
        parsed.atoms()[0].as_str(),
        "test_simple",
        "first atom should be the module name"
    );
}

#[test]
fn test_simple_atom_table_matches_oracle() {
    let parsed = ParsedBeam::parse(TEST_SIMPLE).expect("test_simple.beam should parse");
    let atoms = parsed.atoms();
    assert_eq!(
        atoms.len(),
        TEST_SIMPLE_ATOMS.len(),
        "atom count mismatch: got {}, expected {}",
        atoms.len(),
        TEST_SIMPLE_ATOMS.len()
    );
    for (i, (got, expected)) in atoms.iter().zip(TEST_SIMPLE_ATOMS).enumerate() {
        assert_eq!(
            got.as_str(),
            *expected,
            "atom[{i}] mismatch: got {:?}, expected {:?}",
            got.as_str(),
            expected
        );
    }
}

#[test]
fn test_simple_mandatory_chunks_present() {
    let parsed = ParsedBeam::parse(TEST_SIMPLE).expect("test_simple.beam should parse");
    for id in [b"Code", b"ExpT", b"ImpT", b"StrT"] {
        assert!(
            parsed.chunk(id).is_some(),
            "mandatory chunk {:?} missing from test_simple.beam",
            String::from_utf8_lossy(id)
        );
    }
}

#[test]
fn cross_lang_gleam_parses_successfully() {
    let parsed =
        ParsedBeam::parse(CROSS_LANG_GLEAM).expect("cross_lang_calls_gleam.beam should parse");
    assert!(
        !parsed.chunks().is_empty(),
        "expected at least one chunk in cross_lang_calls_gleam.beam"
    );
    assert!(
        !parsed.atoms().is_empty(),
        "expected atoms in cross_lang_calls_gleam.beam"
    );
    assert_eq!(
        parsed.atoms()[0].as_str(),
        "cross_lang_calls_gleam",
        "first atom should be the module name"
    );
}

#[test]
fn cross_lang_gleam_atom_table_matches_oracle() {
    let parsed =
        ParsedBeam::parse(CROSS_LANG_GLEAM).expect("cross_lang_calls_gleam.beam should parse");
    let atoms = parsed.atoms();
    assert_eq!(
        atoms.len(),
        CROSS_LANG_ATOMS.len(),
        "atom count mismatch: got {}, expected {}",
        atoms.len(),
        CROSS_LANG_ATOMS.len()
    );
    for (i, (got, expected)) in atoms.iter().zip(CROSS_LANG_ATOMS).enumerate() {
        assert_eq!(
            got.as_str(),
            *expected,
            "atom[{i}] mismatch: got {:?}, expected {:?}",
            got.as_str(),
            expected
        );
    }
}

#[test]
fn otp29_md5_chunks_parses_successfully() {
    let parsed = ParsedBeam::parse(OTP29_MD5_CHUNKS).expect("otp29_md5_chunks.beam should parse");
    assert!(
        !parsed.chunks().is_empty(),
        "expected at least one chunk in otp29_md5_chunks.beam"
    );
    assert!(
        !parsed.atoms().is_empty(),
        "expected atoms in otp29_md5_chunks.beam"
    );
    assert_eq!(
        parsed.atoms()[0].as_str(),
        "otp29_md5_chunks",
        "first atom should be the module name"
    );
}

#[test]
fn otp29_md5_chunks_atom_table_matches_oracle() {
    let parsed = ParsedBeam::parse(OTP29_MD5_CHUNKS).expect("otp29_md5_chunks.beam should parse");
    let atoms = parsed.atoms();
    assert_eq!(
        atoms.len(),
        OTP29_MD5_CHUNKS_ATOMS.len(),
        "atom count mismatch: got {}, expected {}",
        atoms.len(),
        OTP29_MD5_CHUNKS_ATOMS.len()
    );
    for (i, (got, expected)) in atoms.iter().zip(OTP29_MD5_CHUNKS_ATOMS).enumerate() {
        assert_eq!(
            got.as_str(),
            *expected,
            "atom[{i}] mismatch: got {:?}, expected {:?}",
            got.as_str(),
            expected
        );
    }
}

// ---------------------------------------------------------------------------
// Structural chunk decoder tests against test_simple.beam
// ---------------------------------------------------------------------------
//
// Oracle cross-check from beam_lib:chunks/2 run on test_simple.beam:
//
//   ExpT (4 entries, 1-based atom indices):
//     {7, 1, 8} -> module_info/1, label=8
//     {7, 0, 6} -> module_info/0, label=6
//     {4, 2, 4} -> add/2, label=4
//     {2, 0, 2} -> hello/0, label=2
//
//   ImpT (3 entries):
//     {5, 6, 2} -> erlang:"+"/2
//     {5, 8, 1} -> erlang:get_module_info/1
//     {5, 8, 2} -> erlang:get_module_info/2
//
//   LocT: count=0 (empty)
//   Attr: present (vsn MD5 auto-emitted by the compiler)
//   CInf: present (compiler version + options)

#[test]
fn test_simple_exports_match_oracle() {
    use erly_symbols::Atom;

    let parsed = ParsedBeam::parse(TEST_SIMPLE).expect("test_simple.beam should parse");
    let exports = parsed.exports().expect("ExpT should decode");

    // The file has exactly 4 exports: add/2, hello/0, module_info/0, module_info/1.
    assert_eq!(exports.len(), 4, "expected 4 exports in test_simple.beam");

    // Check specific expected entries (order is preserved from the chunk).
    let module_info = Atom::from_utf8(b"module_info").unwrap();
    let add = Atom::from_utf8(b"add").unwrap();
    let hello = Atom::from_utf8(b"hello").unwrap();

    assert!(
        exports.contains(&Export {
            name: module_info.clone(),
            arity: 0,
            label: 6
        }),
        "expected module_info/0 in exports: {exports:?}"
    );
    assert!(
        exports.contains(&Export {
            name: module_info.clone(),
            arity: 1,
            label: 8
        }),
        "expected module_info/1 in exports: {exports:?}"
    );
    assert!(
        exports.contains(&Export {
            name: add,
            arity: 2,
            label: 4
        }),
        "expected add/2 in exports: {exports:?}"
    );
    assert!(
        exports.contains(&Export {
            name: hello,
            arity: 0,
            label: 2
        }),
        "expected hello/0 in exports: {exports:?}"
    );
}

#[test]
fn test_simple_imports_match_oracle() {
    use erly_beam::Import;
    use erly_symbols::Atom;

    let parsed = ParsedBeam::parse(TEST_SIMPLE).expect("test_simple.beam should parse");
    let imports = parsed.imports().expect("ImpT should decode");

    // Per the oracle comment above: 3 imports, all from `erlang`.
    assert_eq!(imports.len(), 3, "expected 3 imports in test_simple.beam");

    let erlang = Atom::from_utf8(b"erlang").unwrap();
    let plus = Atom::from_utf8(b"+").unwrap();
    let get_module_info = Atom::from_utf8(b"get_module_info").unwrap();

    assert!(
        imports.contains(&Import {
            module: erlang.clone(),
            name: plus,
            arity: 2
        }),
        "expected erlang:'+'/2 in imports: {imports:?}"
    );
    assert!(
        imports.contains(&Import {
            module: erlang.clone(),
            name: get_module_info.clone(),
            arity: 1
        }),
        "expected erlang:get_module_info/1 in imports: {imports:?}"
    );
    assert!(
        imports.contains(&Import {
            module: erlang,
            name: get_module_info,
            arity: 2
        }),
        "expected erlang:get_module_info/2 in imports: {imports:?}"
    );
}

#[test]
fn test_simple_attributes_decode_successfully() {
    let parsed = ParsedBeam::parse(TEST_SIMPLE).expect("test_simple.beam should parse");
    let result = parsed
        .attributes()
        .expect("Attr chunk should be present in test_simple.beam");
    result.expect("Attr ETF should decode successfully");
}

#[test]
fn test_simple_compile_info_decode_successfully() {
    let parsed = ParsedBeam::parse(TEST_SIMPLE).expect("test_simple.beam should parse");
    let result = parsed
        .compile_info()
        .expect("CInf chunk should be present in test_simple.beam");
    result.expect("CInf ETF should decode successfully");
}

#[test]
fn test_simple_dbgi_decodes_as_erlang() {
    // test_simple.beam is compiled from Erlang with debug_info; the Dbgi
    // chunk uses the erl_abstract_code backend. We assert the variant is
    // Erlang and that abstract_code is a Term::List (the form list that
    // erl_abstract_code wraps). Structural decoding of the forms themselves
    // is erly-erl-ast's territory -- we do not dive into per-form shape here.
    use erly_etf::Term;

    let parsed = ParsedBeam::parse(TEST_SIMPLE).expect("test_simple.beam should parse");
    let result = parsed
        .dbgi()
        .expect("Dbgi chunk should be present in test_simple.beam");

    match result.expect("Dbgi ETF should decode successfully") {
        DebugInfo::Erlang { abstract_code, .. } => {
            assert!(
                matches!(abstract_code, Term::List { .. }),
                "expected Term::List for erl_abstract_code abstract_code, got {abstract_code:?}"
            );
        }
        other => panic!("expected DebugInfo::Erlang for test_simple.beam, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Encoder round-trip tests (real fixtures)
// ---------------------------------------------------------------------------

#[test]
fn test_simple_round_trip() {
    // parse(TEST_SIMPLE).encode() must be byte-identical to TEST_SIMPLE.
    // OTP 28+ pads with zeros; the invariant holds for every modern-toolchain BEAM.
    let parsed = ParsedBeam::parse(TEST_SIMPLE).expect("test_simple.beam should parse");
    let reencoded = parsed
        .encode()
        .expect("encode() should not fail for a valid fixture");
    assert_eq!(
        reencoded, TEST_SIMPLE,
        "encode() should reproduce test_simple.beam byte-for-byte"
    );
}

#[test]
fn cross_lang_gleam_round_trip() {
    // Same invariant for cross_lang_calls_gleam.beam.
    let parsed =
        ParsedBeam::parse(CROSS_LANG_GLEAM).expect("cross_lang_calls_gleam.beam should parse");
    let reencoded = parsed
        .encode()
        .expect("encode() should not fail for a valid fixture");
    assert_eq!(
        reencoded, CROSS_LANG_GLEAM,
        "encode() should reproduce cross_lang_calls_gleam.beam byte-for-byte"
    );
}

#[test]
fn otp29_md5_chunks_round_trip() {
    // Same invariant for otp29_md5_chunks.beam (OTP 29-compiled fixture
    // carrying Docs + module_md5 surface for parallel coverage on a
    // current-toolchain BEAM).
    let parsed = ParsedBeam::parse(OTP29_MD5_CHUNKS).expect("otp29_md5_chunks.beam should parse");
    let reencoded = parsed
        .encode()
        .expect("encode() should not fail for a valid fixture");
    assert_eq!(
        reencoded, OTP29_MD5_CHUNKS,
        "encode() should reproduce otp29_md5_chunks.beam byte-for-byte"
    );
}

// ---------------------------------------------------------------------------
// LitT chunk real-fixture test
// ---------------------------------------------------------------------------

#[test]
fn test_simple_litt_decodes_successfully() {
    // test_simple.beam is OTP 28+ (uncompressed LitT, marker word == 0).
    // The source module has no compile-time literals (no large bigints,
    // no Float constants, no shared binary literals), so OTP omits the
    // LitT chunk per `build_literal_chunk`'s `{0,[]} -> []` arm.
    // `parsed.literals()` is therefore expected to return `None`.
    //
    // The non-empty-LitT case is covered by `elixir_simple.beam` (see
    // `elixir_simple_litt_decodes_two_literals` below and the oracle's
    // `literals` assertion). A pre-OTP-28 compressed LitT real fixture is
    // deferred -- see the scope doc's Open questions (item 5).
    use erly_etf::Term;

    let parsed = ParsedBeam::parse(TEST_SIMPLE).expect("test_simple.beam should parse");

    match parsed.literals() {
        None => {
            // Expected for test_simple.beam.
        }
        Some(result) => {
            let literals = result.expect("LitT should decode successfully for test_simple.beam");
            // Each Term must be a well-formed variant. We assert by matching
            // exhaustively. Note: `matches!()` is a runtime check -- if a new
            // Term variant is added and not listed here, the assertion fails at
            // runtime for any fixture that contains a literal of that variant.
            for (i, term) in literals.iter().enumerate() {
                let is_well_formed = matches!(
                    term,
                    Term::Atom(_)
                        | Term::SmallInteger(_)
                        | Term::Integer(_)
                        | Term::BigInt(_)
                        | Term::Float(_)
                        | Term::Binary(_)
                        | Term::BitBinary { .. }
                        | Term::Nil
                        | Term::List { .. }
                        | Term::Tuple(_)
                        | Term::Map(_)
                        | Term::Pid(_)
                        | Term::Port(_)
                        | Term::Reference(_)
                        | Term::Export(_)
                        | Term::NewFun(_)
                );
                assert!(
                    is_well_formed,
                    "literal[{i}] has unexpected variant: {term:?}"
                );
            }
        }
    }
}

#[test]
fn elixir_simple_litt_decodes_two_literals() {
    // elixir_simple.beam carries a non-empty OTP-28 uncompressed LitT:
    // the `__info__/1` dispatch table's exports list and the module's
    // MD5 binary. Values cross-checked against `beam_lib:chunks(File,
    // [literals])`, which is also the oracle's source for this chunk.
    use erly_etf::Term;

    let parsed = ParsedBeam::parse(ELIXIR_SIMPLE).expect("elixir_simple.beam should parse");

    let literals = parsed
        .literals()
        .expect("LitT chunk should be present in elixir_simple.beam")
        .expect("LitT chunk should decode successfully");

    assert_eq!(literals.len(), 2, "expected two literals, got {literals:?}");

    // literal 0: [{add, 2}, {greet, 1}]
    let Term::List { elements, tail } = &literals[0] else {
        panic!("literal[0] should be a list, got {:?}", literals[0]);
    };
    assert!(matches!(**tail, Term::Nil), "literal[0] should be proper");
    let pairs: Vec<(String, u8)> = elements
        .iter()
        .map(|e| match e {
            Term::Tuple(t) if t.len() == 2 => match (&t[0], &t[1]) {
                (Term::Atom(a), Term::SmallInteger(n)) => (a.as_str().to_string(), *n),
                other => panic!("literal[0] entry has unexpected shape: {other:?}"),
            },
            other => panic!("literal[0] entry is not a 2-tuple: {other:?}"),
        })
        .collect();
    assert_eq!(
        pairs,
        vec![("add".to_string(), 2u8), ("greet".to_string(), 1u8)]
    );

    // literal 1: the 16-byte exports MD5 binary.
    let Term::Binary(md5) = &literals[1] else {
        panic!("literal[1] should be a binary, got {:?}", literals[1]);
    };
    assert_eq!(md5.len(), 16, "exports MD5 should be 16 bytes");
}

// ---------------------------------------------------------------------------
// Line chunk real-fixture test
// ---------------------------------------------------------------------------

#[test]
fn test_simple_line_decodes_successfully() {
    let parsed = ParsedBeam::parse(TEST_SIMPLE).expect("test_simple.beam should parse");

    let table = parsed
        .lines()
        .expect("Line chunk should be present in test_simple.beam")
        .expect("Line chunk should decode successfully");

    // The fixture is compiled from source -- it must have at least one line entry.
    assert!(
        !table.entries.is_empty(),
        "expected at least one line entry in test_simple.beam, got 0"
    );

    // Every line entry must resolve. The module's own source is wire index
    // 0: depending on whether the compiler placed the source in the fname
    // dict, it surfaces either as `LineFile::Source` (when `files` is empty
    // / num_fnames=0) or as a `Named` index into `files` (a path duplicated
    // from CInf). Both are valid real-.beam shapes; the only invariant is
    // that every `Named` index is in bounds (`Source` always resolves).
    for (i, entry) in table.entries.iter().enumerate() {
        if let LineFile::Named(idx) = entry.file {
            assert!(
                (idx as usize) < table.files.len(),
                "line entry {i}: Named({idx}) out of bounds (files.len() = {})",
                table.files.len()
            );
        }
    }

    // Line numbers are 1-based; 0 would indicate a missing/invalid entry.
    for (i, entry) in table.entries.iter().enumerate() {
        assert!(
            entry.line > 0,
            "line entry {i}: expected 1-based line number, got 0"
        );
    }
}

// ---------------------------------------------------------------------------
// Elixir real-fixture tests
// ---------------------------------------------------------------------------
//
// elixir_simple.beam: compiled from elixir_simple.ex by Elixir 1.19.4 on
// OTP 28. Exercises the :elixir_erl Dbgi backend. See fixture provenance
// comment at the top of this file.

#[test]
fn elixir_simple_parses_successfully() {
    let parsed = ParsedBeam::parse(ELIXIR_SIMPLE).expect("elixir_simple.beam should parse");
    assert!(
        !parsed.chunks().is_empty(),
        "expected at least one chunk in elixir_simple.beam"
    );
    // Elixir module names are OTP atoms like 'Elixir.ElixirSimple'.
    assert_eq!(
        parsed.atoms()[0].as_str(),
        "Elixir.ElixirSimple",
        "first atom should be the module name"
    );
}

#[test]
fn elixir_simple_dbgi_decodes_as_elixir() {
    // elixir_simple.beam is compiled from Elixir with debug_info; the Dbgi
    // chunk uses the :elixir_erl backend with {:elixir_v1, ...} data.
    let parsed = ParsedBeam::parse(ELIXIR_SIMPLE).expect("elixir_simple.beam should parse");
    let result = parsed
        .dbgi()
        .expect("Dbgi chunk should be present in elixir_simple.beam");

    match result.expect("Dbgi ETF should decode successfully") {
        DebugInfo::Elixir {
            version,
            metadata,
            specs,
        } => {
            assert_eq!(
                version.as_str(),
                "elixir_v1",
                "Elixir Dbgi version should be elixir_v1"
            );
            // metadata should be a map (Elixir keyword map at term level).
            assert!(
                matches!(metadata, erly_etf::Term::Map(_)),
                "expected Term::Map for elixir_erl metadata, got {metadata:?}"
            );
            // specs can be a list or nil -- just assert it decoded.
            let _ = specs;
        }
        other => panic!("expected DebugInfo::Elixir for elixir_simple.beam, got {other:?}"),
    }
}

#[test]
fn elixir_simple_round_trip() {
    // encode() should reproduce elixir_simple.beam byte-for-byte.
    let parsed = ParsedBeam::parse(ELIXIR_SIMPLE).expect("elixir_simple.beam should parse");
    assert!(!parsed.is_gzipped());
    let reencoded = parsed
        .encode()
        .expect("encode() should not fail for a valid fixture");
    assert_eq!(
        reencoded, ELIXIR_SIMPLE,
        "encode() should reproduce elixir_simple.beam byte-for-byte"
    );
}

#[test]
fn otp29_recs_and_dbgb_decode_from_real_fixture() {
    use erly_beam::{
        BeamError, BeamFrameSize, NativeRecordDefault, Term, debug_info_entries, decode_dbgb_chunk,
        decode_recs_chunk,
    };

    let parsed = ParsedBeam::parse(OTP29_MD5_CHUNKS).expect("otp29_md5_chunks.beam should parse");

    let recs = parsed
        .native_records()
        .expect("Recs chunk must be present")
        .expect("Recs chunk must decode cleanly");
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].name.as_str(), "point");
    assert!(recs[0].is_exported);
    assert_eq!(recs[0].fields.len(), 2);
    assert_eq!(recs[0].fields[0].name.as_str(), "x");
    assert_eq!(
        recs[0].fields[0].default,
        Some(NativeRecordDefault::Inline(Term::SmallInteger(0)))
    );
    assert_eq!(recs[0].fields[1].name.as_str(), "y");
    assert_eq!(
        recs[0].fields[1].default,
        Some(NativeRecordDefault::Inline(Term::SmallInteger(0)))
    );

    let dbgb = parsed
        .dbgb()
        .expect("DbgB chunk must be present")
        .expect("DbgB chunk must decode cleanly")
        .expect("version 1 DbgB must yield items");
    assert!(!dbgb.items.is_empty());
    assert!(
        dbgb.items
            .iter()
            .any(|item| item.frame_size == BeamFrameSize::Entry)
    );
    let lines: Vec<Option<u32>> = (0..dbgb.items.len())
        .map(|i| Some((i as u32) + 1))
        .collect();
    let entries = debug_info_entries(&dbgb, &lines);
    assert_eq!(entries.len(), dbgb.items.len());

    assert!(matches!(
        decode_recs_chunk(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0], parsed.atoms(), &[]),
        Err(BeamError::RecsChunk(_))
    ));
    assert_eq!(
        decode_dbgb_chunk(&[0, 0, 0, 99], parsed.atoms(), &[]),
        Ok(None)
    );
}

#[test]
fn gzipped_beam_parses_transparently_and_rejects_corrupt_gzip() {
    use std::io::Write;

    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(OTP29_MD5_CHUNKS).unwrap();
    let gz_bytes = enc.finish().unwrap();

    // `probe` stays strictly on raw FOR1...BEAM per ADR 0018 (so .tar.gz is not misclassified).
    assert!(!erly_beam::probe(&gz_bytes));

    let plain = ParsedBeam::parse(OTP29_MD5_CHUNKS).unwrap();
    let from_gz = ParsedBeam::parse(&gz_bytes).expect("gzipped .beam must parse");
    assert!(from_gz.is_gzipped());
    assert_eq!(from_gz.atoms(), plain.atoms());
    assert_eq!(from_gz.module_md5(), plain.module_md5());
    assert_eq!(from_gz.encode().unwrap(), OTP29_MD5_CHUNKS);

    let exec_gz =
        ParsedBeam::parse_executable(&gz_bytes).expect("gzipped executable .beam must parse");
    assert!(exec_gz.is_gzipped());
    assert_eq!(exec_gz.module_md5(), plain.module_md5());

    // Raw uncompressed bytes appended to a gzip header must fail with BeamError::Decompress.
    let mut bad_gz = vec![0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0, 3];
    bad_gz.extend_from_slice(OTP29_MD5_CHUNKS);
    assert!(matches!(
        ParsedBeam::parse(&bad_gz),
        Err(erly_beam::BeamError::Decompress { chunk, .. }) if &chunk == b"BEAM"
    ));
}

#[test]
fn gzip_bomb_over_64_mib_is_rejected_without_unbounded_allocation_or_drain() {
    use erly_beam::{BeamError, MAX_DECOMPRESSED_BEAM_BYTES, decompress_beam};
    use std::io::Write;

    let zeros_chunk = vec![0u8; 64 * 1024];

    // Case 1: FOR1 header declares > 64 MiB followed by > 64 MiB of compressed zeros.
    let oversized_declared = (MAX_DECOMPRESSED_BEAM_BYTES as u32) + 4096;
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    enc.write_all(b"FOR1").unwrap();
    enc.write_all(&oversized_declared.to_be_bytes()).unwrap();
    enc.write_all(b"BEAM").unwrap();
    for _ in 0..1040 {
        enc.write_all(&zeros_chunk).unwrap();
    }
    let bomb_header = enc.finish().unwrap();
    assert!(bomb_header.len() < 256 * 1024);
    assert!(matches!(
        decompress_beam(&bomb_header),
        Err(BeamError::BadFormSize { .. })
    ));

    // Case 2: Valid small FOR1...BEAM followed by > 64 MiB of trailing compressed zeros
    // in a concatenated gzip member must hit the streaming 64 MiB cap immediately.
    let mut member1 = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    member1.write_all(OTP29_MD5_CHUNKS).unwrap();
    let mut concat_bomb = member1.finish().unwrap();

    let mut member2 = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    for _ in 0..1040 {
        member2.write_all(&zeros_chunk).unwrap();
    }
    concat_bomb.extend_from_slice(&member2.finish().unwrap());
    assert!(concat_bomb.len() < 256 * 1024);
    assert!(matches!(
        decompress_beam(&concat_bomb),
        Err(BeamError::Decompress { chunk, .. }) if &chunk == b"BEAM"
    ));
}

#[test]
fn deeply_nested_dbgb_skip_operand_is_stack_safe() {
    use erly_beam::{BeamFrameSize, decode_dbgb_chunk};

    std::thread::Builder::new()
        .name("dbgb-deep-skip".into())
        .stack_size(64 * 1024)
        .spawn(|| {
            let mut payload = Vec::with_capacity(60_000);
            payload.extend_from_slice(&1u32.to_be_bytes()); // DEBUG_CHUNK_VERSION = 1
            payload.extend_from_slice(&1u32.to_be_bytes()); // count = 1 item
            payload.extend_from_slice(&2u32.to_be_bytes()); // total_num_terms = 2 skipped operands

            // Item 0 header: opcode = 4, entry_type = 0 (TAG_u 0 -> 0x00), frame_size = None (atom 0 -> 0x02)
            payload.extend_from_slice(&[4, 0x00, 0x02]);

            // Forward-compat entry: opcode = 4, entry_type = 3 (0x30), extra_args = 2 (0x20)
            payload.extend_from_slice(&[4, 0x30, 0x20]);

            // Operand 1: 25,000 nested 1-element lists `[0x17, 0x10]` wrapping `0x00`.
            for _ in 0..25_000 {
                payload.extend_from_slice(&[0x17, 0x10]);
            }
            payload.push(0x00);

            // Operand 2: 2,000 nested typed-register wrappers `0x57` wrapping `X(0)` (`0x03`)
            // followed by 2,000 trailing `TAG_u` type indices (`0x00`).
            payload.extend(std::iter::repeat_n(0x57, 2_000));
            payload.push(0x03);
            payload.extend(std::iter::repeat_n(0x00, 2_000));

            let decoded = decode_dbgb_chunk(&payload, &[], &[])
                .expect("valid forward-compatible DbgB chunk")
                .expect("non-empty DbgB items");
            assert_eq!(decoded.items.len(), 1);
            assert_eq!(decoded.items[0].frame_size, BeamFrameSize::None);
        })
        .unwrap()
        .join()
        .unwrap();
}

/// DbgB fixtures for variable-mapping probes: one frame record, then one
/// var record carrying a single `{name, value}` pair built from `operands`.
fn dbgb_var_mapping_payload(operands: &[u8]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u32.to_be_bytes()); // DEBUG_CHUNK_VERSION = 1
    payload.extend_from_slice(&1u32.to_be_bytes()); // count = 1 item
    payload.extend_from_slice(&2u32.to_be_bytes()); // total_num_terms = 2
    // Frame record: kind 0 (TAG_u 0), frame size = none (atom 0).
    payload.extend_from_slice(&[4, 0x00, 0x02]);
    // Var record: kind 1 (TAG_u 1), z=1 list tag + two operands follow.
    payload.extend_from_slice(&[4, 0x10, 0x17, 0x20]);
    payload.extend_from_slice(operands);
    payload
}

#[test]
fn dbgb_negative_compact_integer_is_twos_complement() {
    use erly_beam::{BeamVarName, BeamVarValue, decode_dbgb_chunk};

    // Name: i-tag with a two-byte payload [0xFF, 0xFF]. Two's-complement
    // bytes decode as -1, the value OTP's loader reads out of the same
    // encoding (`beamreader_read_tagged` sign extension); a
    // sign-magnitude reading would produce -65535.
    let payload = dbgb_var_mapping_payload(&[0x19, 0xFF, 0xFF, 0x03]);

    let decoded = decode_dbgb_chunk(&payload, &[], &[])
        .expect("chunk decodes")
        .expect("items");
    let mapping = &decoded.items[0].vars[0];
    assert_eq!(mapping.name, BeamVarName::Integer(-1));
    assert!(matches!(mapping.value, BeamVarValue::X(0)));
}

#[test]
fn dbgb_wide_variable_value_becomes_bignum_literal() {
    use erly_beam::{BeamVarName, BeamVarValue, Term, decode_dbgb_chunk};

    // Name: i-tag small 1. Value: i-tag with an 8-byte payload
    // [0x80, 0, 0, 0, 0, 0, 0, 0] = two's-complement -2^63, outside the
    // small range. The structural pass accepts it as a literal role; the
    // materialization must accept the same operand as a bignum literal
    // preserving the trailing zero bytes in big-endian magnitude as
    // leading little-endian digits.
    let payload = dbgb_var_mapping_payload(&[0x11, 0xD9, 0x80, 0, 0, 0, 0, 0, 0, 0]);

    let decoded = decode_dbgb_chunk(&payload, &[], &[])
        .expect("chunk decodes")
        .expect("items");
    let mapping = &decoded.items[0].vars[0];
    assert_eq!(mapping.name, BeamVarName::Integer(1));
    assert_eq!(
        mapping.value,
        BeamVarValue::Value(Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Negative,
            digits: vec![0, 0, 0, 0, 0, 0, 0, 0x80],
        }))
    );

    // Positive 2^64 (9-byte big-endian payload [0x01, 0..0]): trailing
    // zero bytes in big-endian magnitude must survive reversal into
    // little-endian BigInt digits.
    let pow64_payload = dbgb_var_mapping_payload(&[0x11, 0xF9, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 0]);
    let pow64_decoded = decode_dbgb_chunk(&pow64_payload, &[], &[])
        .expect("2^64 chunk decodes")
        .expect("items");
    assert_eq!(
        pow64_decoded.items[0].vars[0].value,
        BeamVarValue::Value(Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: vec![0, 0, 0, 0, 0, 0, 0, 0, 1],
        }))
    );
}

#[test]
fn dbgb_nine_byte_literal_value_follows_marshal_normalization() {
    use erly_beam::{BeamVarValue, Term, decode_dbgb_chunk};

    // Value: i-tag with a nested 9-byte payload [0x00, 0xFF x8]. Beyond a
    // word, so OTP's marshal path applies: cut the single leading zero
    // byte and convert the magnitude to a bignum literal (2^64 - 1).
    let payload = dbgb_var_mapping_payload(&[
        0x11, 0xF9, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ]);

    let decoded = decode_dbgb_chunk(&payload, &[], &[])
        .expect("chunk decodes")
        .expect("items");
    assert_eq!(
        decoded.items[0].vars[0].value,
        BeamVarValue::Value(Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: vec![0xFF; 8],
        }))
    );
}

#[test]
fn dbgb_nonnormalized_wide_value_is_rejected() {
    use erly_beam::decode_dbgb_chunk;

    // 9-byte payload with two leading zero bytes: OTP's `marshal_integer`
    // rejects the file as most likely corrupt, so the chunk is Malformed.
    let payload = dbgb_var_mapping_payload(&[
        0x11, 0xF9, 0x00, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ]);

    assert!(matches!(
        decode_dbgb_chunk(&payload, &[], &[]),
        Err(erly_beam::DebugInfoChunkError::Malformed(_))
    ));
}

#[test]
fn dbgb_byte_aligned_bitbinary_literal_is_a_valid_binary_name() {
    use erly_beam::{BeamVarName, BeamVarValue, Term, decode_dbgb_chunk};
    use erly_etf::BitBinary;

    // Name: z=4 literal index 0 whose literal is a bitbinary with a whole
    // final byte. OTP's loader admits it (bitstring category, tail bits
    // zero) and the materialization must too, canonicalized to the
    // binary heap shape.
    let literals = vec![Term::BitBinary(
        BitBinary::new(vec![1, 2], 8).expect("whole-byte bitbinary"),
    )];
    let payload = dbgb_var_mapping_payload(&[0x47, 0x00, 0x03]);

    let decoded = decode_dbgb_chunk(&payload, &[], &literals)
        .expect("chunk decodes")
        .expect("items");
    let mapping = &decoded.items[0].vars[0];
    assert_eq!(mapping.name, BeamVarName::Binary(Term::Binary(vec![1, 2])));
    assert!(matches!(mapping.value, BeamVarValue::X(0)));
}

#[test]
fn dbgb_unaligned_bitbinary_literal_name_is_malformed() {
    use erly_beam::{Term, decode_dbgb_chunk};
    use erly_etf::BitBinary;

    // A bitbinary with tail bits is neither a valid binary role nor
    // byte-aligned: the materialization rejects it, matching the
    // structural pass.
    let literals = vec![Term::BitBinary(
        BitBinary::new(vec![0b1010_0000], 4).expect("unaligned bitbinary"),
    )];
    let payload = dbgb_var_mapping_payload(&[0x47, 0x00, 0x03]);

    assert!(matches!(
        decode_dbgb_chunk(&payload, &[], &literals),
        Err(erly_beam::DebugInfoChunkError::Malformed(_))
    ));
}
