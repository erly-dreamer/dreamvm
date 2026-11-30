// Real-fixture differential test: parse -> desugar -> instrument
// with a no-effect bump, then feed both original and rewritten source to the
// escript probe and assert the return values match.
//
// Availability-gated (NOT `#[ignore]`): self-skips via `escript_available()`
// when the BEAM toolchain (escript) is absent, and runs by default otherwise
// per `CONTRIBUTING.md` test discipline.
//
// The probe is at `crates/xtask/oracles/erl-rewrite/probe.erl`.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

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
fn nested_eval_returns_same() {
    run_realfixture(
        NESTED_BEAM,
        include_str!("../fixtures/nested.erl"),
        "eval",
        2,
        "[neg, 3]",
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

    assert_eq!(
        original_result, rewritten_result,
        "return values must match:\n  original:  {original_result}\n  rewritten: {rewritten_result}"
    );
}

/// Invoke the escript probe with a single block and return the result string.
fn probe_call(source: &str, entry_fn: &str, arity: u32, args: &str, desc: &str) -> String {
    let probe = probe_path();
    let mut child = otp_command("escript")
        .arg(&probe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn escript (is it on PATH?)");

    let stdin = child.stdin.as_mut().expect("failed to open stdin");
    // Block format:
    //   <description>
    //   <function>:<arity>
    //   <args_term>.
    //   ---SOURCE---
    //   <source>
    //   ===END===
    write!(
        stdin,
        "{desc}\n{entry_fn}:{arity}\n{args}.\n---SOURCE---\n{source}\n===END===\n"
    )
    .expect("failed to write to probe stdin");
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("probe did not finish");
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!("probe exited non-zero: {stderr}");
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    // Output line: "<desc>\t<result>"
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix(desc)
            && let Some(result) = rest.strip_prefix('\t')
        {
            return result.to_owned();
        }
    }
    panic!("probe output did not contain expected description `{desc}`:\n{stdout}");
}

/// A stream that ends inside a block must fail loudly, never read as a pass.
#[test]
fn probe_rejects_truncated_blocks() {
    if !escript_available() {
        return;
    }
    for (label, input) in [
        ("no end marker", "d\nf:0\n[]\n---SOURCE---\n-module(m).\n"),
        ("bad separator", "d\nf:0\n[]\nnot-a-separator\n"),
        ("cut header", "d\nf:0\n"),
    ] {
        let mut child = otp_command("escript")
            .arg(probe_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn escript");
        child
            .stdin
            .take()
            .expect("probe stdin")
            .write_all(input.as_bytes())
            .expect("write probe stdin");
        let output = child.wait_with_output().expect("probe did not finish");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{label}: probe accepted it");
        assert!(stderr.contains("probe framing error"), "{label}: {stderr}");
    }
}
