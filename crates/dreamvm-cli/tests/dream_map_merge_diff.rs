//! `maps:merge/2` of hash tries follows OTP's structural merge
//! (`hashmap_merge`): overlapping, disjoint, identical, nested and
//! flatmap-with-trie operands give OTP's map, return an argument unchanged
//! exactly when OTP does, and bill OTP's reductions.

mod support;

use std::process::Command;
use support::tempdir;

const CORPUS: &str = include_str!("support/map_merge_corpus.erl");
const MODULE: &str = "map_merge_corpus";

#[test]
fn maps_merge_of_tries_matches_otp_including_reductions() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let dir = tempdir("map-merge");
    support::erlc(
        &otp.root().join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:main(), halt().");
    let run = |command: &mut Command| {
        let output = support::output_bounded(command, std::time::Duration::from_secs(60));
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
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval]));
    assert_eq!(
        expected.lines().count(),
        10,
        "OTP oracle output: {expected}"
    );
    assert!(
        expected.lines().all(|line| line.starts_with("MG ")),
        "the pinned OTP merges every case: {expected}"
    );
    let actual = run(Command::new(support::dream_bin())
        .env("DREAM_OTP_ROOT", otp.root())
        .arg("erl")
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval]));
    assert_eq!(actual, expected);
}
