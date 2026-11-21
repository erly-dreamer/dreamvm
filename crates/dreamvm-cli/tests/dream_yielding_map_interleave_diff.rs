//! Large map BIFs give up the scheduler while they build their result, as
//! OTP's trapping `maps:from_list/1`, `maps:from_keys/2`, `maps:merge/2`,
//! `maps:keys/1` and `maps:values/1` do, so other processes run in between;
//! so does `binary_to_term/1` of a large map, as OTP's trapping decode does.
//!
//! On one scheduler a sibling process runs only between the builder's slices.
//! The probe (`support/yielding_map_interleave_corpus.erl`) has the sibling
//! record that it ran while the builder was inside the call and collect the
//! builder's heap there, while the call is parked. The call's result must
//! still match OTP's exactly, including the order it lists keys in. The calls
//! are made both from interpreted code and from a function hot enough for
//! the JIT, as tail and non-tail calls.

mod support;

use std::process::Command;
use support::tempdir;

const CORPUS: &str = include_str!("support/yielding_map_interleave_corpus.erl");
const MODULE: &str = "yielding_map_interleave_corpus";

#[test]
fn a_sibling_runs_and_collects_while_a_large_map_bif_is_parked_like_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let dir = tempdir("yielding-map-interleave");
    support::erlc(
        &otp.root().join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:main(), halt().");
    let run = |command: &mut Command| {
        let output = support::output_bounded(command, std::time::Duration::from_secs(75));
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success(),
            "probe failed: {:?}\nstdout:\n{stdout}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        stdout
    };
    let expected = run(Command::new(support::tool_bin(otp.root(), "erl"))
        .args(["+S", "1:1", "-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval]));
    assert_eq!(expected.lines().count(), 8, "OTP oracle output: {expected}");
    assert!(
        expected
            .lines()
            .all(|line| line.ends_with("sibling_ran_inside=true")),
        "the pinned OTP must yield inside every call: {expected}"
    );
    let actual = run(Command::new(support::dream_bin())
        .env("DREAM_OTP_ROOT", otp.root())
        .arg("erl")
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval])
        .env("DREAM_SCHEDULERS", "1"));
    assert_eq!(actual, expected);
}
