//! Differential: BEAM reduction scheduling laws, DREAM vs the pinned OTP 29.
//!
//! A reduction on the BEAM is tied to calls rather than individual body
//! instructions: arithmetic, moves, guard tests, guard BIFs, and term
//! construction inside a function body add O(1) overhead per call, call loops
//! scale linearly (`Theta(N)`), and tight loops preempt fairly so sibling
//! processes make progress under `+S 1`.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const LAW_PROBE_SRC: &str = r#"-module(reduction_law_probe).
-export([main/0, sibling_main/0, arith_work/2]).

measure(Mod, Probe, N) ->
    Parent = self(),
    Pid = spawn_opt(fun() ->
        true = erlang:garbage_collect(),
        {reductions, Before} = process_info(self(), reductions),
        _ = Mod:Probe(N, 0),
        {reductions, After} = process_info(self(), reductions),
        Parent ! {self(), After - Before}
    end, [{min_heap_size, 32768}]),
    receive {Pid, D} -> D end.

slope(Mod, Probe, N) ->
    measure(Mod, Probe, 2 * N) - measure(Mod, Probe, N).

main() ->
    %% (a) Call loops scale linearly: Theta(N).
    Low = 500,
    High = 5000,
    CallProbes = [nop, tailext, localcall, extcall, funcall, applycall,
                  bifcall, fixedcall, fixedfun, fixedapply,
                  pdput, pderase1, bta1call, tailbif, lastbif],
    lists:foreach(
      fun(Probe) ->
          R1 = measure(dream_reduction_model_probe, Probe, Low),
          R10 = measure(dream_reduction_model_probe, Probe, High),
          io:format("SCALE ~w ~w ~w~n", [Probe, R1, R10])
      end, CallProbes),

    %% (b) Body sequences stay O(1) per call rather than scaling with instruction count.
    N = 1000,
    BodyProbes = [nop, arith, guards, tuples, lists_, maps_,
                  trycatch, guardbifs, tailext, fileliteral],
    lists:foreach(
      fun(Probe) ->
          S = slope(dream_reduction_model_probe, Probe, N),
          io:format("BODY ~w ~w~n", [Probe, S])
      end, BodyProbes),
    halt(0).

arith_work(0, Acc) -> Acc;
arith_work(N, Acc) ->
    A = Acc + 1, B = A + 2, C = B + 3, D = C + 4,
    arith_work(N - 1, D - 10).

sibling_main() ->
    Parent = self(),
    Phase = ets:new(phase, [public]),
    ets:insert(Phase, {phase, before}),
    Worker = spawn_link(fun() ->
        receive go -> ok end,
        erlang:yield(),
        ets:insert(Phase, {phase, inside}),
        _ = arith_work(100000, 0),
        ets:insert(Phase, {phase, finished}),
        Parent ! worker_done
    end),
    Sibling = spawn_link(fun() -> sibling_loop(Phase, 0, Parent) end),
    Worker ! go,
    receive worker_done -> ok end,
    Sibling ! stop,
    Ticks = receive {ticks, T} -> T after 5000 -> -1 end,
    ets:delete(Phase),
    io:format("PREEMPT ~w~n", [Ticks > 0]),
    halt(0).

sibling_loop(Phase, Ticks, Parent) ->
    receive
        stop -> Parent ! {ticks, Ticks}
    after 0 ->
        Next = case ets:lookup(Phase, phase) of
            [{phase, inside}] -> Ticks + 1;
            _ -> Ticks
        end,
        erlang:yield(),
        sibling_loop(Phase, Next, Parent)
    end.
"#;

fn run_entry(
    binary: PathBuf,
    dream: bool,
    otp_root: &Path,
    dir: &Path,
    module: &str,
    entry: &str,
    single_sched: bool,
) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    if single_sched {
        if dream {
            command.env("DREAMVM_SCHEDULERS", "1");
        } else {
            command.args(["+S", "1:1"]);
        }
    }
    let out = command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .arg("-eval")
        .arg(format!("{module}:{entry}()."))
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run probe");
    assert!(
        out.status.success(),
        "probe {module}:{entry} failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn parse_scale(output: &str) -> BTreeMap<String, (i64, i64)> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.strip_prefix("SCALE ")?.split_whitespace();
            let name = parts.next()?.to_owned();
            let r1 = parts.next()?.parse().ok()?;
            let r10 = parts.next()?.parse().ok()?;
            Some((name, (r1, r10)))
        })
        .collect()
}

fn parse_body(output: &str) -> BTreeMap<String, i64> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.strip_prefix("BODY ")?.split_whitespace();
            let name = parts.next()?.to_owned();
            let slope = parts.next()?.parse().ok()?;
            Some((name, slope))
        })
        .collect()
}

fn check_laws(label: &str, output: &str) {
    let scales = parse_scale(output);
    assert!(
        !scales.is_empty(),
        "{label}: no SCALE rows in output:\n{output}"
    );
    for (name, (r1, r10)) in &scales {
        assert!(
            *r1 >= 250,
            "{label} {name}: low-arm reductions too small ({r1})\n{output}"
        );
        assert!(
            *r10 > 5 * *r1 && *r10 < 20 * *r1,
            "{label} {name}: expected Theta(N) scaling (r(500)={r1}, r(5000)={r10})\n{output}"
        );
    }

    let bodies = parse_body(output);
    let nop_slope = bodies["nop"];
    assert!(
        nop_slope >= 500,
        "{label}: nop slope unexpectedly small ({nop_slope})\n{output}"
    );
    for (name, slope) in &bodies {
        assert!(
            *slope >= 500 && *slope <= 3 * nop_slope,
            "{label} {name}: body slope {slope} did not stay O(1) per call relative to nop={nop_slope}\n{output}"
        );
    }
}

#[test]
fn call_loops_scale_linearly_and_body_sequences_stay_constant_per_call() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("reduction-model");
    std::fs::write(
        dir.join("dream_reduction_model_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("dream_reduction_model_probe"),
    )
    .expect("write reduction probe");
    support::erlc(
        &otp_root.join("bin/erlc"),
        &dir,
        &[("reduction_law_probe", LAW_PROBE_SRC)],
    );

    let oracle = run_entry(
        otp_root.join("bin/erl"),
        false,
        &otp_root,
        &dir,
        "reduction_law_probe",
        "main",
        false,
    );
    check_laws("OTP", &oracle);

    let dream = run_entry(
        support::dream_bin(),
        true,
        &otp_root,
        &dir,
        "reduction_law_probe",
        "main",
        false,
    );
    check_laws("DREAM", &dream);
}

#[test]
fn tight_loops_preempt_fairly_for_a_sibling_under_single_scheduler() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("reduction-preempt");
    support::erlc(
        &otp_root.join("bin/erlc"),
        &dir,
        &[("reduction_law_probe", LAW_PROBE_SRC)],
    );

    let oracle = run_entry(
        otp_root.join("bin/erl"),
        false,
        &otp_root,
        &dir,
        "reduction_law_probe",
        "sibling_main",
        true,
    );
    assert!(
        oracle.contains("PREEMPT true"),
        "OTP sibling failed to preempt tight loop:\n{oracle}"
    );

    let dream = run_entry(
        support::dream_bin(),
        true,
        &otp_root,
        &dir,
        "reduction_law_probe",
        "sibling_main",
        true,
    );
    assert!(
        dream.contains("PREEMPT true"),
        "DREAM sibling failed to preempt tight loop:\n{dream}"
    );
}

#[test]
fn nested_apply_error_frames_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("nested-apply-error-frames");
    std::fs::write(
        dir.join("dream_reduction_model_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("dream_reduction_model_probe"),
    )
    .expect("write committed nested apply error fixture");
    let oracle = run_entry(
        otp_root.join("bin/erl"),
        false,
        &otp_root,
        &dir,
        "dream_reduction_model_probe",
        "nested_apply_errors_main",
        false,
    );
    let dream = run_entry(
        support::dream_bin(),
        true,
        &otp_root,
        &dir,
        "dream_reduction_model_probe",
        "nested_apply_errors_main",
        false,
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
