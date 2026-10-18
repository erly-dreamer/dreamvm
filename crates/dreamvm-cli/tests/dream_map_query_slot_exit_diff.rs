//! Bounded map queries and exact equality must not leave the scheduler slot,
//! and must charge the reductions OTP charges.
//!
//! OTP decides `maps:is_key/2`, `erlang:is_map_key/2`, `maps:get/2`, a
//! `#{Key := _}` match and `=:=` on compound keys without yielding and without
//! charging a reduction. DREAM counts every opened process slot in
//! `statistics(context_switches)`, so a query that is not decided inside the
//! running slot shows up there, and its work debits show up in
//! `process_info(self(), reductions)`.
//!
//! The probe (`map_query_corpus:loops/0`) runs 1000 iterations of each query
//! shape over flat, `from_list` HAMT and put-built HAMT maps, and prints the
//! difference to an empty loop of the same shape. OTP's `context_switches`
//! counter moves by a unit or two from unrelated runtime activity, so the
//! assertion allows a few per thousand iterations rather than zero; a query
//! that exits its slot costs at least one per iteration.

mod support;

use std::collections::BTreeMap;
use std::process::Command;
use support::{otp_root, tempdir};

const CORPUS: &str = include_str!("support/map_query_corpus.erl");
const MODULE: &str = "map_query_corpus";
const ITERATIONS: i64 = 1000;
const SLOT_EXIT_NOISE: i64 = 5;

/// `(context_switches, reductions)` per loop name.
type Loops = BTreeMap<String, (i64, i64)>;

fn run_loops() -> (Loops, Loops) {
    let otp_root = otp_root().expect("pinned OTP is required for this differential");
    let dir = tempdir("map-query-slot-exit");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:loops(), halt().");
    let otp = Command::new(support::tool_bin(&otp_root, "erl"))
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval])
        .output()
        .expect("run OTP erl");
    let dream = Command::new(support::dream_bin())
        .arg("erl")
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval])
        .output()
        .expect("run dreamvm erl");
    (
        parse(&String::from_utf8_lossy(&otp.stdout)),
        parse(&String::from_utf8_lossy(&dream.stdout)),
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

/// Loops that build maps with `maps:put/3` or `maps:from_list/1`. They are
/// map updates, not queries: they allocate a result, which is a separate lane.
const UPDATE_LOOPS: [&str; 2] = ["sets_add_element", "sets_from_list"];

fn assert_loops_match_otp(select: impl Fn(&str) -> bool) {
    if otp_root().is_none() {
        return;
    }
    let (otp, dream) = run_loops();
    assert_eq!(
        otp.keys().collect::<Vec<_>>(),
        dream.keys().collect::<Vec<_>>(),
        "both engines must report every query shape"
    );
    assert!(!otp.is_empty(), "the OTP oracle printed no loops");
    let mut failures = Vec::new();
    for (name, (otp_switches, otp_reductions)) in otp.iter().filter(|(name, _)| select(name)) {
        let (switches, reductions) = dream[name];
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
        if reductions != *otp_reductions {
            failures.push(format!(
                "{name}: DREAM charged {reductions} reductions in {ITERATIONS} iterations \
                 (OTP: {otp_reductions})"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn bounded_map_queries_stay_in_the_slot_like_otp() {
    assert_loops_match_otp(|name| !UPDATE_LOOPS.contains(&name));
}

#[test]
#[ignore = "map updates charge engine debits and are tracked in the backlog"]
fn bounded_map_updates_stay_in_the_slot_like_otp() {
    assert_loops_match_otp(|name| UPDATE_LOOPS.contains(&name));
}
