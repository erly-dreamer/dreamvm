//! A yielding BIF traps only when it runs out of reductions, so a short call
//! completes inside the slot that made it, and a kill arriving mid-build still
//! ends the process.
//!
//! OTP's `maps:from_list/1`, `maps:next/1` and compound term order run to
//! completion for a handful of elements without scheduling out. DREAM counts
//! every opened process slot in `statistics(context_switches)`, so a BIF slice
//! that surrenders the slot with budget left shows up there. OTP's counter
//! moves by a unit or two from unrelated runtime activity, so the assertion
//! allows a few per thousand calls; a surrendered slot costs at least one per
//! call.

mod support;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use support::tempdir;

const CORPUS: &str = include_str!("support/yielding_bif_slot_corpus.erl");
const MODULE: &str = "yielding_bif_slot_corpus";
const ITERATIONS: i64 = 1000;
const SLOT_EXIT_NOISE: i64 = 5;

/// `(context_switches, reductions)` per loop name.
type Loops = BTreeMap<String, (i64, i64)>;

fn run_eval(otp_root: &Path, eval: &str) -> (String, String) {
    let dir = tempdir("yielding-bif-slot-exit");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let otp = Command::new(support::tool_bin(otp_root, "erl"))
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", eval])
        .output()
        .expect("run OTP erl");
    let dream = Command::new(support::dream_bin())
        .arg("erl")
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", eval])
        .output()
        .expect("run dreamvm erl");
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
    let (otp, dream) = run_eval(otp.root(), &format!("{MODULE}:loops(), halt()."));
    let (otp, dream) = (parse(&otp), parse(&dream));
    assert_eq!(
        otp.keys().collect::<Vec<_>>(),
        dream.keys().collect::<Vec<_>>(),
        "both engines must report every loop"
    );
    assert!(!otp.is_empty(), "the OTP oracle printed no loops");
    let mut failures = Vec::new();
    for (name, (otp_switches, _)) in &otp {
        let (switches, _) = dream[name];
        if otp_switches.abs() > SLOT_EXIT_NOISE {
            failures.push(format!(
                "{name}: the OTP oracle itself moved context_switches by {otp_switches}"
            ));
        }
        if switches > SLOT_EXIT_NOISE {
            failures.push(format!(
                "{name}: DREAM opened {switches} extra slots in {ITERATIONS} calls \
                 (OTP: {otp_switches})"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_kill_and_a_second_process_are_served_during_a_long_build_like_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let (otp, dream) = run_eval(otp.root(), &format!("{MODULE}:signals(), halt()."));
    assert!(otp.contains("KILL killed"), "OTP oracle output: {otp}");
    assert!(otp.contains("TICK size=50000 progressed=true"), "{otp}");
    assert_eq!(dream, otp, "signal and fairness lines must match OTP");
}
