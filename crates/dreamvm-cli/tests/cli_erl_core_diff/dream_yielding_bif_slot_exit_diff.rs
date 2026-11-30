//! Short yielding-BIF calls complete inside a single scheduler slot, while
//! long builds allow a sibling process to run on `+S 1` and terminate promptly
//! on `exit(Pid, kill)`.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use support::tempdir;

const CORPUS: &str = include_str!("../support/yielding_bif_slot_corpus.erl");
const MODULE: &str = "yielding_bif_slot_corpus";
const ITERATIONS: i64 = 1000;
const SLOT_EXIT_NOISE: i64 = 5;
const SLOT_BUDGET: i64 = 4000;
const RETRY_EXITS: i64 = ITERATIONS / 8;
/// Per-leg bounds. The loop legs finish in seconds; each signal leg must outlast
/// the guest's own 30 s kill wait and 5 s ticker wait plus startup, and the
/// two legs together stay under the nextest cap.
const LOOP_LEG_BOUND: std::time::Duration = std::time::Duration::from_secs(30);
const SIGNAL_LEG_BOUND: std::time::Duration = std::time::Duration::from_secs(80);
/// The loops the corpus declares; each engine must report exactly these.
const LOOP_NAMES: [&str; 4] = ["compare_ge", "compare_lt", "from_list_3", "next_3"];

/// `(context_switches, reductions)` per loop name.
type Loops = BTreeMap<String, (i64, i64)>;

fn run_eval(
    otp_root: &Path,
    eval: &str,
    single_sched: bool,
    bound: std::time::Duration,
) -> (String, String) {
    let dir = tempdir("yielding-bif-slot-exit");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let mut otp_cmd = Command::new(support::tool_bin(otp_root, "erl"));
    if single_sched {
        otp_cmd.args(["+S", "1:1"]);
    }
    otp_cmd
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", eval]);
    let otp = support::output_bounded(&mut otp_cmd, bound);
    assert!(
        otp.status.success(),
        "OTP eval failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        otp.status,
        String::from_utf8_lossy(&otp.stdout),
        String::from_utf8_lossy(&otp.stderr)
    );

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd.arg("erl");
    if single_sched {
        dream_cmd.env("DREAMVM_SCHEDULERS", "1");
    }
    dream_cmd
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", eval])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    let dream = support::output_bounded(&mut dream_cmd, bound);
    assert!(
        dream.status.success(),
        "DREAM eval failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        dream.status,
        String::from_utf8_lossy(&dream.stdout),
        String::from_utf8_lossy(&dream.stderr)
    );
    (
        String::from_utf8_lossy(&otp.stdout).into_owned(),
        String::from_utf8_lossy(&dream.stdout).into_owned(),
    )
}

/// `LOOP <name> context_switches=<n> reductions=<n>` lines. A malformed or
/// duplicated record is an error rather than being skipped.
fn parse(output: &str) -> Result<Loops, String> {
    let mut loops = Loops::new();
    for line in output.lines().filter(|l| l.starts_with("LOOP ")) {
        let mut fields = line["LOOP ".len()..].split_whitespace();
        let record = (|| {
            let name = fields.next()?.to_owned();
            let switches = fields
                .next()?
                .strip_prefix("context_switches=")?
                .parse()
                .ok()?;
            let reductions = fields.next()?.strip_prefix("reductions=")?.parse().ok()?;
            fields
                .next()
                .is_none()
                .then_some((name, (switches, reductions)))
        })();
        let (name, counts) = record.ok_or_else(|| format!("malformed record: {line:?}"))?;
        if loops.insert(name.clone(), counts).is_some() {
            return Err(format!("duplicate record for {name}"));
        }
    }
    if loops.keys().map(String::as_str).ne(LOOP_NAMES) {
        return Err(format!(
            "expected loops {LOOP_NAMES:?}, got {:?}",
            loops.keys()
        ));
    }
    Ok(loops)
}

#[test]
fn short_yielding_bif_calls_stay_in_the_slot_like_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let (otp, dream) = run_eval(
        otp.root(),
        &format!("{MODULE}:loops(), halt()."),
        false,
        LOOP_LEG_BOUND,
    );
    let otp = parse(&otp).unwrap_or_else(|e| panic!("OTP oracle output: {e}"));
    let dream = parse(&dream).unwrap_or_else(|e| panic!("DREAM output: {e}"));
    let mut failures = Vec::new();
    for (name, (otp_switches, _)) in &otp {
        let (switches, reductions) = dream[name];
        if otp_switches.abs() > SLOT_EXIT_NOISE {
            failures.push(format!(
                "{name}: the OTP oracle itself moved context_switches by {otp_switches}"
            ));
        }
        if switches < -SLOT_EXIT_NOISE || reductions < 0 {
            failures.push(format!(
                "{name}: DREAM delta outside the noise domain (switches={switches}, reductions={reductions})"
            ));
        }
        if switches > SLOT_EXIT_NOISE + RETRY_EXITS + reductions / SLOT_BUDGET {
            failures.push(format!(
                "{name}: DREAM opened {switches} extra slots in {ITERATIONS} calls with \
                 {reductions} reductions charged, so some slot ended with budget left \
                 (OTP: {otp_switches})"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));

    let parity_eval = "Pairs = [{{k, I}, I} || I <- lists:seq(1, 3)], \
                       M = maps:from_list(Pairs), \
                       A = [{a, 1}, {a, 2}, {a, 3}], \
                       B = [{a, 1}, {a, 2}, {a, 4}], \
                       io:format(\"RES=~w~n\", [{lists:sort(maps:to_list(M)), \
                                                maps:next(maps:iterator(M, ordered)), \
                                                A < B, A >= B}]), \
                       halt().";
    let (otp_res, dream_res) = run_eval(
        otp_root_from_env_or_canonical().as_path(),
        parity_eval,
        false,
        LOOP_LEG_BOUND,
    );
    let expected_res =
        "RES={[{{k,1},1},{{k,2},2},{{k,3},3}],{{k,1},1,{{k,2},2,{{k,3},3,none}}},true,false}";
    assert!(
        otp_res.lines().any(|l| l == expected_res),
        "OTP oracle must print the pinned RES row: {otp_res}"
    );
    assert!(
        dream_res.lines().any(|l| l == expected_res),
        "DREAM must print the pinned RES row: {dream_res}"
    );
    assert_eq!(
        dream_res.trim(),
        otp_res.trim(),
        "short yielding BIF result parity diverged"
    );
}

fn otp_root_from_env_or_canonical() -> std::path::PathBuf {
    support::otp_root().expect("canonical otp")
}

#[test]
fn a_kill_and_a_second_process_are_served_during_a_long_build_like_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let (otp, dream) = run_eval(
        otp.root(),
        &format!("{MODULE}:signals(), halt()."),
        true,
        SIGNAL_LEG_BOUND,
    );
    let signal_lines = |s: &str| -> Vec<String> {
        s.lines()
            .map(str::trim)
            .filter(|l| l.starts_with("KILL ") || l.starts_with("TICK "))
            .map(str::to_owned)
            .collect()
    };
    let otp_lines = signal_lines(&otp);
    let dream_lines = signal_lines(&dream);
    assert!(
        otp_lines.iter().any(|l| l == "KILL killed"),
        "OTP oracle output: {otp}"
    );
    assert!(
        otp_lines
            .iter()
            .any(|l| l == "TICK size=50000 progressed=true"),
        "OTP oracle output: {otp}"
    );
    assert_eq!(
        dream_lines, otp_lines,
        "signal and fairness lines must match OTP\nDREAM:\n{dream}\nOTP:\n{otp}"
    );
}

#[test]
fn the_loop_parser_rejects_duplicate_malformed_and_missing_records() {
    let row = |n: &str| format!("LOOP {n} context_switches=0 reductions=9\n");
    let full: String = LOOP_NAMES.iter().map(|n| row(n)).collect();
    assert_eq!(parse(&full).unwrap().len(), LOOP_NAMES.len());
    assert!(parse(&format!("{full}{}", row("next_3"))).is_err());
    assert!(
        parse(&format!(
            "{full}LOOP next_3 context_switches=x reductions=1\n"
        ))
        .is_err()
    );
    assert!(
        parse(&format!(
            "{full}LOOP extra context_switches=0 reductions=1 z\n"
        ))
        .is_err()
    );
    assert!(parse(&row("next_3")).is_err());
}
