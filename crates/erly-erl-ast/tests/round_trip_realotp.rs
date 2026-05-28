// Round-trip-through-OTP property test for erly-erl-ast's pretty-printer.
//
// For each committed .beam fixture: parse the Dbgi chunk via erly-beam-format,
// parse to Module via erly_erl_ast::parse_forms, pretty-print via
// erly_erl_ast::print_module, then feed the printed source through the
// round_trip_probe.erl escript.  The probe compiles the source, extracts
// abstract_code from the resulting BEAM, and returns it as ETF hex.
//
// The test then decodes the ETF hex, parses the form list into a Module,
// and compares it to the original Module under the equivalence relation
// defined in docs/crates/erly-erl-ast.md and print.rs:1-9:
//
//   Anno-erased AST + literal canonicalisation + parenthesisation-ignored.
//
// Specifically:
//   - Every Anno is replaced with Anno::default() before comparison.
//     The pretty-printer emits no line numbers; OTP assigns its own on
//     recompile, so the line values will differ.
//   - Cons chains of Integer codepoints terminated by Nil are normalised
//     to Expr::String.  The printer emits non-ASCII String literals as
//     integer lists ([C1, C2, ...]) which OTP recompiles to Cons chains.
//     Canonical form is Expr::String so both sides unify.
//   - Form::File paths are normalised to basename only.  The probe's
//     normalise_file_attrs does this on the ETF before sending it back;
//     we do the same to the original Module so both sides carry just the
//     filename without its directory prefix.
//
// Availability-gated (NOT `#[ignore]`): each test self-skips via
// `escript_available()` when the BEAM toolchain is absent, and runs by default
// otherwise -- per `docs/stewardship/test-discipline.md` ("Live tests run by
// default"). `print_module` is load-bearing for the erly-cover-blocking form-patch
// path (which recompiles its output on real peers), so its OTP-compile fidelity
// must be checked in the standard gate, not left ignored.
//
// The probe lives at:
//   crates/xtask/oracles/erl-ast/round_trip_probe.erl

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use erly_beam_format::{DebugInfo, ParsedBeam};
use erly_erl_ast::{Module, for_equivalence, parse_forms, print_module};
use erly_etf::decode_with_prefix;

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

// From erly-symbols (used by the existing realfixture.rs tests).
static TEST_SIMPLE_BEAM: &[u8] =
    include_bytes!("../../erly-symbols/tests/fixtures/test_simple.beam");
static GLEAM_BEAM: &[u8] =
    include_bytes!("../../erly-symbols/tests/fixtures/cross_lang_calls_gleam.beam");

// From erly-erl-rewrite -- these exercise the constructs the clause-separator
// bug (case/if/receive/try/maybe) and the spurious `when`-prefix bug touched.
static BOOL_OPS_BEAM: &[u8] = include_bytes!("../../erly-erl-rewrite/tests/fixtures/bool_ops.beam");
static CASE_IF_BEAM: &[u8] = include_bytes!("../../erly-erl-rewrite/tests/fixtures/case_if.beam");
static GUARDS_BEAM: &[u8] = include_bytes!("../../erly-erl-rewrite/tests/fixtures/guards.beam");
static COMPREHENSIONS_BEAM: &[u8] =
    include_bytes!("../../erly-erl-rewrite/tests/fixtures/comprehensions.beam");
static NESTED_BEAM: &[u8] = include_bytes!("../../erly-erl-rewrite/tests/fixtures/nested.beam");

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn test_simple_round_trips() {
    assert_round_trips(TEST_SIMPLE_BEAM, "test_simple");
}

#[test]
fn gleam_compiled_round_trips() {
    assert_round_trips(GLEAM_BEAM, "cross_lang_calls_gleam");
}

#[test]
fn bool_ops_round_trips() {
    assert_round_trips(BOOL_OPS_BEAM, "bool_ops");
}

#[test]
fn case_if_round_trips() {
    assert_round_trips(CASE_IF_BEAM, "case_if");
}

#[test]
fn guards_round_trips() {
    assert_round_trips(GUARDS_BEAM, "guards");
}

#[test]
fn comprehensions_round_trips() {
    assert_round_trips(COMPREHENSIONS_BEAM, "comprehensions");
}

#[test]
fn nested_round_trips() {
    assert_round_trips(NESTED_BEAM, "nested");
}

// ---------------------------------------------------------------------------
// Core helpers
// ---------------------------------------------------------------------------

/// Self-skip guard: `escript` (the BEAM toolchain) must be on PATH. Returns
/// `false` when the binary is absent so the test returns early instead of
/// failing in a toolchain-less environment.
fn escript_available() -> bool {
    let available = otp_command("escript")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok();
    if !available && matrix_row_required() {
        panic!("escript unavailable for selected OTP row");
    }
    available
}

fn otp_command(program: &str) -> Command {
    match std::env::var("ERLY_OTP_VERSION") {
        Ok(version) if !version.trim().is_empty() => {
            let mut cmd = Command::new("mise");
            cmd.arg("exec")
                .arg(format!("erlang@{}", version.trim()))
                .arg("--")
                .arg(program);
            cmd
        }
        _ => Command::new(program),
    }
}

fn matrix_row_required() -> bool {
    std::env::var("ERLY_OTP_VERSION")
        .ok()
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

fn assert_round_trips(beam: &[u8], desc: &str) {
    if !escript_available() {
        return;
    }
    let (original_module, source) = parse_and_print(beam, desc);

    let (status, etf_hex) = probe_round_trip(&source, desc);
    assert_eq!(
        status, "ok",
        "round-trip compilation failed for fixture `{desc}`: {status}\n\nPrinted source:\n{source}"
    );

    let etf_bytes = hex_decode(&etf_hex);
    let forms_term = decode_with_prefix(&etf_bytes)
        .unwrap_or_else(|e| panic!("ETF decode failed for `{desc}`: {e}\netf_hex: {etf_hex}"));
    let recompiled_module = parse_forms(forms_term).unwrap_or_else(|e| {
        panic!("parse_forms on recompiled abstract_code failed for `{desc}`: {e}")
    });

    let orig_norm = for_equivalence(original_module);
    let recompiled_norm = for_equivalence(recompiled_module);

    assert_eq!(
        orig_norm, recompiled_norm,
        "structural equivalence check failed for fixture `{desc}`.\n\
         Original (normalised):\n{orig_norm:#?}\n\n\
         Recompiled (normalised):\n{recompiled_norm:#?}\n\nPrinted source:\n{source}"
    );
}

fn parse_and_print(beam: &[u8], desc: &str) -> (Module, String) {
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
    let source = print_module(&module);
    (module, source)
}

fn probe_path() -> PathBuf {
    // CARGO_MANIFEST_DIR is set by cargo to the crate directory
    // (crates/erly-erl-ast).  Walk up two levels to reach the workspace root.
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

/// Feed `source` through the round-trip probe and return `(status, etf_hex)`.
///
/// On success, status is `"ok"` and etf_hex is the hex-encoded ETF of the
/// recompiled abstract_code (with -file paths normalised to basenames).
/// On failure, status is `"error:<reason>"` and etf_hex is empty.
fn probe_round_trip(source: &str, desc: &str) -> (String, String) {
    let probe = probe_path();
    let mut child = otp_command("escript")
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
            && let Some(tab_rest) = rest.strip_prefix('\t')
        {
            // tab_rest is one of:
            //   "ok\t<etf_hex>"
            //   "error:<reason>"
            if let Some(etf_hex) = tab_rest.strip_prefix("ok\t") {
                return ("ok".to_owned(), etf_hex.to_owned());
            } else {
                return (tab_rest.to_owned(), String::new());
            }
        }
    }
    panic!("probe output did not contain expected description `{desc}`:\n{stdout}");
}

/// Decode a hex string into raw bytes.
fn hex_decode(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "odd hex string length in probe output"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex digit in probe output"))
        .collect()
}
