//! A collection costs the process it collects OTP's reductions.
//!
//! OTP bills each collection `gc_cost` (`erl_gc.c`): a tenth of the words it
//! left live plus a hundredth of the words a resize of the heap block moved.
//! The probe (`gc_reductions_corpus:main/0`) measures a process's reductions
//! across a collection it asks for, major and minor, across hibernation,
//! across a collection another process asks for, and across the copy of a
//! released `persistent_term` value it holds. It runs each case with a few
//! thousand words live and with none, and prints the difference, so the calls
//! and signals around the collection cancel and the rows must be OTP's
//! exactly.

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
        "the pinned OTP's collections cost each case hundreds of reductions: {expected:?}"
    );
    assert_eq!(
        rows(&actual.stdout),
        expected,
        "collection reductions differ from the pinned OTP's"
    );
}
