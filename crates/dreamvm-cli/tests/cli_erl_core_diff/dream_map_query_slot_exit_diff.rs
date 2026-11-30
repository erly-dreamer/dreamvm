//! Bounded map queries and exact equality complete in a single scheduler turn
//! (zero spurious schedule-outs), charge `O(1)` call-baseline reductions, and
//! return exact OTP-equivalent results.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use support::tempdir;

const CORPUS: &str = include_str!("../support/map_query_corpus.erl");
const MODULE: &str = "map_query_corpus";
const ITERATIONS: i64 = 1000;
const SLOT_EXIT_NOISE: i64 = 5;
const LEG_BOUND: std::time::Duration = std::time::Duration::from_secs(30);

/// `(context_switches, reductions)` per loop name.
type Loops = BTreeMap<String, (i64, i64)>;

fn run_eval(otp_root: &Path, dir: &Path, eval: &str) -> (String, String) {
    let otp = support::output_bounded(
        Command::new(support::tool_bin(otp_root, "erl"))
            .args(["-noshell", "-pa"])
            .arg(dir)
            .args(["-eval", eval]),
        LEG_BOUND,
    );
    assert!(
        otp.status.success(),
        "OTP eval failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        otp.status,
        String::from_utf8_lossy(&otp.stdout),
        String::from_utf8_lossy(&otp.stderr)
    );
    let dream = support::output_bounded(
        Command::new(support::dream_bin())
            .arg("erl")
            .args(["-noshell", "-pa"])
            .arg(dir)
            .args(["-eval", eval])
            .env("DREAMVM_OTP_ROOT", otp_root)
            .env("RUST_LOG", "off"),
        LEG_BOUND,
    );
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
fn bounded_map_queries_complete_in_single_turn_with_constant_overhead_and_exact_results() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let dir = tempdir("map-query-slot-exit");
    support::erlc(
        &otp.root().join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let (otp_out, dream_out) = run_eval(otp.root(), &dir, &format!("{MODULE}:loops(), halt()."));
    let (otp_loops, dream_loops) = (parse(&otp_out), parse(&dream_out));
    assert_eq!(
        otp_loops.keys().collect::<Vec<_>>(),
        dream_loops.keys().collect::<Vec<_>>(),
        "both engines must report every query shape"
    );
    assert!(!otp_loops.is_empty(), "the OTP oracle printed no loops");
    let mut failures = Vec::new();
    for (name, (otp_switches, _)) in &otp_loops {
        let (switches, reductions) = dream_loops[name];
        if otp_switches.abs() > SLOT_EXIT_NOISE {
            failures.push(format!(
                "{name}: the OTP oracle itself moved context_switches by {otp_switches}"
            ));
        }
        if switches > SLOT_EXIT_NOISE {
            failures.push(format!(
                "{name}: DREAM opened {switches} extra slots in {ITERATIONS} iterations \
                 (OTP: {otp_switches})"
            ));
        }
        if !(-5..=3 * ITERATIONS).contains(&reductions) {
            failures.push(format!(
                "{name}: DREAM charged {reductions} reductions over control in {ITERATIONS} \
                 iterations (expected O(1) per query)"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));

    let parity_eval = "Ks = [{I, {v, I}} || I <- lists:seq(1, 64)], \
                       M = maps:from_list(Ks), Key = 32, \
                       Missing = 99, \
                       A = {v, {3, a, [3, a]}}, B = {v, {3, a, [3, a]}}, C = {v, {3, b, [3, b]}}, \
                       io:format(\"MAPQ_RES=~w~n\", [{maps:is_key(Key, M), maps:is_key(Missing, M), \
                                                     erlang:is_map_key(Key, M), maps:get(Key, M), \
                                                     (case M of #{Key := V} -> V; _ -> none end), \
                                                     A =:= B, A =/= C}]), \
                       halt().";
    let (otp_res, dream_res) = run_eval(otp.root(), &dir, parity_eval);
    assert_eq!(
        dream_res.trim(),
        otp_res.trim(),
        "bounded map query results diverged from OTP"
    );
}
