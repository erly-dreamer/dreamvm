#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Opcode shapes the source compiler does not emit, or no longer emits,
//! replayed on `dreamvm-core-exec` (Interpreter) and `dreamvm-core-jit`
//! (Cranelift JIT) against pinned OTP 29 (`ADR 0008`).
//!
//! The sources under `tests/opcode_shapes/` are compiled at test time by the
//! pinned `erlc` (the `.S` files are hand-assembled BEAM assembly), so the
//! bytecode comes from the oracle toolchain. Each case is evaluated live on
//! pinned OTP, its printed outcome is parsed into a term, and both of DREAM's
//! engines must produce that same outcome:
//!
//! - `comparison_bif_sites.S`: every legal native-dispatch site (`bif`,
//!   `gc_bif`, external call, and guard test) of `==`, `/=`, `=:=`, `=/=`,
//!   `<`, `>`, `=<` and `>=`;
//! - `get_map_elements_sequential.S` and `get_map_elements_wide.S`: the
//!   multi-pair `get_map_elements` form (sequential publication, partial
//!   writes on a late miss, destination aliasing, 64-key fan-out);
//! - `put_record_test.erl`: the OTP 29 `put_record` opcode that builds and
//!   updates native records.

#[path = "common/micro_oracle_harness.rs"]
mod micro_oracle_harness;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::output_bounded;
use erly_etf::Term;
use erly_symbols::Atom;
use micro_oracle_harness::{DualExecOutcome, MicroCoreHarness, parse_term_notation};

fn shapes_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/opcode_shapes")
}

fn atom(name: &str) -> Term {
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("valid UTF-8 atom"))
}

/// The outcome in the `{value, V}` / `{exception, Class, Reason}` shape the
/// OTP-side probe prints.
fn outcome_term(outcome: DualExecOutcome) -> Term {
    match outcome {
        DualExecOutcome::Value(value) => Term::Tuple(vec![atom("value"), value]),
        DualExecOutcome::Exception { class, reason } => {
            Term::Tuple(vec![atom("exception"), atom(&class), reason])
        }
        DualExecOutcome::Exited(reason) => {
            panic!("unexpected exit by signal with reason {reason:?}")
        }
        DualExecOutcome::Fault(code) => {
            panic!("unexpected execution fault {code}")
        }
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "dreamvm-opcode-shapes-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create scratch dir");
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn otp() -> dreamvm_test::toolchain::OtpInstallation {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    otp
}

/// Compile `source` (an `.erl` or `.S` file) into `out_dir` with the pinned `erlc`.
fn erlc(source: &Path, out_dir: &Path) -> Vec<u8> {
    let otp = otp();
    let output = output_bounded(
        Command::new(otp.executable("erlc").expect("erlc executable"))
            .arg("-o")
            .arg(out_dir)
            .arg(source),
        Duration::from_secs(20),
    );
    assert!(
        output.status.success(),
        "erlc {} failed: {}{}",
        source.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .expect("source stem");
    std::fs::read(out_dir.join(format!("{stem}.beam"))).expect("read compiled beam")
}

/// Evaluate `Module:Function(Args...)` for every case on pinned OTP and return
/// the printed outcomes as terms.
fn otp_outcomes(module: &str, code_dir: &Path, cases: &[(String, String)]) -> Vec<Term> {
    let otp = otp();
    let case_list = cases
        .iter()
        .map(|(function, args)| format!("{{{function}, {args}}}"))
        .collect::<Vec<_>>()
        .join(", ");
    let eval = format!(
        "lists:foreach(fun({{F, A}}) -> \
            R = try {{value, apply({module}, F, A)}} catch C:E -> {{exception, C, E}} end, \
            io:format(\"~0p~n\", [R]) end, [{case_list}]), halt(0)."
    );
    let mut cmd = Command::new(otp.executable("erl").expect("erl executable"));
    // A case may let a spawned child crash; its error report must not mix with the outcomes.
    cmd.args([
        "+S",
        "2:2",
        "-noshell",
        "-kernel",
        "logger_level",
        "none",
        "-pa",
    ]);
    cmd.arg(code_dir);
    cmd.args(["-eval", &eval]);
    let out = output_bounded(&mut cmd, Duration::from_secs(60));
    assert!(
        out.status.success(),
        "pinned OTP probe failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let terms: Vec<Term> = text
        .lines()
        .map(|line| {
            parse_term_notation(line)
                .unwrap_or_else(|e| panic!("cannot parse OTP outcome {line:?}: {e}"))
        })
        .collect();
    assert_eq!(
        terms.len(),
        cases.len(),
        "pinned OTP printed {} outcomes for {} cases:\n{text}",
        terms.len(),
        cases.len()
    );
    terms
}

/// Run every case on both engines (the harness asserts they agree and that the
/// module entered the JIT) and compare with pinned OTP.
fn assert_matches_otp(module: &str, source_file: &str, cases: &[(String, String)]) {
    assert_modules_match_otp(module, &[(module, source_file)], cases);
}

/// As [`assert_matches_otp`] for `module` and the companion modules it calls.
fn assert_modules_match_otp(module: &str, sources: &[(&str, &str)], cases: &[(String, String)]) {
    let scratch = Scratch::new(module);
    let beams: Vec<(&str, Vec<u8>)> = sources
        .iter()
        .map(|(name, file)| (*name, erlc(&shapes_dir().join(file), &scratch.0)))
        .collect();
    let expected = otp_outcomes(module, &scratch.0, cases);

    let mut harness = MicroCoreHarness::new();
    for (name, beam) in &beams {
        harness.load_beam_bytes(beam, name);
    }
    for ((function, args), want) in cases.iter().zip(expected) {
        let arg_terms = match &parse_term_notation(args).expect("parse case arguments") {
            Term::Nil => Vec::new(),
            Term::List { elements, .. } => elements.clone(),
            other => panic!("arguments must be a list, got {other:?}"),
        };
        let got = outcome_term(harness.call_dual(module, function, &arg_terms, true));
        assert_eq!(
            got, want,
            "{module}:{function}({args}) diverges from pinned OTP"
        );
    }
}

fn case(function: &str, args: &str) -> (String, String) {
    (function.to_string(), format!("[{args}]"))
}

#[test]
fn comparison_dispatch_sites_match_otp29() {
    let source = std::fs::read_to_string(shapes_dir().join("comparison_bif_sites.S"))
        .expect("read comparison_bif_sites.S");
    let exports = source
        .lines()
        .find(|l| l.starts_with("{exports,"))
        .expect("exports line");
    let functions: Vec<(String, usize)> = exports
        .split('{')
        .filter_map(|part| {
            let (name, rest) = part.split_once(',')?;
            let arity = rest
                .trim_end_matches(['}', ']', '.', ',', ' '])
                .parse()
                .ok()?;
            Some((name.to_string(), arity))
        })
        .collect();
    assert!(functions.len() >= 38, "parsed exports: {functions:?}");

    let pairs = [
        "1, 2",
        "2, 1",
        "1, 1",
        "1, 1.0",
        "1.0, 1",
        "a, b",
        "b, a",
        "a, a",
        "{a}, {b}",
        "[1], [2]",
        "[], []",
        "<<\"a\">>, <<\"b\">>",
        "1, a",
        "a, 1",
        "#{a => 1}, #{a => 2}",
    ];
    let singles = ["0", "1", "2", "a", "{x}", "1.0", "[]", "#{}"];
    let mut cases = Vec::new();
    for (name, arity) in &functions {
        match arity {
            1 => cases.extend(singles.iter().map(|a| case(name, a))),
            2 => cases.extend(pairs.iter().map(|a| case(name, a))),
            other => panic!("unexpected arity {other} for {name}"),
        }
    }
    assert_matches_otp("comparison_bif_sites", "comparison_bif_sites.S", &cases);
}

fn map64(skip: Option<usize>) -> String {
    let entries = (0..64)
        .filter(|k| Some(*k) != skip)
        .map(|k| format!("{k} => {}", k + 1))
        .collect::<Vec<_>>()
        .join(", ");
    format!("#{{{entries}}}")
}

#[test]
fn sequential_get_map_elements_matches_otp29() {
    let cases = vec![
        case("success", "#{a => 1, b => 2}"),
        case("success", "#{a => 1, b => 2, c => 3}"),
        case("success", "#{a => 1}"),
        case("success", "not_a_map"),
        case("xy_alias", "#{a => 1, b => 2}"),
        case("xy_alias", "#{a => x, b => y}"),
        case("xy_alias", "#{a => 1}"),
        case("xy_alias", "[]"),
    ];
    assert_matches_otp(
        "get_map_elements_sequential",
        "get_map_elements_sequential.S",
        &cases,
    );
}

/// On a miss part-way through a multi-pair `get_map_elements`, the destinations of the
/// keys found before it are already written.
#[test]
fn partial_get_map_elements_publication_matches_otp29() {
    let cases = vec![
        case("partial_miss", "#{a => 1}, sentinel"),
        case("partial_miss", "#{a => 1, missing => 2}, sentinel"),
        case("partial_miss", "#{}, sentinel"),
    ];
    assert_matches_otp(
        "get_map_elements_sequential",
        "get_map_elements_sequential.S",
        &cases,
    );
}

/// A 64-key `get_map_elements` whose destinations reach `X64`.
#[test]
fn wide_get_map_elements_matches_otp29() {
    let full = map64(None);
    let missing_last = map64(Some(63));
    let cases = vec![
        case("wide_values", &full),
        case("wide_values", &missing_last),
        case("wide_values", "not_a_map"),
        case("wide_alias", &full),
        case("wide_alias", &missing_last),
        case("wide_late_miss", &format!("{missing_last}, sentinel")),
        case("wide_late_miss", &format!("{full}, sentinel")),
        case("wide_repeat", &format!("{full}, 3")),
        case("single_repeat", &format!("{full}, 3")),
    ];
    assert_matches_otp("get_map_elements_wide", "get_map_elements_wide.S", &cases);
}

#[test]
fn put_record_construction_and_update_match_otp29() {
    let cases = vec![
        case("fields", "1, 2"),
        case("fields", "a, [b]"),
        case("roundtrip", "1, 2, 10, 20"),
        case("roundtrip", "x, y, y, x"),
        case("roundtrip", "{a}, <<\"b\">>, 1.5, []"),
        case("is_point", "1, 2"),
    ];
    assert_matches_otp("put_record_test", "put_record_test.erl", &cases);
}

/// Functions of arity 100 (argument passing, local and remote calls), and `apply`,
/// `spawn` and `hibernate` beyond the 255-argument limit.
#[test]
fn arity_above_the_x_register_file_matches_otp29() {
    let ones: Vec<String> = (1..=100).map(|n| n.to_string()).collect();
    let args = ones.join(", ");
    let cases = vec![
        case("sum", &args),
        case("pass", &args),
        case("last", &args),
        case("call_through", ""),
        case("apply_beyond_max_arg", "255"),
        case("apply_beyond_max_arg", "256"),
        case("apply_beyond_max_arg", "1022"),
        case("apply_beyond_max_arg", "1023"),
        case("apply_beyond_max_arg", "1024"),
        case("spawn_beyond_max_arg", "monitor, 3"),
        case("spawn_beyond_max_arg", "monitor, 256"),
        case("spawn_beyond_max_arg", "monitor, 1100"),
        case("spawn_beyond_max_arg", "opt_monitor, 300"),
        case("spawn_beyond_max_arg", "link, 300"),
        case("spawn_beyond_max_arg", "plain, 300"),
        case("spawn_undef_reason", ""),
        case("hibernate_beyond_max_arg", "3"),
        case("hibernate_beyond_max_arg", "256"),
        case("hibernate_beyond_max_arg", "257"),
    ];
    assert_matches_otp("high_arity", "high_arity.erl", &cases);
}

const ASCENDING: &str = "[{1, a}, {2, b}, {3, c}, {4, d}]";

#[test]
fn jit_tuple_in_y_register_shapes_match_otp29() {
    let cases = vec![
        case("firstsum", ASCENDING),
        case("firstsum", "[]"),
        case("pairbuild", "[1, 2, 3, 4]"),
        case("pairbuild", "[]"),
        case("nest", "[a, b, c]"),
        case("keywalk", "[{1, a}, x, {2, b}, {3}, [], {4, c}]"),
        case("keywalk", "[]"),
    ];
    assert_matches_otp("jit_ytuple", "jit_ytuple.erl", &cases);
}

#[test]
fn jit_never_returning_call_out_shapes_match_otp29() {
    let cases = vec![
        case("sum_pos", "[1, 2, 3]"),
        case("sum_pos", "[1, -2, 3]"),
        case("sum_pos", "[]"),
        case("sum_pos", "[1 | improper]"),
        case("prod", "[]"),
        case("prod", "[7]"),
        case("prod", "[2, 3, 4]"),
        case("lc_double", "[1, 2, 3]"),
        case("lc_double", "[1 | tail]"),
        case("lc_double", "not_a_list"),
    ];
    assert_matches_otp("jit_error_tail", "jit_error_tail.erl", &cases);
}

#[test]
fn jit_small_multiply_boundaries_match_otp29() {
    let cases = vec![
        case("scale", "3, 5"),
        case("scale", "40, 1"),
        case("scale", "70, 1"),
        case("double", "58, 1"),
        case("double", "59, 1"),
        case("double", "62, 1"),
        case("double", "70, -1"),
        case("square", "1, 134217728"),
        case("square", "1, 3037000500"),
        case("square", "1, -3037000500"),
        case("square", "2, 4294967296"),
        case("scale", "2, a"),
    ];
    assert_matches_otp("jit_small_multiply", "jit_small_multiply.erl", &cases);
}

#[test]
fn jit_nested_external_recursion_matches_otp29() {
    let cases = vec![
        case("entry", "0"),
        case("entry", "1"),
        case("entry", "1000"),
        case("entry", "20000"),
        case("entry", "-1"),
    ];
    assert_modules_match_otp(
        "jit_nested_external_drv",
        &[
            ("jit_nested_external_a", "jit_nested_external_a.erl"),
            ("jit_nested_external_b", "jit_nested_external_b.erl"),
            ("jit_nested_external_drv", "jit_nested_external_drv.erl"),
        ],
        &cases,
    );
}

#[test]
fn jit_external_call_chain_matches_otp29() {
    let cases = vec![
        case("run", "1"),
        case("run", "500"),
        case("entry", "5"),
        case("entry", "a"),
        case("run", "a"),
    ];
    assert_modules_match_otp(
        "jit_callext_native_drv",
        &[
            ("jit_callext_b", "jit_callext_b.erl"),
            ("jit_callext_native_a", "jit_callext_native_a.erl"),
            ("jit_callext_native_drv", "jit_callext_native_drv.erl"),
        ],
        &cases,
    );
    assert_modules_match_otp(
        "jit_callext_a",
        &[
            ("jit_callext_b", "jit_callext_b.erl"),
            ("jit_callext_a", "jit_callext_a.erl"),
        ],
        &[
            case("run", "0, 7"),
            case("run", "100, 0"),
            case("run", "100, a"),
        ],
    );
}

#[test]
fn jit_recursion_callout_with_argument_staging_matches_otp29() {
    let cases = vec![
        case("run", "0"),
        case("run", "3"),
        case("run", "200"),
        case("warm", "50"),
        case("run", "200"),
    ];
    assert_modules_match_otp(
        "jit_recursion_callout_ext",
        &[
            (
                "jit_recursion_callout_leaf",
                "jit_recursion_callout_leaf.erl",
            ),
            ("jit_recursion_callout_ext", "jit_recursion_callout_ext.erl"),
        ],
        &cases,
    );
}

#[test]
fn jit_shared_callout_literals_match_otp29() {
    let cases = vec![
        case("warm", "30"),
        case("check", "20, 40"),
        case("wrap", "a"),
        case("wrap", "1"),
        case("list_a", "[x, y]"),
        case("call_wrap", "z"),
    ];
    assert_matches_otp(
        "jit_shared_callout_literals",
        "jit_shared_callout_literals.erl",
        &cases,
    );
}

#[test]
fn jit_retained_external_and_recursive_callers_match_otp29() {
    let sources = [
        ("rec_hold", "rec_hold.erl"),
        (
            "jit_retained_external_target",
            "jit_retained_external_target.erl",
        ),
        (
            "jit_retained_recursive_callee",
            "jit_retained_recursive_callee.erl",
        ),
        ("jit_retained_recursive", "jit_retained_recursive.erl"),
        ("jit_retained_external", "jit_retained_external.erl"),
    ];
    let term = "{opaque, [1, 2, 3], <<\"bytes\">>}";
    let ext = vec![
        case("hold", &format!("64, {term}")),
        case("hold_native", &format!("64, {term}")),
        case("hold_raise", &format!("64, {term}")),
        case("hold_badmatch", &format!("64, {term}")),
        case("hold_retire", &format!("64, {term}")),
        case("hold", "64, not_a_tuple"),
        case("hold_badmatch", "64, {expected}"),
    ];
    assert_modules_match_otp("jit_retained_external", &sources, &ext);
    let rec = vec![
        case("hold", &format!("12, {term}")),
        case("hold_native", &format!("12, {term}")),
        case("hold_raise", &format!("12, {term}")),
        case("hold_badmatch", &format!("12, {term}")),
        case("hold_zero", &format!("12, {term}")),
        case("hold", "0, a"),
        case("hold", "-1, a"),
    ];
    assert_modules_match_otp("jit_retained_recursive", &sources, &rec);
}
