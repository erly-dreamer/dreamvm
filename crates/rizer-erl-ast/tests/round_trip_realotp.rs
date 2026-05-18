// Round-trip-through-OTP property test for rizer-erl-ast's pretty-printer.
//
// For each committed .beam fixture: parse the Dbgi chunk via rizer-beam-format,
// parse to Module via rizer_erl_ast::parse_forms, pretty-print via
// rizer_erl_ast::print_module, then feed the printed source through the
// round_trip_probe.erl escript and assert OTP accepts it.
//
// Tests are `#[ignore]` by default -- require escript (BEAM toolchain) on PATH.
// Run with:
//   cargo test -p rizer-erl-ast --test round_trip_realotp -- --ignored
//
// The probe lives at:
//   crates/xtask/oracles/erl-ast/round_trip_probe.erl
//
// This test asserts the necessary precondition: the printer output is
// syntactically valid Erlang that OTP accepts.  The stronger property --
// structural equivalence (anno-erased AST + literal canonicalisation per the
// contract in print.rs:1-9 and docs/crates/rizer-erl-ast.md) -- would require
// extracting abstract_code from the freshly-compiled BEAM and comparing forms
// under that equivalence relation.  The scaffolding in probe.erl (which already
// extracts and fingerprints abstract_code) is the natural base for that
// extension; it is deferred here because syntactic validity is the load-bearing
// precondition and structural-equivalence comparison is a separate engineering
// step.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use rizer_beam_format::{DebugInfo, ParsedBeam};
use rizer_erl_ast::{parse_forms, print_module};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

// From rizer-symbols (used by the existing realfixture.rs tests).
static TEST_SIMPLE_BEAM: &[u8] =
    include_bytes!("../../rizer-symbols/tests/fixtures/test_simple.beam");
static GLEAM_BEAM: &[u8] =
    include_bytes!("../../rizer-symbols/tests/fixtures/cross_lang_calls_gleam.beam");

// From rizer-erl-rewrite -- these exercise the constructs the clause-separator
// bug (case/if/receive/try/maybe) and the spurious `when`-prefix bug touched.
static BOOL_OPS_BEAM: &[u8] =
    include_bytes!("../../rizer-erl-rewrite/tests/fixtures/bool_ops.beam");
static CASE_IF_BEAM: &[u8] = include_bytes!("../../rizer-erl-rewrite/tests/fixtures/case_if.beam");
static GUARDS_BEAM: &[u8] = include_bytes!("../../rizer-erl-rewrite/tests/fixtures/guards.beam");
static COMPREHENSIONS_BEAM: &[u8] =
    include_bytes!("../../rizer-erl-rewrite/tests/fixtures/comprehensions.beam");
static NESTED_BEAM: &[u8] = include_bytes!("../../rizer-erl-rewrite/tests/fixtures/nested.beam");

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn test_simple_round_trips() {
    assert_round_trips(TEST_SIMPLE_BEAM, "test_simple");
}

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn gleam_compiled_round_trips() {
    assert_round_trips(GLEAM_BEAM, "cross_lang_calls_gleam");
}

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn bool_ops_round_trips() {
    assert_round_trips(BOOL_OPS_BEAM, "bool_ops");
}

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn case_if_round_trips() {
    assert_round_trips(CASE_IF_BEAM, "case_if");
}

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn guards_round_trips() {
    assert_round_trips(GUARDS_BEAM, "guards");
}

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn comprehensions_round_trips() {
    assert_round_trips(COMPREHENSIONS_BEAM, "comprehensions");
}

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn nested_round_trips() {
    assert_round_trips(NESTED_BEAM, "nested");
}

// ---------------------------------------------------------------------------
// Core helpers
// ---------------------------------------------------------------------------

fn assert_round_trips(beam: &[u8], desc: &str) {
    let source = parse_and_print(beam, desc);
    let result = probe_round_trip(&source, desc);
    assert_eq!(
        result, "ok",
        "round-trip failed for fixture `{desc}`: {result}\n\nPrinted source:\n{source}"
    );
}

fn parse_and_print(beam: &[u8], desc: &str) -> String {
    let parsed = ParsedBeam::parse(beam)
        .unwrap_or_else(|e| panic!("ParsedBeam::parse failed for `{desc}`: {e}"));
    let dbgi = parsed
        .dbgi()
        .unwrap_or_else(|| panic!("Dbgi chunk missing for `{desc}`"))
        .unwrap_or_else(|e| panic!("Dbgi chunk decode failed for `{desc}`: {e}"));
    let abstract_code = match dbgi {
        DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        other => panic!(
            "expected DebugInfo::Erlang for `{desc}`, got {other:?}. \
             Was the fixture compiled without +debug_info?"
        ),
    };
    let module = parse_forms(abstract_code)
        .unwrap_or_else(|e| panic!("parse_forms failed for `{desc}`: {e}"));
    print_module(&module)
}

fn probe_path() -> PathBuf {
    // CARGO_MANIFEST_DIR is set by cargo to the crate directory
    // (crates/rizer-erl-ast).  Walk up two levels to reach the workspace root.
    let ws_root = std::env::var("CARGO_MANIFEST_DIR")
        .map(|p| {
            PathBuf::from(p)
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .to_path_buf()
        })
        .unwrap_or_else(|_| PathBuf::from("."));
    ws_root.join("crates/xtask/oracles/erl-ast/round_trip_probe.erl")
}

/// Feed `source` through the round-trip probe and return the result token
/// (`ok` or `error:<reason>`).
fn probe_round_trip(source: &str, desc: &str) -> String {
    let probe = probe_path();
    let mut child = Command::new("escript")
        .arg(&probe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn escript (is it on PATH?)");

    let stdin = child.stdin.as_mut().expect("failed to open probe stdin");
    // Block format:
    //   <description>
    //   <source lines...>
    //   ===END===
    write!(stdin, "{desc}\n{source}\n===END===\n").expect("failed to write to probe stdin");
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("probe did not finish");
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!("probe exited non-zero for `{desc}`: {stderr}");
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix(desc)
            && let Some(result) = rest.strip_prefix('\t')
        {
            return result.to_owned();
        }
    }
    panic!("probe output did not contain expected description `{desc}`:\n{stdout}");
}
