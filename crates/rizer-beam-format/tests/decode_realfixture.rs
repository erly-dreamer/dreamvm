// Real-fixture tests for the IFF container parser.
//
// Fixture provenance (reused from crates/rizer-symbols/tests/fixtures/):
//
//   test_simple.beam
//     Erlang module compiled by OTP 9.0.4 (Erlang/OTP 27) from test_simple.erl.
//     Uses OTP 28+ long-form AtU8 encoding (negative count word).
//
//   cross_lang_calls_gleam.beam
//     Erlang module that calls a Gleam module; contains both Erlang-style and
//     Gleam-style atoms in its atom table.
//     Also uses OTP 28+ long-form AtU8 encoding.
//
// The fixtures are embedded with include_bytes! rather than opened at runtime
// so tests stay sans-io and work in any working directory.

use rizer_beam_format::ParsedBeam;

const TEST_SIMPLE: &[u8] = include_bytes!("../../rizer-symbols/tests/fixtures/test_simple.beam");

const CROSS_LANG_GLEAM: &[u8] =
    include_bytes!("../../rizer-symbols/tests/fixtures/cross_lang_calls_gleam.beam");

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
