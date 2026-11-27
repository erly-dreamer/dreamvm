//! Differential: `erts_internal:purge_module/2` outside the code purger, DREAM
//! vs the pinned OTP.
//!
//! Only the system `erts_code_purger` process may drive a purge
//! (`beam_bif_load.c` raises `notsup` for any other caller, before it looks at
//! the arguments), so ordinary code cannot remove or reserve old code through
//! it. The purge protocol itself is exercised through `code:purge/1` and
//! `code:soft_purge/1`.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;

use support::{dream_bin, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_purge_module_probe).
-export([main/1]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

try_op(M, Op) ->
    try erts_internal:purge_module(M, Op)
    catch Class:Reason -> {Class, Reason}
    end.

main([Dir]) ->
    M = dream_purge_module_target,
    {ok, Bin} = file:read_file(filename:join(Dir, "dream_purge_module_target.beam")),
    {module, M} = code:load_binary(M, "v1", Bin),
    line("prepare_without_old", try_op(M, prepare)),
    {module, M} = code:load_binary(M, "v2", Bin),
    line("old_before", erlang:check_old_code(M)),
    line("prepare", try_op(M, prepare)),
    line("prepare_again", try_op(M, prepare)),
    line("abort_other", try_op(lists, abort)),
    line("abort", try_op(M, abort)),
    line("old_after_abort", erlang:check_old_code(M)),
    line("complete_unprepared", try_op(M, complete)),
    line("prepare_for_complete", try_op(M, prepare)),
    line("complete", try_op(M, complete)),
    line("old_after_complete", erlang:check_old_code(M)),
    line("current_after_complete", erlang:module_loaded(M)),
    line("complete_again", try_op(M, complete)),
    line("bad_op", try_op(M, bogus)),
    halt(0).
"#;

const TARGET_SRC: &str = r#"-module(dream_purge_module_target).
-export([value/0]).
value() -> 1.
"#;

fn run(dream: bool, otp: &std::path::Path, dir: &std::path::Path) -> String {
    let mut command = if dream {
        let mut c = Command::new(dream_bin());
        c.arg("erl");
        c
    } else {
        Command::new(otp.join("bin/erl"))
    };
    let output = command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-run", "dream_purge_module_probe", "main"])
        .arg(dir)
        .env("DREAMVM_OTP_ROOT", otp)
        .env("RUST_LOG", "off")
        .output()
        .expect("run purge_module probe");
    assert!(
        output.status.success(),
        "{} probe failed: {}{}",
        if dream { "DREAM" } else { "OTP" },
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn purge_module_outside_the_purger_matches_pinned_otp() {
    let Some(otp) = otp_root() else { return };
    let dir = tempdir("purge-module");
    support::erlc(
        &otp.join("bin/erlc"),
        &dir,
        &[
            ("dream_purge_module_probe", PROBE_SRC),
            ("dream_purge_module_target", TARGET_SRC),
        ],
    );
    let oracle = run(false, &otp, &dir);
    for expected in [
        "prepare -> {error,notsup}",
        "bad_op -> {error,notsup}",
        "old_after_complete -> true",
    ] {
        assert!(
            oracle.contains(expected),
            "OTP oracle drifted: {expected}\n{oracle}"
        );
    }
    assert_eq!(run(true, &otp, &dir), oracle);
}
