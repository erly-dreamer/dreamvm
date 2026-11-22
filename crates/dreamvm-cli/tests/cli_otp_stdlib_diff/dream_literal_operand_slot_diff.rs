//! A module literal used as an operand must not leave the instruction, and
//! must charge the reductions OTP charges.
//!
//! In OTP `move` of a literal is a register copy of a tagged pointer into the
//! module's literal area (`erts/emulator/beam/emu/instrs.tab`, `move`), so
//! passing a literal tuple, map, binary or list as an argument, or as a tuple
//! element, costs no reduction and opens no process slot. DREAM counts every
//! opened slot in `statistics(context_switches)` and its work debits in
//! `process_info(self(), reductions)`.
//!
//! The probe (`literal_operand_corpus:loops/0`) runs 1000 iterations of each
//! shape (after one unmeasured call that lets a first copy happen, since a
//! collection discards a process's copies) and prints the raw counters. Each shape's reductions, relative to the
//! `atoms` loop that makes the same call with no literal (or the empty `bare` loop for the shapes that make no call), must equal OTP's
//! exactly. (The raw counts differ by a few reductions of unrelated startup
//! work, which the baseline removes.)
//! OTP's `context_switches` moves by a unit or two from unrelated runtime
//! activity, so the slot count is allowed a few per thousand iterations; a
//! literal that exits its slot costs about ten.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use support::tempdir;

const CORPUS: &str = include_str!("../support/literal_operand_corpus.erl");
const MODULE: &str = "literal_operand_corpus";
const ITERATIONS: i64 = 1000;
const SLOT_EXIT_NOISE: i64 = 5;

/// `(context_switches, reductions)` per loop name.
type Loops = BTreeMap<String, (i64, i64)>;

fn run_loops(otp_root: &Path) -> (Loops, Loops) {
    let dir = tempdir("literal-operand");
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

/// The loop whose reductions a shape is measured against: the same call with no
/// literal, or for the two shapes that make no call, the empty loop.
fn baseline_of(name: &str) -> &'static str {
    match name {
        "bare" => "bare",
        "literal_element" | "literal_returned" => "bare",
        _ => "atoms",
    }
}

#[test]
fn literal_operands_stay_in_the_slot_and_charge_what_otp_charges() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let (otp, dream) = run_loops(otp.root());
    assert_eq!(
        otp.keys().collect::<Vec<_>>(),
        dream.keys().collect::<Vec<_>>(),
        "both engines must report every literal shape"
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
                "{name}: DREAM charged {reductions} reductions more than the atoms loop in \
                 {ITERATIONS} iterations (OTP: {otp_reductions})"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
