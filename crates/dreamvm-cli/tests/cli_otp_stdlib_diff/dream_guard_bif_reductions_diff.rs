//! Guard-capable BIFs run in a single scheduler turn (zero spurious
//! schedule-outs), charge `O(1)` call-baseline reductions, and return exact
//! OTP-equivalent results.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use support::tempdir;

const CORPUS: &str = include_str!("../support/guard_bif_corpus.erl");
const MODULE: &str = "guard_bif_corpus";
const ITERATIONS: i64 = 1000;
const SLOT_EXIT_NOISE: i64 = 5;

/// `(context_switches, reductions)` per loop name.
type Loops = BTreeMap<String, (i64, i64)>;

fn run_eval(otp_root: &Path, dir: &Path, eval: &str) -> (String, String) {
    let otp = Command::new(support::tool_bin(otp_root, "erl"))
        .args(["-noshell", "-pa"])
        .arg(dir)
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
    let dream = Command::new(support::dream_bin())
        .arg("erl")
        .args(["-noshell", "-pa"])
        .arg(dir)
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
fn guard_bifs_complete_in_single_turn_with_constant_overhead_and_exact_results() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let dir = tempdir("guard-bif");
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
        "both engines must report every guard BIF"
    );
    assert!(!otp_loops.is_empty(), "the OTP oracle printed no loops");
    let mut failures = Vec::new();
    for (name, (otp_switches, _)) in &otp_loops {
        let (switches, dream_raw) = dream_loops[name];
        let reductions = dream_raw - dream_loops["bare"].1;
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
        if !(-5..=2 * ITERATIONS).contains(&reductions) {
            failures.push(format!(
                "{name}: DREAM charged {reductions} extra reductions over empty loop in \
                 {ITERATIONS} iterations (expected O(1) per call)"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));

    let parity_eval = "T = {1, 2, 3}, L = [1, 2, 3], I = -5, B = <<\"abcdef\">>, M = #{a => 1, b => 2}, \
                       io:format(\"GUARD_RES=~w~n\", [{1 + element(2, T), hd(L), tl(L), tuple_size(T), \
                                                      abs(I), byte_size(B), map_size(M), \
                                                      erlang:is_atom(L), is_pid(self())}]), \
                       halt().";
    let (otp_res, dream_res) = run_eval(otp.root(), &dir, parity_eval);
    assert_eq!(
        dream_res.trim(),
        otp_res.trim(),
        "guard BIF results diverged from OTP"
    );
}
