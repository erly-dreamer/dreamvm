// Real-fixture differential test: parse -> desugar -> instrument
// with a no-effect bump, then feed both original and rewritten source to the
// escript probe and assert the return values match.
//
// Availability-gated (NOT `#[ignore]`): self-skips via `escript_available()`
// when the BEAM toolchain (escript) is absent, and runs by default otherwise
// per `CONTRIBUTING.md` test discipline.
//
// The probe is at `crates/xtask/oracles/erl-rewrite/probe.erl`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use erly_beam::{DebugInfo, ParsedBeam};
use erly_symbols::Atom;
use erly_syntax::erl_ast::{Module, parse_forms, print_module};
use erly_syntax::erl_rewrite::{
    BumpArgsTemplate, BumpCall, DesugarBooleanOps, Instrument, InstrumentSite, Pass,
};

// ---------------------------------------------------------------------------
// Fixture pairs: (beam_bytes, original_source, entry_fn, arity, args_term)
// ---------------------------------------------------------------------------

static BOOL_OPS_BEAM: &[u8] = include_bytes!("../fixtures/bool_ops.beam");
static CASE_IF_BEAM: &[u8] = include_bytes!("../fixtures/case_if.beam");
static NESTED_BEAM: &[u8] = include_bytes!("../fixtures/nested.beam");

// ---------------------------------------------------------------------------
// Test cases
// ---------------------------------------------------------------------------

#[test]
fn bool_ops_rewritten_returns_same_values() {
    // bool_ops:all_true() -> true andalso true -> true
    run_realfixture(
        BOOL_OPS_BEAM,
        include_str!("../fixtures/bool_ops.erl"),
        "all_true",
        0,
        "[]",
    );
}

#[test]
fn case_if_classify_returns_same() {
    run_realfixture(
        CASE_IF_BEAM,
        include_str!("../fixtures/case_if.erl"),
        "classify",
        1,
        "[0]",
    );
}

#[test]
fn case_if_signum_returns_same() {
    run_realfixture(
        CASE_IF_BEAM,
        include_str!("../fixtures/case_if.erl"),
        "signum",
        1,
        "[5]",
    );
}

#[test]
fn nested_eval_neg_returns_same() {
    run_realfixture(
        NESTED_BEAM,
        include_str!("../fixtures/nested.erl"),
        "eval",
        2,
        "[neg, 3]",
    );
}

#[test]
fn nested_eval_pos_returns_same() {
    // The pos branch carries the nested `if`: with a non-positive Y the
    // guard arm fails and the fallback `true -> false` returns.
    run_realfixture(
        NESTED_BEAM,
        include_str!("../fixtures/nested.erl"),
        "eval",
        2,
        "[pos, -1]",
    );
}

// EveryBranch differential: the Move-A rewrite instruments more sites
// (nested branches included). The no-effect bump must leave return values
// unchanged for the larger instrumented output too.

#[test]
fn case_if_classify_every_branch_returns_same() {
    run_realfixture_with(
        CASE_IF_BEAM,
        include_str!("../fixtures/case_if.erl"),
        "classify",
        1,
        "[0]",
        InstrumentSite::EveryBranch,
    );
}

#[test]
fn nested_eval_every_branch_returns_same() {
    run_realfixture_with(
        NESTED_BEAM,
        include_str!("../fixtures/nested.erl"),
        "eval",
        2,
        "[neg, 3]",
        InstrumentSite::EveryBranch,
    );
}

// ---------------------------------------------------------------------------
// Core helper
// ---------------------------------------------------------------------------

fn load_module(beam: &[u8]) -> Module {
    let parsed = ParsedBeam::parse(beam).expect("ParsedBeam::parse");
    let dbgi = parsed
        .dbgi()
        .expect("Dbgi chunk missing")
        .expect("Dbgi chunk decode");
    let abstract_code = match dbgi {
        DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        other => panic!("unexpected Dbgi variant: {other:?}"),
    };
    parse_forms(abstract_code).expect("parse_forms")
}

fn rewrite_module_with(module: Module, site: InstrumentSite) -> Module {
    // Pipeline: desugar -> instrument with no-effect bump.
    let desugared = DesugarBooleanOps::default().run(module).unwrap();

    // Use `erlang:'+'(0, 0)` as the bump: no side effect, valid in any context.
    Instrument {
        bump_call: BumpCall {
            module: "erlang".parse::<Atom>().unwrap(),
            function: "+".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::Custom(std::sync::Arc::new(|_ctx| {
                vec![
                    erly_syntax::erl_ast::Expr::Integer {
                        value: 0,
                        anno: erly_syntax::erl_ast::Anno::new(0),
                    },
                    erly_syntax::erl_ast::Expr::Integer {
                        value: 0,
                        anno: erly_syntax::erl_ast::Anno::new(0),
                    },
                ]
            })),
        },
        sites: vec![site],
    }
    .run(desugared)
    .unwrap()
}

fn probe_path() -> PathBuf {
    // Locate the probe relative to the workspace root.
    // The test binary's working directory is the workspace root during `cargo test`.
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
    ws_root.join("crates/xtask/oracles/erl-rewrite/probe.erl")
}

/// Run both `original_source` and `rewritten_source` through the probe and
/// assert the results for `entry_fn/arity(args)` match.
/// Self-skip guard: `escript` (the BEAM toolchain) must be on PATH. Returns
/// `false` when absent so the test returns early instead of failing. Keeps the
/// realfixture differential (rewrite -> print -> escript-compile -> run) in the
/// standard gate when the toolchain is present, per test-discipline.md.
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

fn run_realfixture(beam: &[u8], original_source: &str, entry_fn: &str, arity: u32, args: &str) {
    run_realfixture_with(
        beam,
        original_source,
        entry_fn,
        arity,
        args,
        InstrumentSite::EveryClauseBody,
    );
}

fn run_realfixture_with(
    beam: &[u8],
    original_source: &str,
    entry_fn: &str,
    arity: u32,
    args: &str,
    site: InstrumentSite,
) {
    if !escript_available() {
        return;
    }
    let module = load_module(beam);
    let rewritten = rewrite_module_with(module, site);
    let rewritten_source = print_module(&rewritten);

    let original_result = probe_call(original_source, entry_fn, arity, args, "original");
    let rewritten_result = probe_call(&rewritten_source, entry_fn, arity, args, "rewritten");

    let original_value = require_return_row(&original_result, "original", entry_fn, arity);
    let rewritten_value = require_return_row(&rewritten_result, "rewritten", entry_fn, arity);

    assert_eq!(
        original_value, rewritten_value,
        "return values must match:\n  original:  {original_value}\n  rewritten: {rewritten_value}"
    );
}

/// Require a probe row that reports an actual return (`ok:<term>`).
///
/// The fixtures all call total functions with valid arguments, so both
/// legs must produce return rows. An `error:` row (compile failure, load
/// failure, or call exception), a `load_error:` row, or any other
/// non-return payload fails the leg outright: matching error strings are
/// not return parity, or two identically-broken legs would pass. Returns
/// the carried term text.
fn require_return_row<'a>(payload: &'a str, label: &str, entry_fn: &str, arity: u32) -> &'a str {
    assert!(
        payload.starts_with("ok:"),
        "{label} leg of {entry_fn}/{arity} did not return a value: {payload}"
    );
    &payload["ok:".len()..]
}

/// Wall-clock bound for one escript probe run. A healthy run compiles and
/// calls the fixture in well under a second; the bound exists so a wedged
/// probe is killed with a leg-specific diagnostic instead of running to
/// nextest's process-group termination.
const PROBE_DEADLINE: Duration = Duration::from_secs(30);

/// A fresh scratch directory to hand the probe as `TMPDIR`; the probe must
/// leave it empty on exit.
fn scratch_dir(label: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("erly-rewrite-probe-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

/// Run the probe over raw stdin text with its scratch root under `tmp`,
/// bounded by the workspace process-group waiter.
fn run_probe(input: &str, tmp: &Path) -> dreamvm_test_toolchain::Run {
    let mut command = otp_command("escript");
    command
        .arg(probe_path())
        .env("TMPDIR", tmp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child =
        dreamvm_test_toolchain::spawn_bounded_with_input(&mut command, input.as_bytes());
    child.close_stdin();
    child.wait(PROBE_DEADLINE)
}

fn assert_scratch_empty(tmp: &Path, label: &str) {
    let left: Vec<_> = std::fs::read_dir(tmp)
        .expect("read scratch dir")
        .map(|entry| entry.expect("scratch entry").file_name())
        .collect();
    assert!(left.is_empty(), "{label}: probe left {left:?} behind");
    let _ = std::fs::remove_dir(tmp);
}

/// Invoke the escript probe with a single block and return the result string.
fn probe_call(source: &str, entry_fn: &str, arity: u32, args: &str, desc: &str) -> String {
    // Block format:
    //   <description>
    //   <function>:<arity>
    //   <args_term>.
    //   ---SOURCE---
    //   <source>
    //   ===END===
    let tmp = scratch_dir("call");
    let output = run_probe(
        &format!("{desc}\n{entry_fn}:{arity}\n{args}.\n---SOURCE---\n{source}\n===END===\n"),
        &tmp,
    );
    assert_scratch_empty(&tmp, "probe_call");
    if !output.status.success() {
        panic!("probe exited non-zero: {}", output.stderr);
    }

    let stdout = &output.stdout;
    // Output line: "<desc>\tok:<term with ~w>"
    find_row(stdout, desc)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            panic!("probe output did not contain a complete row for `{desc}`:\n{stdout}")
        })
}

/// Scan newline-terminated rows for `<desc>\t<payload>`.
///
/// A row must be newline-terminated: the bounded runner retains at most
/// 16 MiB per stream, and an over-long row loses its tail and its
/// terminator together, so an unterminated matching fragment is a
/// truncated row that must not be compared as a value.
fn find_row<'a>(stdout: &'a str, desc: &str) -> Option<&'a str> {
    for terminated in stdout.split_inclusive('\n') {
        let Some(line) = terminated.strip_suffix('\n') else {
            continue;
        };
        if let Some(rest) = line.strip_prefix(desc)
            && let Some(payload) = rest.strip_prefix('\t')
        {
            return Some(payload);
        }
    }
    None
}

#[cfg(test)]
mod find_row_tests {
    use super::find_row;

    #[test]
    fn complete_rows_are_matched_and_truncated_rows_are_rejected() {
        let complete = "noise\noriginal\tok:[1,2,3]\nrewritten\tok:[1,2,3]\n";
        assert_eq!(find_row(complete, "original"), Some("ok:[1,2,3]"));
        assert_eq!(find_row(complete, "rewritten"), Some("ok:[1,2,3]"));
        assert_eq!(find_row(complete, "absent"), None);
        // An over-long row loses its terminator with its tail; the scan
        // must not hand the fragment back as a comparable row.
        let truncated = "original\tok:[1,2,3";
        assert_eq!(find_row(truncated, "original"), None);
    }
}

const VALID_SOURCE: &str = "-module(m).\n-export([f/0]).\nf() -> 1.\n";

/// A stream that is malformed must fail loudly and leave no scratch behind.
#[test]
fn probe_rejects_malformed_streams() {
    if !escript_available() {
        return;
    }
    let bad_separator = format!("d\nf:0\n[]\nnot-a-separator\n{VALID_SOURCE}===END===\n");
    for (label, input, expected) in [
        (
            "no end marker",
            "d\nf:0\n[]\n---SOURCE---\n-module(m).\n".to_owned(),
            "has no ===END=== line",
        ),
        ("bad separator", bad_separator, "expected ---SOURCE---"),
        (
            "cut header",
            "d\nf:0\n".to_owned(),
            "ends before its args term line",
        ),
    ] {
        let tmp = scratch_dir("malformed");
        let output = run_probe(&input, &tmp);
        let stderr = &output.stderr;
        assert!(!output.status.success(), "{label}: probe accepted it");
        assert!(stderr.contains("probe framing error"), "{label}: {stderr}");
        assert!(stderr.contains(expected), "{label}: {stderr}");
        assert_scratch_empty(&tmp, label);
    }
}

/// A bad block yields its own error row and later blocks still run.
#[test]
fn probe_rows_survive_bad_blocks() {
    if !escript_available() {
        return;
    }
    let on_load_fails = "-module(m).\n-export([f/0]).\n-on_load(init/0).\n\
                         init() -> {error, intentional}.\nf() -> 1.\n";
    let input = format!(
        "empty\nf:0\n\n---SOURCE---\n{VALID_SOURCE}===END===\n\
         unloadable\nf:0\n[].\n---SOURCE---\n{on_load_fails}===END===\n\
         valid\nf:0\n[].\n---SOURCE---\n{VALID_SOURCE}===END===\n"
    );
    let tmp = scratch_dir("rows");
    let output = run_probe(&input, &tmp);
    assert!(output.status.success(), "{}", output.stderr);
    let stdout = &output.stdout;
    // OTP also logs the failed on_load callback to stdout; result rows have a tab.
    let rows: Vec<&str> = stdout.lines().filter(|line| line.contains('\t')).collect();
    assert_eq!(rows.len(), 3, "{stdout}");
    assert_eq!(rows[0], "empty\terror:parse_args:empty args term");
    assert!(rows[1].starts_with("unloadable\tload_error:"), "{stdout}");
    assert_eq!(rows[2], "valid\tok:1");
    assert_scratch_empty(&tmp, "normal exit");
}

/// Two different long returns must produce distinct rows: `~w` renders a
/// term on one line, so a consumer that reads one line per block compares
/// the whole value. The pre-`~w` probe printed with `~p`, whose wrapped
/// first line is identical for `lists:seq(1, 80) ++ [81]` and the same
/// list ending in `99`.
#[test]
fn probe_rows_distinguish_long_returns() {
    if !escript_available() {
        return;
    }
    let long_list =
        |last: u32| format!("-module(m).\n-export([f/0]).\nf() -> lists:seq(1, 80) ++ [{last}].\n");
    let first = probe_call(&long_list(81), "f", 0, "[]", "original");
    let second = probe_call(&long_list(99), "f", 0, "[]", "rewritten");
    assert!(
        first.starts_with("ok:") && second.starts_with("ok:"),
        "both legs must return: {first} | {second}"
    );
    assert_ne!(
        first, second,
        "two different 81-element returns must not share one row"
    );
    // The full values are present on the row, not just their first
    // wrapped fragment.
    assert!(
        first.ends_with(",81]"),
        "row must carry the whole value: {first}"
    );
    assert!(
        second.ends_with(",99]"),
        "row must carry the whole value: {second}"
    );
}

/// An error row names its class and reason and is not shaped like a
/// return row, so the parity check's `ok:` requirement rejects it even
/// when both legs fail identically.
#[test]
fn probe_error_rows_are_not_return_parity() {
    if !escript_available() {
        return;
    }
    let boom = "-module(m).\n-export([f/0]).\nf() -> erlang:error(intentional).\n";
    let original = probe_call(boom, "f", 0, "[]", "original");
    let rewritten = probe_call(boom, "f", 0, "[]", "rewritten");
    // Identical failing legs produce identical error rows; the rows must
    // still be rejected as non-returns.
    assert_eq!(original, rewritten, "identical failures produce equal rows");
    for payload in [&original, &rewritten] {
        assert!(
            !payload.starts_with("ok:"),
            "an exception is not a return row: {payload}"
        );
        assert!(
            payload.starts_with("error:error:intentional"),
            "the row must name the raised exception: {payload}"
        );
        let rejected = std::panic::catch_unwind(|| {
            require_return_row(payload, "original", "f", 0);
        });
        assert!(
            rejected.is_err(),
            "require_return_row must reject an error row: {payload}"
        );
    }
}
