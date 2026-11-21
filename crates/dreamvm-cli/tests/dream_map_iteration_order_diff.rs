//! Maps list their associations in OTP's order however they are listed:
//! `maps:keys/1` and `maps:values/1` of a large map build their list across
//! the caller's turns, while `maps:to_list/1`, `maps:fold/3`, iterators and
//! comprehensions step through `erts_internal:map_next/3`. Each must give
//! the same sequence, and that sequence must be the pinned OTP's, for keys
//! of every type and for maps large enough to give up many turns.

mod support;

use std::process::Command;
use support::tempdir;

const CORPUS: &str = include_str!("support/map_iteration_order_corpus.erl");
const MODULE: &str = "map_iteration_order_corpus";

#[test]
fn every_map_listing_follows_otp_order() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let dir = tempdir("map-iteration-order");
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
        21,
        "OTP oracle output: {expected}"
    );
    assert!(
        expected.lines().all(|line| line.ends_with("same=true")),
        "the pinned OTP lists a map one way: {expected}"
    );
    let actual = run(Command::new(support::dream_bin())
        .env("DREAM_OTP_ROOT", otp.root())
        .arg("erl")
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval]));
    assert_eq!(actual, expected);
}
