//! Differential: `open_port/2` program names, arguments and directories that are
//! not UTF-8 or hold NUL, DREAM vs the pinned OTP 29.
//!
//! OTP converts each of them with `erts_convert_filename_to_encoding` /
//! `erts_convert_filename_to_native` (`erts/emulator/beam/erl_bif_port.c`): a
//! binary is a raw filename and reaches the OS byte for byte up to its first NUL,
//! where the C string ends; a character list is encoded in the native filename
//! encoding (`+fnu` UTF-8, `+fnl` one byte per character, at most 255) and may
//! not hold NUL. So `{spawn_executable, <<"dir", 255, ...>>}`,
//! `{args, [<<"a", 255, "b">>]}`, `{arg0, Bin}`, `{cd, Bin}` and `{spawn, Bin}`
//! all open, a linked-in driver is still chosen by the first word of a command
//! with raw bytes after it, and `port_info(Port, name)` lists the command's
//! bytes one character each. An iolist argument and a non-UTF-8 environment
//! value stay `badarg`.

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
    named("spawn_name", <<"cat #", 255>>),
    named("spawn_name_list", [$c, $a, $t, $\s, $#, 255]),
    named("spawn_name_nul", <<"cat #", 0, "zz">>),
    run("arg_latin1_range", {spawn_executable, Printf}, [{args, ["%s|", [$a, 255]]}]),
    run("arg_binary_nul", {spawn_executable, Printf}, [{args, ["%s|", <<"a", 255, 0, "b">>]}]),
    run("arg_charlist_nul", {spawn_executable, Printf}, [{args, ["%s|", [$a, 0, $b]]}]),
    run("exe_binary_nul", {spawn_executable, <<"/bin/printf", 0, "zz">>}, [{args, ["x"]}]),
    run("spawn_binary_nul", {spawn, <<"printf y", 0, "zz">>}, []),
    run("cd_binary_nul", {spawn_executable, "/bin/sh"},
        [{cd, <<Dir/binary, 0, "zz">>}, {args, ["-c", "basename \"$PWD\""]}]),
    run("arg0_binary_nul", {spawn_executable, "/bin/sh"},
        [{arg0, <<"q", 0, "w">>}, {args, ["-c", "printf '%s' \"$0\""]}]),
    driver("spawn_driver_raw", {spawn_driver, <<"ram_file_drv ", 255>>}),
    driver("spawn_raw_driver", {spawn, <<"ram_file_drv ", 255>>}),
    halt(0).

%% `port_info(Port, name)` of a shell command that keeps the port open: the shell
%% reads what follows `#` as a comment, so `cat` waits for `port_close/1`.
named(Tag, Command) ->
    P = open_port({spawn, Command}, []),
    io:format("~s -> ~w~n", [Tag, erlang:port_info(P, name)]),
    port_close(P).

%% A linked-in driver opened by name, with raw bytes after the name.
driver(Tag, Name) ->
    R = try open_port(Name, [binary]) of
            P -> Info = erlang:port_info(P, name), port_close(P), Info
        catch C:E -> {C, E}
        end,
    io:format("~s -> ~w~n", [Tag, R]).
"##;
const MODULE: &str = "dream_port_raw_filename_probe";

/// The `Tag -> Term` lines a probe run printed.
fn verdicts(stdout: &str) -> Vec<&str> {
    stdout
        .lines()
        .filter(|line| line.contains(" -> "))
        .collect()
}

/// Runs the probe under `flag` (`+fnu` or `+fnl`) on the pinned OTP and on DREAM,
/// checks that the oracle printed each of `oracle_lines`, and returns both outputs.
fn run_probe(flag: &str, oracle_lines: &[&str]) -> Option<(String, String)> {
    let otp = support::canonical_otp()?;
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
        .args([flag, "-noshell", "-pa", "."])
        .args(["-eval", &eval]));
    for line in oracle_lines {
        assert!(
            verdicts(&oracle).contains(line),
            "the pinned OTP oracle changed shape, missing {line}:\n{oracle}"
        );
    }
    let observed = run(Command::new(support::dream_bin())
        .args(["erl", flag, "-noshell", "-pa", "."])
        .args(["-eval", &eval]));
    Some((oracle, observed))
}

/// Raw bytes and NUL bytes in program names, arguments, directories and driver
/// commands, which do not depend on the filename encoding.
const ENCODING_FREE_LINES: &[&str] = &[
    "arg_binary -> {0,<<97,255,98,124>>}",
    "arg_iolist -> {error,badarg}",
    "exe_binary -> {0,<<100,105,114,255,47,114,117,110,255,124,120,255,124>>}",
    "arg0_binary -> {0,<<122,255>>}",
    "cd_binary -> {0,<<100,105,114,255,10>>}",
    "spawn_binary -> {0,<<255>>}",
    "env_binary -> {error,badarg}",
    "spawn_name -> {name,[99,97,116,32,35,255]}",
    "spawn_name_nul -> {name,[99,97,116,32,35]}",
    "arg_binary_nul -> {0,<<97,255,124>>}",
    "arg_charlist_nul -> {error,badarg}",
    "exe_binary_nul -> {0,<<120>>}",
    "spawn_binary_nul -> {0,<<121>>}",
    "cd_binary_nul -> {0,<<100,105,114,255,10>>}",
    "arg0_binary_nul -> {0,<<113>>}",
    "spawn_driver_raw -> {name,[114,97,109,95,102,105,108,101,95,100,114,118,32,255]}",
    "spawn_raw_driver -> {name,[114,97,109,95,102,105,108,101,95,100,114,118,32,255]}",
];

#[cfg(unix)]
#[test]
fn open_port_passes_raw_filename_bytes_like_otp() {
    let utf8_lines = [
        "arg_charlist -> {0,<<97,195,191,228,184,173,124>>}",
        "arg_latin1_range -> {0,<<97,195,191,124>>}",
        "spawn_name_list -> {name,[99,97,116,32,35,195,191]}",
    ];
    let lines: Vec<&str> = ENCODING_FREE_LINES
        .iter()
        .copied()
        .chain(utf8_lines)
        .collect();
    let Some((oracle, observed)) = run_probe("+fnu", &lines) else {
        return;
    };
    assert_eq!(
        verdicts(&observed),
        verdicts(&oracle),
        "DREAM diverged from the pinned OTP oracle.\nDREAM:\n{observed}\nOTP:\n{oracle}"
    );
}

/// Under `+fnl` a character list is one byte per character, and a character
/// above 255 cannot be encoded.
#[cfg(unix)]
#[test]
fn open_port_encodes_charlists_in_latin1_under_fnl_like_otp() {
    let latin1_lines = [
        "arg_charlist -> {error,badarg}",
        "arg_latin1_range -> {0,<<97,255,124>>}",
        "spawn_name_list -> {name,[99,97,116,32,35,255]}",
    ];
    let lines: Vec<&str> = ENCODING_FREE_LINES
        .iter()
        .copied()
        .chain(latin1_lines)
        .collect();
    let Some((oracle, observed)) = run_probe("+fnl", &lines) else {
        return;
    };
    assert_eq!(
        verdicts(&observed),
        verdicts(&oracle),
        "DREAM diverged from the pinned OTP oracle.\nDREAM:\n{observed}\nOTP:\n{oracle}"
    );
}
