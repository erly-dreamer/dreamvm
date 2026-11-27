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

/// `(context_switches, reductions)` per loop name.
type Loops = BTreeMap<String, (i64, i64)>;

fn run_eval(otp_root: &Path, eval: &str, single_sched: bool) -> (String, String) {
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
    let otp = otp_cmd
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", eval])
        .output()
        .expect("run OTP erl");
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
    let dream = dream_cmd
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", eval])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("run dreamvm erl");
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

/// `LOOP <name> context_switches=<n> reductions=<n>` lines.
fn parse(output: &str) -> Loops {
    output
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("LOOP ")?;
            let mut fields = rest.split_whitespace();
            let name = fields.next()?.to_owned();
            let switches = fields
                .next()?
                .strip_prefix("context_switches=")?
                .parse()
                .ok()?;
            let reductions = fields.next()?.strip_prefix("reductions=")?.parse().ok()?;
            Some((name, (switches, reductions)))
        })
        .collect()
}

#[test]
fn short_yielding_bif_calls_stay_in_the_slot_like_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let (otp, dream) = run_eval(otp.root(), &format!("{MODULE}:loops(), halt()."), false);
    let (otp, dream) = (parse(&otp), parse(&dream));
    assert_eq!(
        otp.keys().collect::<Vec<_>>(),
        dream.keys().collect::<Vec<_>>(),
        "both engines must report every loop"
    );
    assert!(!otp.is_empty(), "the OTP oracle printed no loops");
    let mut failures = Vec::new();
    for (name, (otp_switches, _)) in &otp {
        let (switches, reductions) = dream[name];
        if otp_switches.abs() > SLOT_EXIT_NOISE {
            failures.push(format!(
                "{name}: the OTP oracle itself moved context_switches by {otp_switches}"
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
    let (otp, dream) = run_eval(otp.root(), &format!("{MODULE}:signals(), halt()."), true);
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
