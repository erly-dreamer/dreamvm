//! The selected default-session receive pattern compiler follows OTP 29.
//!
//! OTP `erl_bif_trace.c::trace_pattern` compiles a nonempty source for the
//! `receive` event slot and `stage_trace_event_pattern` reports one matched
//! slot. The malformed head below raises `badarg`. The event-time matcher is
//! exercised separately once its destination-owned result terminal is joined.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use support::{TempFile, executable_tempfile};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    root.is_dir().then_some(root)
}

const PROBE_BODY: &str = r#"
    Good = [{['_','_','$3'],[{'=:=','$3',hit}],[{message,tagged}]}],
    Bad = [{foo,[],[]}],
    io:format("COMPILE=~p~n", [outcome(fun() ->
        erlang:trace_pattern('receive', Good, []) end)]),
    io:format("BAD_HEAD=~p~n", [outcome(fun() ->
        erlang:trace_pattern('receive', Bad, []) end)]),
    lists:foreach(fun({Name, Head}) ->
        io:format("~s=~p~n", [Name, outcome(fun() ->
            erlang:trace_pattern('receive', [{Head,[],[]}], []) end)])
    end, [{"HEAD_EMPTY", []}, {"HEAD_VARIABLE", '$1'},
          {"HEAD_PREFIX", ['_'|'_']}, {"BAD_TAIL", ['_'|'$1']}]),
    io:format("CLEAR=~p~n", [erlang:trace_pattern('receive', false, [])]),
    Session = trace:session_create(pattern_diff, self(), []),
    io:format("SESSION_COMPILE=~p~n", [outcome(fun() ->
        trace:recv(Session, Good, []) end)]),
    io:format("SESSION_CLEAR=~p~n", [trace:recv(Session, false, [])]),
    trace:session_destroy(Session),
    io:format("STALE_SESSION=~p~n", [outcome(fun() ->
        trace:recv(Session, true, []) end)]),
    halt(0).

outcome(F) ->
    try F() of Value -> {ok, Value}
    catch Class:Reason -> {Class, Reason}
    end.
"#;

fn probe() -> TempFile {
    let source = format!("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{PROBE_BODY}\n");
    executable_tempfile("receive-trace-pattern", ".escript", source)
}

fn run(command: &mut Command) -> String {
    let output = command.output().expect("spawn receive-pattern probe");
    assert!(
        output.status.success(),
        "probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn receive_trace_pattern_compiler_matches_pinned_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let script = probe();
    let otp = run(Command::new(otp_root.join("bin/escript")).arg(&script));
    assert_eq!(
        otp,
        "COMPILE={ok,1}\nBAD_HEAD={error,badarg}\nHEAD_EMPTY={ok,1}\nHEAD_VARIABLE={ok,1}\nHEAD_PREFIX={ok,1}\nBAD_TAIL={error,badarg}\nCLEAR=1\n\
         SESSION_COMPILE={ok,1}\nSESSION_CLEAR=1\nSTALE_SESSION={error,badarg}\n"
    );

    let dream = run(Command::new(PathBuf::from(env!("CARGO_BIN_EXE_dreamvm")))
        .arg("escript")
        .arg(&script)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off"));
    assert_eq!(dream, otp);
}
