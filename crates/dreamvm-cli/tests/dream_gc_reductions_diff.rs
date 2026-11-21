//! A collection costs the process it collects OTP's reductions.
//!
//! OTP bills each collection `gc_cost` (`erl_gc.c`): a tenth of the words it
//! left live plus a hundredth of the words a resize of the heap block moved.
//! The probe (`gc_reductions_corpus:main/0`) measures a process's reductions
//! across a collection it asks for, major and minor, across hibernation,
//! across a collection another process asks for, and across the copy of a
//! released `persistent_term` value it holds. Each keeps a few thousand words
//! live, so the cost is hundreds of reductions; DREAM's terms are not all
//! OTP's size, so each row may differ by a fiftieth.

mod support;

use std::process::Command;
use support::tempdir;

const CORPUS: &str = include_str!("support/gc_reductions_corpus.erl");
const MODULE: &str = "gc_reductions_corpus";

/// `(case, reductions)` of each `GCREDS <case> <reductions>` line.
fn rows(output: &[u8]) -> Vec<(String, i64)> {
    String::from_utf8_lossy(output)
        .lines()
        .filter_map(|line| {
            let mut fields = line.strip_prefix("GCREDS ")?.split(' ');
            let case = fields.next()?.to_owned();
            let reductions = fields.next()?.parse().ok()?;
            Some((case, reductions))
        })
        .collect()
}

#[test]
fn collections_cost_otps_reductions() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let otp_root = otp.root();
    let dir = tempdir("gc-reductions");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:main(), halt().");
    let wall = std::time::Duration::from_secs(30);
    let expected = support::output_bounded(
        Command::new(support::tool_bin(otp_root, "erl"))
            .args(["+S", "1:1", "-noshell", "-pa"])
            .arg(&*dir)
            .args(["-eval", &eval]),
        wall,
    );
    let actual = support::output_bounded(
        Command::new(support::dream_bin())
            .arg("erl")
            .args(["-noshell", "-pa"])
            .arg(&*dir)
            .args(["-eval", &eval])
            .env("DREAM_SCHEDULERS", "1")
            .env("RUST_LOG", "off"),
        wall,
    );
    let expected = rows(&expected.stdout);
    assert_eq!(expected.len(), 6, "the pinned OTP printed every case");
    assert!(
        expected.iter().all(|(_, reds)| *reds >= 150),
        "the pinned OTP's collections dominate each case: {expected:?}"
    );
    let actual = rows(&actual.stdout);
    let cases = |rows: &[(String, i64)]| rows.iter().map(|(c, _)| c.clone()).collect::<Vec<_>>();
    assert_eq!(cases(&actual), cases(&expected), "DREAM printed every case");
    let wrong: Vec<_> = expected
        .iter()
        .zip(&actual)
        .filter(|((_, otp), (_, dream))| (dream - otp).abs() > otp / 50)
        .map(|((case, otp), (_, dream))| format!("{case}: OTP {otp}, DREAM {dream}"))
        .collect();
    assert!(wrong.is_empty(), "collection reductions differ: {wrong:#?}");
}
