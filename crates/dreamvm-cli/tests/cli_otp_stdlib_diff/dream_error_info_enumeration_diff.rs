//! Differential: EEP-54 `error_info` for `erlang`, `unicode`, `os`, `re`,
//! `atomics`, `counters` and `persistent_term`, DREAM vs the pinned OTP 29.
//!
//! ## How this set was chosen
//!
//! By ENUMERATION, not by sampling. Eighteen upstream suites define an
//! `error_info/1` case; eleven of them drive it through `error_info_lib`, and
//! the rest carry a private copy of the same helper. Replacing that helper with
//! one that PRINTS each `{Module, Function, Args}` triple's rendered exception
//! instead of asserting on it turns every one of those suites into a probe that
//! runs unchanged on both engines. Across the thirteen suites that run without
//! a live peer node that is 828 calls, and it is the only way to tell a fixed
//! function from a fixed *shape*.
//!
//! Two shapes accounted for every divergence closed here, and both are about
//! the MAP rather than the class or reason -- DREAM raised `badarg` with the
//! right reason throughout:
//!
//! 1. **The `error_info` marker was missing** on functions OTP implements in
//!    ERLANG. `save_stacktrace` stamps `#{module => FormatModule}` onto
//!    `bif.tab` entries; OTP's own stdlib and kernel sources produce the same
//!    shape by hand via `badarg_with_info/1` and `error_with_info/2`. DREAM
//!    implements those functions natively, so nothing supplied the marker and
//!    every `*** argument N: ...` line disappeared. `unicode:characters_to_*`'s
//!    `/1` and `/3` shells, `os:cmd/1,2`, `os:getenv/2`, `os:perf_counter/1`,
//!    `re:replace/3,4`, `re:split/2,3`, `atomics:new/2`, `atomics:sub/3`,
//!    `atomics:sub_get/3` and all six exported `counters` functions were in
//!    that set. `persistent_term` was the same hole reached differently: its
//!    BIFs are served by a dedicated intercept that returned the exception
//!    without passing the stamping site at all.
//!
//! 2. **The `cause` key was missing.** `erl_kernel_errors:format_os_error/3`
//!    and `erl_stdlib_errors:format_re_error/3` branch on `cause => badopt`,
//!    and the branches are not additive: `os:cmd/2` explains argument 2 under
//!    it and argument 1 without it, `os:set_signal/2` argument 2 under it and
//!    argument 1 without it. A missing cause does not lose a line, it blames
//!    the wrong argument.
//!
//! Enumeration also found what a message-shaped reading would have missed:
//! `os:getenv/1`, `os:putenv/2` and `os:unsetenv/1` ACCEPTED binaries, `=` in a
//! name, and NUL bytes, where OTP raises; and `re:run/3` silently ignored an
//! unrecognised option list, answering a match where OTP raises. Those are
//! behaviour bugs that happened to surface through an `error_info` case.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

fn run(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    let out = command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_error_info_probe:main()."])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn dream_bif_error_info_maps_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("error-info-enumeration");
    std::fs::write(
        dir.join("dream_error_info_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("dream_error_info_probe"),
    )
    .expect("write committed probe without exposing unrelated fixture modules");

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = support::verdicts(&oracle, "=>");

    // State the oracle's own claim explicitly, so a future OTP that stopped
    // attaching a marker or a cause fails here rather than quietly turning the
    // comparison into a tautology. One line per shape the fix restored.
    for expected in [
        // Shape 1: the Erlang-implemented wrappers' marker.
        "*** argument 1: not valid character data (an iodata term)",
        "*** argument 1: not a list of characters",
        "*** argument 3: not a valid replacement",
        "*** argument 1: invalid atomics reference",
        "*** argument 1: atomics array size reached a system limit",
        "*** argument 1: no persistent term stored with this key",
        // Shape 2: the `badopt` cause selecting the other formatter branch.
        "*** argument 2: not a map",
        "*** argument 2: invalid signal handling option",
        "*** argument 2: invalid options",
        "*** argument 3: invalid options",
        "*** argument 4: invalid options",
        "*** argument 1: invalid packet type",
        "*** argument 1: invalid system flag",
        "*** argument 1: invalid monitor type",
        "*** argument 2: not an atom",
        "*** argument 2: invalid spawn option",
        "*** argument 2: invalid match specification",
        "*** argument 1: not a valid tracee specification",
        "in function  erlang:hibernate/3",
        "spawn_request_options => {true,low,normal}",
        "*** argument 1: process is not suspended or is not alive",
        "suspend_resume_order => {nested,normal}",
        "*** argument 2: invalid value for this system flag",
        // Validation the enumeration found missing outright.
        r#"*** argument 1: "=" characters is not allowed in environment variable names"#,
        "*** argument 1: not a list",
        // Multi-arg blame and error causes across local erlang BIFs.
        "*** argument 1: not an integer",
        "*** argument 2: not a tuple",
        "*** argument 1: not a binary",
        "*** argument 2: not a valid {Pos,Length} tuple",
        "*** argument 3: not an integer",
        "*** argument 1: out of range",
        "*** argument 1: not an iodata term",
        "*** argument 1: not an iolist term",
        "*** argument 1: not a bitstring list",
        "direct:bif:element/2 =>",
        "direct:gcbif:binary_part/2 =>",
        "direct:callext:insert_element/3 =>",
        "direct:apply2:element/2 =>",
        "direct:apply3:binary_part/2 =>",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "the pinned OTP oracle must report {expected:?}; it said:\n{oracle_verdicts}"
        );
    }

    let dream = run(support::dream_bin(), true, &otp_root, &dir);
    assert_eq!(
        support::verdicts(&dream, "=>"),
        oracle_verdicts,
        "DREAM's BIF `error_info` maps must match OTP.\nDREAM raw output:\n{dream}"
    );
}
