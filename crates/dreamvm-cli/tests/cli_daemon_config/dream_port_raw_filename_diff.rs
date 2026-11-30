//! Differential: `open_port/2` program names, arguments and directories that are
//! not UTF-8, DREAM vs the pinned OTP 29.
//!
//! OTP converts each of them with `erts_convert_filename_to_encoding` /
//! `erts_convert_filename_to_native` (`erts/emulator/beam/erl_bif_port.c`): a
//! binary is a raw filename and reaches the OS byte for byte, while a character
//! list is encoded in the native filename encoding (UTF-8 here). So
//! `{spawn_executable, <<"dir", 255, ...>>}`, `{args, [<<"a", 255, "b">>]}`,
//! `{arg0, Bin}`, `{cd, Bin}` and `{spawn, Bin}` all open, and
//! `port_info(Port, name)` lists the command's bytes one character each.
//! An iolist argument and a non-UTF-8 environment value stay `badarg`.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;
use support::tempdir;

const PROBE: &str = r##"-module(dream_port_raw_filename_probe).
-export([main/0]).

run(Tag, Name, Opts) ->
    R = try open_port(Name, [binary, exit_status, use_stdio, stderr_to_stdout | Opts]) of
            P -> collect(P, <<>>)
        catch C:E -> {C, E}
        end,
    io:format("~s -> ~w~n", [Tag, R]).

collect(P, Acc) ->
    receive
        {P, {data, D}} -> collect(P, <<Acc/binary, D/binary>>);
        {P, {exit_status, S}} -> {S, Acc}
    after 5000 -> timeout
    end.

main() ->
    Dir = <<"dir", 255>>,
    Exe = <<Dir/binary, "/run", 255>>,
    _ = file:make_dir(Dir),
    ok = file:write_file(Exe, <<"#!/bin/sh\nprintf '%s|' \"$0\" \"$@\"\n">>),
    ok = file:change_mode(Exe, 8#755),
    Printf = "/bin/printf",
    run("arg_binary", {spawn_executable, Printf}, [{args, [<<"%s|">>, <<"a", 255, "b">>]}]),
    run("arg_charlist", {spawn_executable, Printf}, [{args, ["%s|", [$a, 255, 16#4e2d]]}]),
    run("arg_iolist", {spawn_executable, Printf}, [{args, ["%s|", [<<"a", 255>>, "b"]]}]),
    run("exe_binary", {spawn_executable, Exe}, [{args, [<<"x", 255>>]}]),
    run("exe_charlist", {spawn_executable, binary_to_list(Exe)}, []),
    run("arg0_binary", {spawn_executable, "/bin/sh"},
        [{arg0, <<"z", 255>>}, {args, ["-c", "printf '%s' \"$0\""]}]),
    run("cd_binary", {spawn_executable, "/bin/sh"},
        [{cd, Dir}, {args, ["-c", "basename \"$PWD\""]}]),
    run("spawn_binary", {spawn, <<"printf '%s' ", 255>>}, []),
    run("env_binary", {spawn_executable, "/usr/bin/env"}, [{env, [{"ZZ", <<"q", 255>>}]}]),
    %% The shell reads the 255 byte as part of a comment, so `cat` keeps the port
    %% open until `port_close/1` ends its input.
    Named = open_port({spawn, <<"cat #", 255>>}, []),
    io:format("spawn_name -> ~w~n", [erlang:port_info(Named, name)]),
    port_close(Named),
    halt(0).
"##;
const MODULE: &str = "dream_port_raw_filename_probe";

/// The `Tag -> Term` lines a probe run printed.
fn verdicts(stdout: &str) -> Vec<&str> {
    stdout
        .lines()
        .filter(|line| line.contains(" -> "))
        .collect()
}

#[cfg(unix)]
#[test]
fn open_port_passes_raw_filename_bytes_like_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let dir = tempdir("port-raw-filename");
    support::erlc(
        &otp.root().join("bin").join("erlc"),
        &dir,
        &[(MODULE, PROBE)],
    );
    let eval = format!("{MODULE}:main().");
    let run = |command: &mut Command| {
        let output = support::output_bounded(
            command
                .current_dir(&*dir)
                .env("ERL_CRASH_DUMP", "/dev/null"),
            Duration::from_secs(60),
        );
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success(),
            "probe failed: {:?}\nstdout:\n{stdout}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        stdout
    };
    let oracle = run(Command::new(support::tool_bin(otp.root(), "erl"))
        .args(["-noshell", "-pa", "."])
        .args(["-eval", &eval]));
    let expected = verdicts(&oracle);
    for line in [
        "arg_binary -> {0,<<97,255,98,124>>}",
        "arg_charlist -> {0,<<97,195,191,228,184,173,124>>}",
        "arg_iolist -> {error,badarg}",
        "exe_binary -> {0,<<100,105,114,255,47,114,117,110,255,124,120,255,124>>}",
        "arg0_binary -> {0,<<122,255>>}",
        "cd_binary -> {0,<<100,105,114,255,10>>}",
        "spawn_binary -> {0,<<255>>}",
        "env_binary -> {error,badarg}",
        "spawn_name -> {name,[99,97,116,32,35,255]}",
    ] {
        assert!(
            expected.contains(&line),
            "the pinned OTP oracle changed shape, missing {line}:\n{oracle}"
        );
    }
    let observed = run(Command::new(support::dream_bin())
        .args(["erl", "-noshell", "-pa", "."])
        .args(["-eval", &eval]));
    assert_eq!(
        verdicts(&observed),
        expected,
        "DREAM diverged from the pinned OTP oracle.\nDREAM:\n{observed}\nOTP:\n{oracle}"
    );
}
