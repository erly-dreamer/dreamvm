//! A large `term_to_binary/1,2` or `term_to_iovec/1` gives up the scheduler as
//! OTP's does, in the functions OTP's trap runs in.
//!
//! OTP's encoder traps to `erts_internal:term_to_binary_trap/1` whenever its
//! work budget runs out (`erts_term_to_binary_int` in `external.c`), and returns
//! through `erlang:bif_return_trap/2` when a collection is due after the trap
//! (`term_to_binary_trap_1`). That collection runs as the process is next
//! scheduled in, and its reductions (`gc_cost`, erl_gc.c) end that slice as
//! well, so the process leaves `bif_return_trap/2` twice. A `running` trace
//! reports those functions in the process's `out` and `in` events. The probe
//! (`term_to_binary_trap_corpus:main/0`) prints the distinct events of each call,
//! whether every `out` has its `in`, and how many `out`s are in
//! `bif_return_trap/2`; how many slices the encoding takes follows the
//! scheduler's slice, so it is not compared.

mod support;

use std::process::Command;
use support::tempdir;

const CORPUS: &str = include_str!("support/term_to_binary_trap_corpus.erl");
const MODULE: &str = "term_to_binary_trap_corpus";

/// `T2BTRAP <case> <events> <paired> <bif_return_trap outs>` lines.
fn rows(output: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(output)
        .lines()
        .filter(|line| line.starts_with("T2BTRAP "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn large_term_to_binary_traps_in_otps_functions() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let otp_root = otp.root();
    let dir = tempdir("term-to-binary-trap");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:main(), halt().");
    let wall = std::time::Duration::from_secs(60);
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
    assert_eq!(expected.len(), 3, "the pinned OTP printed every case");
    assert_eq!(
        rows(&actual.stdout),
        expected,
        "DREAM's stderr:\n{}",
        String::from_utf8_lossy(&actual.stderr)
    );
}
