//! A BIF that builds its result across several slices must charge the
//! reductions OTP charges for the BIF's own work, not for the heap the result
//! lands in.
//!
//! `process_info(self(), reductions)` and `statistics(reductions)` are
//! observable, and every 4,000 reductions is a scheduler slot, so a BIF that
//! bills the memory it writes rather than the input it walks opens slots OTP
//! does not. The probe (`yielding_bif_reductions_corpus:main/0`) prints the
//! reductions one call costs in a process whose heap is large enough that no
//! collection (which both VMs bill separately) happens during the run.

mod support;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use support::tempdir;

const CORPUS: &str = include_str!("support/yielding_bif_reductions_corpus.erl");
const MODULE: &str = "yielding_bif_reductions_corpus";

fn run(otp_root: &Path) -> (BTreeMap<String, i64>, BTreeMap<String, i64>) {
    let dir = tempdir("yielding-bif-reductions");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:main(), halt().");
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

/// `YBIFRED <case> <reductions>` lines.
fn parse(output: &str) -> BTreeMap<String, i64> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.strip_prefix("YBIFRED ")?.split_whitespace();
            Some((fields.next()?.to_owned(), fields.next()?.parse().ok()?))
        })
        .collect()
}

/// How far DREAM may sit from OTP, as a fraction, and why. A case absent from
/// this table must agree to rounding: two percent or three reductions.
const RESIDUALS: &[(&str, f64, &str)] = &[
    (
        "md5_200k",
        0.05,
        "DREAM bills a trailing partial round as a whole reduction",
    ),
    (
        "maps_from_list",
        0.45,
        "OTP bills its hash-array build at about 0.8 reductions an association, DREAM one an association read",
    ),
    (
        "binary_split_all",
        0.2,
        "OTP's single-byte search is a memchr whose per-hit cost varies with the haystack",
    ),
    (
        "binary_matches",
        0.2,
        "OTP's Boyer-Moore search is a memchr whose per-hit cost varies with the haystack",
    ),
    (
        "lists_reverse_600k",
        0.55,
        "OTP bills 60 cells a reduction on its allocating path and 40 on its in-heap path; DREAM bills 40",
    ),
    (
        "characters_to_binary",
        0.1,
        "OTP bills the size pass at a fifth of a unit a character; DREAM counts it in whole slice work",
    ),
    (
        "phash2_ints",
        0.05,
        "DREAM's hasher counts begin, end and leaf events; two of them stand for one OTP iteration",
    ),
    (
        "phash2_chain",
        0.2,
        "DREAM's hasher counts begin, end and leaf events; two of them stand for one OTP iteration",
    ),
    (
        "phash2_binary",
        0.3,
        "DREAM's hasher counts begin, end and leaf events; two of them stand for one OTP iteration",
    ),
];

fn allowance(name: &str, otp: i64) -> f64 {
    let fraction = RESIDUALS
        .iter()
        .find(|(case, _, _)| *case == name)
        .map_or(0.02, |(_, fraction, _)| *fraction);
    (otp as f64 * fraction).max(3.0)
}

#[test]
fn yielding_bifs_charge_otp_reductions() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let (otp, dream) = run(otp.root());
    assert!(!otp.is_empty(), "the OTP oracle printed no rows");
    assert_eq!(
        otp.keys().collect::<Vec<_>>(),
        dream.keys().collect::<Vec<_>>(),
        "both engines must report every case"
    );
    let failures: Vec<_> = otp
        .iter()
        .filter(|(name, otp)| ((dream[*name] - **otp) as f64).abs() > allowance(name, **otp))
        .map(|(name, otp)| format!("{name}: charged {} reductions (OTP: {otp})", dream[name]))
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
