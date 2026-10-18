//! Guard-capable BIFs run by the `bif` and `gc_bif` instructions must charge
//! the reductions OTP charges, which is none.
//!
//! In OTP those instructions call the BIF in place: no reduction bump and no
//! slot, unlike a `call_ext` of the same BIF (`erts/emulator/beam/emu/bif_instrs.tab`,
//! `i_bif*`/`i_gc_bif*`, against `call_bif`). The probe
//! (`guard_bif_corpus:loops/0`) runs 1000 iterations per BIF and prints the raw
//! counters. Each loop's reductions, relative to the empty loop, must equal
//! OTP's exactly, and slots stay within a few per thousand iterations.

mod support;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use support::tempdir;

const CORPUS: &str = include_str!("support/guard_bif_corpus.erl");
const MODULE: &str = "guard_bif_corpus";
const ITERATIONS: i64 = 1000;
const SLOT_EXIT_NOISE: i64 = 5;

/// `(context_switches, reductions)` per loop name.
type Loops = BTreeMap<String, (i64, i64)>;

fn run_loops(otp_root: &Path) -> (Loops, Loops) {
    let dir = tempdir("guard-bif");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:loops(), halt().");
    let otp = Command::new(support::tool_bin(otp_root, "erl"))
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

/// Every shape is measured against the empty loop.
fn baseline_of(_name: &str) -> &'static str {
    "bare"
}

#[test]
fn guard_bifs_charge_nothing_and_stay_in_the_slot_like_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let (otp, dream) = run_loops(otp.root());
    assert_eq!(
        otp.keys().collect::<Vec<_>>(),
        dream.keys().collect::<Vec<_>>(),
        "both engines must report every guard BIF"
    );
    assert!(!otp.is_empty(), "the OTP oracle printed no loops");
    let mut failures = Vec::new();
    for (name, (otp_switches, otp_raw)) in &otp {
        let (switches, dream_raw) = dream[name];
        let baseline = baseline_of(name);
        let (otp_reductions, reductions) =
            (otp_raw - otp[baseline].1, dream_raw - dream[baseline].1);
        if otp_switches.abs() > SLOT_EXIT_NOISE {
            failures.push(format!(
                "{name}: the OTP oracle itself moved context_switches by {otp_switches}"
            ));
        }
        if switches > SLOT_EXIT_NOISE {
            failures.push(format!(
                "{name}: DREAM opened {switches} slots in {ITERATIONS} iterations \
                 (OTP: {otp_switches})"
            ));
        }
        if reductions != otp_reductions {
            failures.push(format!(
                "{name}: DREAM charged {reductions} reductions more than the empty loop in \
                 {ITERATIONS} iterations (OTP: {otp_reductions})"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
