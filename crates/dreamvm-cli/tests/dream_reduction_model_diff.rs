//! Differential: what a reduction costs, DREAM vs the pinned OTP 29.
//!
//! A reduction on the BEAM is one *call*, not one instruction. The pinned OTP
//! runs the `jit` emulator flavor (`erlang:system_info(emu_flavor)` answers
//! `jit`, and `erlexec` offers no `emu` build at all), so its accounting is the
//! authority here. `a.dec(FCALLS)` appears at exactly four places in
//! `erts/emulator/beam/jit/x86/`: function ingress (`i_test_yield`, which
//! `ops.tab` introduces as "Handles yielding on function ingress (rather than
//! on each call)"), `return` (`emit_return_do`), a BIF call
//! (`emit_call_light_bif_shared`), and a NIF call
//! (`emit_call_nif_yield_helper`). A tail call (`emit_i_call_only`) is a bare
//! `jmp` that charges nothing and lets the callee's prologue pay. The
//! interpreted emulator reaches the same totals from the other end, with
//! `FCALLS--` five times in its whole instruction set: four `DISPATCH` arms in
//! `emu/macros.tab` and `loop_rec_end` in `emu/msg_instrs.tab`.
//!
//! DREAM used to charge one reduction per IR instruction and call that "the
//! uniform BEAM model". It is not one: OTP charges nothing for arithmetic,
//! moves, guard tests, guard BIFs, tuple, list, map and binary construction, or
//! `try`/`catch` bookkeeping, however many of them a body contains. The
//! difference was five- to seventeen-fold depending on the instruction mix, and
//! it is observable through `process_info(P, reductions)`,
//! `statistics(reductions)`, and every process's share of a scheduler slot.
//!
//! ## Why a slope and not a count
//!
//! An absolute reduction count folds in the probe's own scaffolding: the
//! `spawn`, the two `process_info/2` samples, the loop's base case. The probe
//! runs each body at N and at 2N iterations in a fresh process and reports the
//! difference, so the constant cancels and what is left is the marginal cost of
//! exactly one loop body. At N = 1000 a body costing one reduction reports
//! 1000.
//!
//! The fixed-entry and send controls below also distinguish direct light-BIF
//! ingress from external-fun, variable-apply and saved-call export ingress.
//! `bifcall` retains its original one-Small `phash2` witness: successful
//! capacity preparation must not invent work before the hash's first event.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

/// Iterations in the low arm of the slope. The high arm is twice this.
const N: u32 = 1000;

fn run(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> String {
    run_entry(binary, dream, otp_root, dir, "main")
}

fn run_entry(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path, entry: &str) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    let out = command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .arg("-eval")
        .arg(format!("dream_reduction_model_probe:{entry}()."))
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn dream_charges_reductions_per_call_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("reduction-model");
    std::fs::write(
        dir.join("dream_reduction_model_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("dream_reduction_model_probe"),
    )
    .expect("write the original pinned reduction probe");

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = support::verdicts(&oracle, "->");

    // State the oracle's own claims, so the comparison below cannot pass by
    // pinning DREAM to an OTP that moved. The shape is the whole point: nine
    // bodies of wildly different instruction counts all cost one reduction,
    // because none of them adds a call.
    let one = N;
    let call_and_return = 3 * N;
    for (label, expected) in [
        ("nop", one),
        ("arith", one),
        ("guards", one),
        ("tuples", one),
        ("lists_", one),
        ("maps_", one),
        ("trycatch", one),
        ("guardbifs", one),
        ("tailext", one),
        ("localcall", call_and_return),
        ("extcall", call_and_return),
        ("funcall", call_and_return),
        ("applycall", call_and_return),
        // One `call_light_bif` plus the loop's tail call.
        ("bifcall", 2 * N),
    ] {
        let expected = format!("{label:<10}-> {expected}");
        assert!(
            oracle_verdicts.contains(&expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}"
        );
    }

    let dream_output = run(support::dream_bin(), true, &otp_root, &dir);
    let dream_verdicts = support::verdicts(&dream_output, "->");

    // Both engines charge the collector's own work on top of the dispatch
    // model, and a collection can fall in one arm of the slope but not the
    // other. That is worth a couple of reductions in N, never a couple of
    // hundred: the model this test pins is the difference between charging per
    // call and charging per instruction, which moves these rows by 400% to
    // 1600%. A 2% band absorbs the collector without absorbing anything else.
    let tolerance = i64::from(N) / 50;
    let mut wrong = Vec::new();
    for (label, otp_value) in rows(&oracle_verdicts) {
        let Some(dream_value) = rows(&dream_verdicts)
            .into_iter()
            .find(|(row, _)| *row == label)
            .map(|(_, value)| value)
        else {
            wrong.push(format!("{label}: DREAM reported no row"));
            continue;
        };
        let expected = otp_value;
        if (dream_value - expected).abs() > tolerance {
            wrong.push(format!(
                "{label}: DREAM {dream_value}, expected {expected} (OTP {otp_value})"
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "DREAM must match the pinned per-call and BIF work counts. \
         Rows outside the band: {wrong:#?}\n\
         === DREAM ===\n{dream_output}\n=== ORACLE ===\n{oracle}"
    );
}

/// Parse the probe's `label -> value` lines into pairs.
fn rows(verdicts: &str) -> Vec<(&str, i64)> {
    verdicts
        .lines()
        .filter_map(|line| {
            let (label, value) = line.split_once("->")?;
            Some((label.trim(), value.trim().parse().ok()?))
        })
        .collect()
}

#[test]
fn fixed_bif_calls_and_send_readouts_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("reduction-accounting");
    std::fs::write(
        dir.join("dream_reduction_model_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("dream_reduction_model_probe"),
    )
    .expect("write the pinned accounting probe");
    let oracle = run_entry(
        otp_root.join("bin/erl"),
        false,
        &otp_root,
        &dir,
        "accounting_main",
    );
    let oracle_verdicts = support::verdicts(&oracle, "->");
    // OTP's direct light-BIF path decrements FCALLS once. Fun and variable
    // apply dispatch through the export entry to call_bif_shared, which has
    // no ingress decrement (jit/x86/instr_bif.cpp, instr_fun.cpp and
    // instr_call.cpp). Their only marginal reduction here is the loop.
    let expected_rows = [
        ("fixedcall", 2 * N),
        ("fixedfun", N),
        ("fixedapply", N),
        ("sendop", 2 * N),
        ("sendtwo", 2 * N),
        ("sendthree", 2 * N),
    ];
    for (label, expected) in expected_rows {
        assert!(
            oracle_verdicts.contains(&format!("{label:<10}-> {expected}")),
            "pinned OTP accounting drift for {label}:\n{oracle}"
        );
    }
    let dream = run_entry(
        support::dream_bin(),
        true,
        &otp_root,
        &dir,
        "accounting_main",
    );
    let dream_rows = rows(&support::verdicts(&dream, "->"))
        .into_iter()
        .map(|(label, value)| (label.to_owned(), value))
        .collect::<Vec<_>>();
    let mut wrong = Vec::new();
    for (label, expected) in expected_rows {
        let value = dream_rows
            .iter()
            .find(|(name, _)| name == label)
            .map(|(_, value)| *value)
            .unwrap_or_else(|| panic!("missing DREAM accounting row {label}:\n{dream}"));
        if (value - i64::from(expected)).abs() > i64::from(N / 50) {
            wrong.push(format!(
                "{label}: expected OTP slope {expected}, DREAM {value}"
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "accounting differences: {wrong:#?}\nDREAM:\n{dream}\nOTP:\n{oracle}"
    );
}

#[test]
fn send_readouts_with_saved_calls_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("reduction-saved-calls");
    std::fs::write(
        dir.join("dream_reduction_model_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("dream_reduction_model_probe"),
    )
    .expect("write the pinned recording probe");
    let oracle = run_entry(
        otp_root.join("bin/erl"),
        false,
        &otp_root,
        &dir,
        "send_saved_main",
    );
    let oracle_verdicts = support::verdicts(&oracle, "->");
    let expected = ["sendop", "sendtwo", "sendthree"];
    for label in expected {
        assert!(
            oracle_verdicts.contains(&format!("{label:<10}-> {N}")),
            "pinned OTP saved-call ingress drift for {label}:\n{oracle}"
        );
    }
    let dream = run_entry(
        support::dream_bin(),
        true,
        &otp_root,
        &dir,
        "send_saved_main",
    );
    let dream_rows = rows(&support::verdicts(&dream, "->"))
        .into_iter()
        .map(|(label, value)| (label.to_owned(), value))
        .collect::<Vec<_>>();
    let mut wrong = Vec::new();
    for label in expected {
        let value = dream_rows
            .iter()
            .find(|(name, _)| name == label)
            .map(|(_, value)| *value)
            .unwrap_or_else(|| panic!("missing DREAM saved-call row {label}:\n{dream}"));
        if (value - i64::from(N)).abs() > i64::from(N / 50) {
            wrong.push(format!("{label}: expected OTP slope {N}, DREAM {value}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "saved-call accounting differences: {wrong:#?}\nDREAM:\n{dream}\nOTP:\n{oracle}"
    );
}

fn read_slope(text: &str, label: &str) -> i64 {
    rows(text)
        .into_iter()
        .find(|(name, _)| *name == label)
        .map(|(_, value)| value)
        .unwrap_or_else(|| panic!("missing row {label}: {text}"))
}

#[test]
fn canonical_declared_body_costs_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("reduction-body-costs");
    std::fs::write(
        dir.join("dream_reduction_model_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("dream_reduction_model_probe"),
    )
    .expect("write pinned body-cost fixture");
    let oracle = run_entry(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
        "body_main",
    );
    let dream = run_entry(support::dream_bin(), true, &otp_root, &dir, "body_main");
    let mut wrong = Vec::new();
    for (label, expected) in [
        ("clockcall", 2 * N),
        ("clockfun", N),
        ("crccall", 2 * N),
        ("crcfun", N),
        ("timerplain", 3 * N),
        ("timeropts", 3 * N),
    ] {
        let stock = read_slope(&support::verdicts(&oracle, "->"), label);
        assert!(
            (stock - i64::from(expected)).abs() <= i64::from(N / 50),
            "new body-cost oracle moved for {label}: expected {expected}, got {stock}\n{oracle}"
        );
        let actual = read_slope(&support::verdicts(&dream, "->"), label);
        if (actual - stock).abs() > i64::from(N / 50) {
            wrong.push(format!("{label}: OTP {stock}, DREAM {actual}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "body-cost differences: {wrong:#?}\nDREAM:\n{dream}\nOTP:\n{oracle}"
    );
}

fn check_dictionary_reductions(recording: bool) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("dictionary-reductions");
    std::fs::write(
        dir.join("dream_reduction_model_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("dream_reduction_model_probe"),
    )
    .expect("write committed dictionary accounting fixture");
    let entry = if recording {
        "pdict_saved_main"
    } else {
        "pdict_main"
    };
    let oracle = run_entry(otp_root.join("bin/erl"), false, &otp_root, &dir, entry);
    let dream = run_entry(support::dream_bin(), true, &otp_root, &dir, entry);
    let mut wrong = Vec::new();
    // Dictionary bodies have no fixed BUMP_REDS. Direct ordinary calls own
    // light-BIF ingress; put/2 and erase/1 are export-only hbifs. Saved-call
    // recording also routes ordinary calls through their export entries.
    for (label, normal_entries) in [
        ("pdget1", 1),
        ("pdfun", 1),
        ("pdapply", 1),
        ("pdget0", 2),
        ("pdput", 1),
        ("pdputfun", 1),
        ("pdputapply", 1),
        ("pderase0", 2),
        ("pderase1", 1),
        ("pdkeys0", 2),
        ("pdkeys1", 2),
        ("pdcycle", 1),
    ] {
        let expected = if recording { N } else { normal_entries * N };
        let stock = read_slope(&support::verdicts(&oracle, "->"), label);
        assert!(
            (stock - i64::from(expected)).abs() <= i64::from(N / 50),
            "pinned dictionary oracle moved for {label}: expected {expected}, got {stock}\n{oracle}"
        );
        let actual = read_slope(&support::verdicts(&dream, "->"), label);
        if (actual - stock).abs() > i64::from(N / 50) {
            wrong.push(format!("{label}: OTP {stock}, DREAM {actual}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "dictionary accounting differences: {wrong:#?}\nDREAM:\n{dream}\nOTP:\n{oracle}"
    );
}

#[test]
fn process_dictionary_body_costs_match_otp() {
    check_dictionary_reductions(false);
}

#[test]
fn process_dictionary_saved_call_costs_match_otp() {
    check_dictionary_reductions(true);
}

fn check_explicit_apply_and_os_clock_costs(recording: bool) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("explicit-apply-body-reductions");
    std::fs::write(
        dir.join("dream_reduction_model_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("dream_reduction_model_probe"),
    )
    .expect("write committed apply and OS clock accounting fixture");
    let entry = if recording {
        "apply_body_saved_main"
    } else {
        "apply_body_main"
    };
    let oracle = run_entry(otp_root.join("bin/erl"), false, &otp_root, &dir, entry);
    let dream = run_entry(support::dream_bin(), true, &otp_root, &dir, entry);
    let oracle_rows = support::verdicts(&oracle, "->");
    let dream_rows = support::verdicts(&dream, "->");
    let expected = [
        ("afzero", N),
        ("amzero", N),
        ("afput", N),
        ("amput", N),
        ("osclock", if recording { N } else { 2 * N }),
        ("osclockfun", N),
        ("osclkapply", N),
    ];
    assert_eq!(rows(&oracle_rows).len(), expected.len(), "{oracle}");
    assert_eq!(rows(&dream_rows).len(), expected.len(), "{dream}");
    let tolerance = i64::from(N / 50);
    let mut wrong = Vec::new();
    for (label, expected) in expected {
        let stock = read_slope(&oracle_rows, label);
        assert!(
            (stock - i64::from(expected)).abs() <= tolerance,
            "pinned apply/body oracle moved for {label}: expected {expected}, got {stock}\n{oracle}"
        );
        let actual = read_slope(&dream_rows, label);
        if (actual - stock).abs() > tolerance {
            wrong.push(format!("{label}: OTP {stock}, DREAM {actual}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "explicit apply/body differences: {wrong:#?}\nDREAM:\n{dream}\nOTP:\n{oracle}"
    );
}

#[test]
fn explicit_apply_wrappers_and_os_clock_costs_match_otp() {
    check_explicit_apply_and_os_clock_costs(false);
}

#[test]
fn explicit_apply_wrappers_and_os_clock_saved_costs_match_otp() {
    check_explicit_apply_and_os_clock_costs(true);
}

fn check_nested_apply_costs(recording: bool) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("nested-apply-reductions");
    std::fs::write(
        dir.join("dream_reduction_model_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("dream_reduction_model_probe"),
    )
    .expect("write committed nested apply accounting fixture");
    let entry = if recording {
        "nested_apply_saved_main"
    } else {
        "nested_apply_main"
    };
    let oracle = run_entry(otp_root.join("bin/erl"), false, &otp_root, &dir, entry);
    let dream = run_entry(support::dream_bin(), true, &otp_root, &dir, entry);
    let oracle_rows = support::verdicts(&oracle, "->");
    let dream_rows = support::verdicts(&dream, "->");
    let expected = [
        ("nestaf", 2 * N),
        ("nestam", N),
        ("nestafput", 2 * N),
        ("nestamput", N),
        ("expaf", 2 * N),
        ("expam", 2 * N),
        ("expafput", 2 * N),
        ("expamput", 2 * N),
    ];
    assert_eq!(rows(&oracle_rows).len(), expected.len(), "{oracle}");
    assert_eq!(rows(&dream_rows).len(), expected.len(), "{dream}");
    let tolerance = i64::from(N / 50);
    let mut wrong = Vec::new();
    for (label, expected) in expected {
        let stock = read_slope(&oracle_rows, label);
        assert!(
            (stock - i64::from(expected)).abs() <= tolerance,
            "pinned nested apply oracle moved for {label}: expected {expected}, got {stock}\n{oracle}"
        );
        let actual = read_slope(&dream_rows, label);
        if (actual - stock).abs() > tolerance {
            wrong.push(format!("{label}: OTP {stock}, DREAM {actual}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "nested apply differences: {wrong:#?}\nDREAM:\n{dream}\nOTP:\n{oracle}"
    );
}

#[test]
fn nested_apply_wrappers_match_otp() {
    check_nested_apply_costs(false);
}

#[test]
fn nested_apply_saved_wrappers_match_otp() {
    check_nested_apply_costs(true);
}

#[test]
fn nested_apply_error_frames_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("nested-apply-error-frames");
    std::fs::write(
        dir.join("dream_reduction_model_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("dream_reduction_model_probe"),
    )
    .expect("write committed nested apply error fixture");
    let oracle = run_entry(
        otp_root.join("bin/erl"),
        false,
        &otp_root,
        &dir,
        "nested_apply_errors_main",
    );
    let dream = run_entry(
        support::dream_bin(),
        true,
        &otp_root,
        &dir,
        "nested_apply_errors_main",
    );
    let oracle_rows = support::verdicts(&oracle, "->");
    let dream_rows = support::verdicts(&dream, "->");
    assert_eq!(oracle_rows.lines().count(), 6, "{oracle}");
    assert!(
        oracle_rows.contains("{error,{badfun,not_a_fun},"),
        "{oracle}"
    );
    assert!(oracle_rows.contains("{error,{badarity,"), "{oracle}");
    assert_eq!(oracle_rows.matches("{error,badarg,").count(), 4, "{oracle}");
    assert_eq!(dream_rows, oracle_rows, "DREAM:\n{dream}\nOTP:\n{oracle}");
}

fn check_conversion_body_costs(recording: bool) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("conversion-body-reductions");
    std::fs::write(
        dir.join("dream_reduction_model_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("dream_reduction_model_probe"),
    )
    .expect("write committed conversion body accounting fixture");
    let entry = if recording {
        "conversion_body_saved_main"
    } else {
        "conversion_body_main"
    };
    let oracle = run_entry(otp_root.join("bin/erl"), false, &otp_root, &dir, entry);
    let dream = run_entry(support::dream_bin(), true, &otp_root, &dir, entry);
    let oracle_rows = support::verdicts(&oracle, "->");
    let dream_rows = support::verdicts(&dream, "->");
    let wrapper = if recording { 3 * N } else { 4 * N };
    let expected = [
        ("bta1call", wrapper),
        ("bta1fun", wrapper),
        ("bta1apply", wrapper),
        ("btea1call", wrapper),
        ("btea1fun", wrapper),
        ("btea1apply", wrapper),
        ("bta2call", if recording { N } else { 2 * N }),
        ("bta2apply", N),
    ];
    assert_eq!(rows(&oracle_rows).len(), expected.len(), "{oracle}");
    assert_eq!(rows(&dream_rows).len(), expected.len(), "{dream}");
    let tolerance = i64::from(N / 50);
    let mut wrong = Vec::new();
    for (label, expected) in expected {
        let stock = read_slope(&oracle_rows, label);
        assert!(
            (stock - i64::from(expected)).abs() <= tolerance,
            "pinned conversion oracle moved for {label}: expected {expected}, got {stock}\n{oracle}"
        );
        let actual = read_slope(&dream_rows, label);
        if (actual - stock).abs() > tolerance {
            wrong.push(format!("{label}: OTP {stock}, DREAM {actual}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "conversion body differences: {wrong:#?}\nDREAM:\n{dream}\nOTP:\n{oracle}"
    );
}

#[test]
fn conversion_wrapper_and_leaf_costs_match_otp() {
    check_conversion_body_costs(false);
}

#[test]
fn conversion_wrapper_and_leaf_saved_costs_match_otp() {
    check_conversion_body_costs(true);
}

fn check_literal_move_costs(recording: bool) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("literal-move-reductions");
    std::fs::write(
        dir.join("dream_reduction_model_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("dream_reduction_model_probe"),
    )
    .expect("write committed literal Move accounting fixture");
    let entry = if recording {
        "literal_move_saved_main"
    } else {
        "literal_move_main"
    };
    let oracle = run_entry(otp_root.join("bin/erl"), false, &otp_root, &dir, entry);
    let dream = run_entry(support::dream_bin(), true, &otp_root, &dir, entry);
    let oracle_rows = support::verdicts(&oracle, "->");
    let dream_rows = support::verdicts(&dream, "->");
    assert_eq!(rows(&oracle_rows).len(), 1, "{oracle}");
    assert_eq!(rows(&dream_rows).len(), 1, "{dream}");
    // report/2 retains its original ten-character label width.
    let stock = read_slope(&oracle_rows, "filelitera");
    assert_eq!(
        stock,
        i64::from(3 * N),
        "pinned literal Move oracle moved\n{oracle}"
    );
    let actual = read_slope(&dream_rows, "filelitera");
    assert!(
        (actual - stock).abs() <= i64::from(N / 50),
        "literal Move work differs: OTP {stock}, DREAM {actual}\nDREAM:\n{dream}\nOTP:\n{oracle}"
    );
}

#[test]
fn loaded_literal_move_costs_match_otp() {
    check_literal_move_costs(false);
}

#[test]
fn loaded_literal_move_saved_costs_match_otp() {
    check_literal_move_costs(true);
}

const AUDITED_BIF_PROBE: &str = r#"-module(audited_bif_probe).
-export([main/0, loop_band/3, loop_alive/4, loop_whereis/3, loop_gl/3, loop_mon1/5, loop_mon2/5, loop_link/5]).

measure(F) ->
    Parent = self(),
    spawn(fun() ->
        Pid = self(),
        {reductions, B} = process_info(Pid, reductions),
        _ = F(Pid),
        {reductions, A} = process_info(Pid, reductions),
        Parent ! (A - B)
    end),
    receive D -> D end.

slope(Loop, N) ->
    measure(fun(Pid) -> Loop(2 * N, Pid) end) - measure(fun(Pid) -> Loop(N, Pid) end).

report(Name, Loop, N) ->
    io:format("~-10s-> ~p~n", [Name, slope(Loop, N)]).

loop_band(0, _M, _F) -> ok;
loop_band(I, M, F) ->
    _ = apply(M, F, [I, 255]),
    loop_band(I - 1, M, F).

loop_alive(0, _M, _F, _Pid) -> ok;
loop_alive(I, M, F, Pid) ->
    _ = apply(M, F, [Pid]),
    loop_alive(I - 1, M, F, Pid).

loop_whereis(0, _M, _F) -> ok;
loop_whereis(I, M, F) ->
    _ = apply(M, F, [init]),
    loop_whereis(I - 1, M, F).

loop_gl(0, _M, _F) -> ok;
loop_gl(I, M, F) ->
    _ = apply(M, F, []),
    loop_gl(I - 1, M, F).

loop_mon1(0, _M, _Mon, _Demon, _Pid) -> ok;
loop_mon1(I, M, Mon, Demon, Pid) ->
    Ref = apply(M, Mon, [process, Pid]),
    _ = apply(M, Demon, [Ref]),
    loop_mon1(I - 1, M, Mon, Demon, Pid).

loop_mon2(0, _M, _Mon, _Demon, _Pid) -> ok;
loop_mon2(I, M, Mon, Demon, Pid) ->
    Ref = apply(M, Mon, [process, Pid]),
    _ = apply(M, Demon, [Ref, [info]]),
    loop_mon2(I - 1, M, Mon, Demon, Pid).

loop_link(0, _M, _Link, _Unlink, _Pid) -> ok;
loop_link(I, M, Link, Unlink, Pid) ->
    _ = apply(M, Link, [Pid]),
    _ = apply(M, Unlink, [Pid]),
    loop_link(I - 1, M, Link, Unlink, Pid).

main() ->
    N = 1000,
    report("band", fun(I, _Pid) -> loop_band(I, erlang, 'band') end, N),
    report("alive", fun(I, Pid) -> loop_alive(I, erlang, is_process_alive, Pid) end, N),
    report("whereis", fun(I, _Pid) -> loop_whereis(I, erlang, whereis) end, N),
    report("grouplead", fun(I, _Pid) -> loop_gl(I, erlang, group_leader) end, N),
    report("monitor1", fun(I, Pid) -> loop_mon1(I, erlang, monitor, demonitor, Pid) end, N),
    report("monitor2", fun(I, Pid) -> loop_mon2(I, erlang, monitor, demonitor, Pid) end, N),
    report("link", fun(I, Pid) -> loop_link(I, erlang, link, unlink, Pid) end, N),
    halt(0).
"#;

#[test]
fn audited_bif_body_costs_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("audited-bif-reductions");
    let erlc = otp_root.join("bin/erlc");
    support::erlc(&erlc, &dir, &[("audited_bif_probe", AUDITED_BIF_PROBE)]);

    let mut otp_cmd = Command::new(otp_root.join("bin/erl"));
    let otp_out = otp_cmd
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", "audited_bif_probe:main(), halt(0)."])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run OTP erl");
    let oracle = format!(
        "{}{}",
        String::from_utf8_lossy(&otp_out.stdout),
        String::from_utf8_lossy(&otp_out.stderr)
    );
    let oracle_rows = support::verdicts(&oracle, "->");

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd.arg("erl");
    let dream_out = dream_cmd
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", "audited_bif_probe:main(), halt(0)."])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run dreamvm erl");
    let dream = format!(
        "{}{}",
        String::from_utf8_lossy(&dream_out.stdout),
        String::from_utf8_lossy(&dream_out.stderr)
    );
    let dream_rows = support::verdicts(&dream, "->");

    let expected = [
        "band",
        "alive",
        "whereis",
        "grouplead",
        "monitor1",
        "monitor2",
        "link",
    ];
    let tolerance = i64::from(N / 50);
    let mut wrong = Vec::new();
    for label in expected {
        let stock = read_slope(&oracle_rows, label);
        let actual = read_slope(&dream_rows, label);
        if (actual - stock).abs() > tolerance {
            wrong.push(format!("{label}: OTP {stock}, DREAM {actual}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "audited BIF body cost differences: {wrong:#?}\nDREAM:\n{dream}\nOTP:\n{oracle}"
    );
}

#[test]
fn tail_called_bifs_charge_entry_and_return_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("reduction-tail-bif");
    std::fs::write(
        dir.join("dream_reduction_model_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("dream_reduction_model_probe"),
    )
    .expect("write the pinned tail BIF probe");
    let oracle = run_entry(
        otp_root.join("bin/erl"),
        false,
        &otp_root,
        &dir,
        "tail_bif_main",
    );
    // `call_ext_only`/`call_ext_last` to a light BIF expand into
    // `call_light_bif`, then `deallocate` and `return` (jit/x86/ops.tab): the
    // loop, the callee's ingress, the BIF's entry and the return. A heavy BIF
    // (`i_call_ext`) pays no entry, an exception BIF never returns, and a
    // BIF reached through a fun or `apply` is entered with no ingress of its
    // own but still returns.
    let expected_rows = [
        ("tailbif", 4 * N),
        ("lastbif", 5 * N),
        ("tailheavy", 3 * N),
        ("tailerror", 3 * N),
        ("funtail", 4 * N),
        ("applytail", 4 * N),
    ];
    let tolerance = i64::from(N / 50);
    let oracle_rows = support::verdicts(&oracle, "->");
    for (label, expected) in expected_rows {
        let stock = read_slope(&oracle_rows, label);
        assert!(
            (stock - i64::from(expected)).abs() <= tolerance,
            "pinned OTP tail BIF cost moved for {label}: expected {expected}, got {stock}\n{oracle}"
        );
    }
    let dream = run_entry(support::dream_bin(), true, &otp_root, &dir, "tail_bif_main");
    let dream_rows = support::verdicts(&dream, "->");
    let mut wrong = Vec::new();
    for (label, _) in expected_rows {
        let stock = read_slope(&oracle_rows, label);
        let actual = read_slope(&dream_rows, label);
        if (actual - stock).abs() > tolerance {
            wrong.push(format!("{label}: OTP {stock}, DREAM {actual}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "tail BIF differences: {wrong:#?}\nDREAM:\n{dream}\nOTP:\n{oracle}"
    );
}
