//! Broken standard-stream differential against pinned OTP 29.0.5.
//!
//! The child waits on a filesystem gate while the parent drops the read end
//! of one captured standard stream. Its next write therefore reaches a pipe
//! with no reader. Results travel through a separate file so observing the
//! BIF outcome neither repairs nor reuses the failed stream.
//!
//! OTP deliberately treats the two BIFs differently. `display/1` ignores the
//! result of `erts_printf` and returns `true`. `display_string/2` checks its
//! `write(2)` result and raises `badarg` with `cause => epipe`. Both outcomes
//! are recorded out of band as ordinary BEAM results.

#![cfg(unix)]

mod support;

use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test_toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Mode, GatePath, ResultPath]) ->
    wait_for_gate(GatePath),
    Results = case Mode of
        "stdout" ->
            Large = lists:duplicate(65536, $x),
            [{display_string,
              call(fun() -> erlang:display_string(stdout, Large) end)},
             {display,
              call(fun() -> erlang:display({closed_stdout, Large}) end)}];
        "stderr" ->
            Large = lists:duplicate(65536, $x),
            [{display_string,
              call(fun() -> erlang:display_string(stderr, Large) end)}]
    end,
    ok = file:write_file(ResultPath, io_lib:format("~0p.~n", [Results])),
    halt(0).

wait_for_gate(Path) ->
    case file:read_file(Path) of
        {ok, _} ->
            ok;
        {error, enoent} ->
            receive after 1 -> wait_for_gate(Path) end;
        {error, Reason} ->
            erlang:error({gate_read_failed, Reason})
    end.

call(Fun) ->
    try Fun() of
        Value -> {return, Value}
    catch
        Class:Reason:Stack ->
            {Cause, Module} = error_info(Stack),
            {exception, Class, Reason, Cause, Module}
    end.

error_info([{_, _, _, Properties} | _]) when is_list(Properties) ->
    case proplists:get_value(error_info, Properties, #{}) of
        Map when is_map(Map) ->
            {maps:get(cause, Map, none), maps:get(module, Map, none)};
        _ ->
            {none, none}
    end;
error_info(_) ->
    {none, none}.
"#;

#[derive(Clone, Copy)]
enum ClosedStream {
    Stdout,
    Stderr,
}

struct Run {
    status: ExitStatus,
    result: String,
    diagnostics: String,
    timed_out: bool,
}

fn run_with_closed_reader(
    mut command: Command,
    stream: ClosedStream,
    gate_path: &Path,
    result_path: &Path,
) -> Run {
    let started = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn closed-stream probe");

    match stream {
        ClosedStream::Stdout => drop(child.stdout.take().expect("capture child stdout")),
        ClosedStream::Stderr => drop(child.stderr.take().expect("capture child stderr")),
    }
    std::fs::write(gate_path, b"write").expect("open closed-stream gate");

    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll closed-stream probe") {
            Some(_) => break,
            None if started.elapsed() >= WALL => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }

    let output = child
        .wait_with_output()
        .expect("collect closed-stream probe");
    let result = std::fs::read_to_string(result_path).unwrap_or_default();
    Run {
        status: output.status,
        result,
        diagnostics: format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        timed_out,
    }
}

fn canonical_otp() -> Option<OtpInstallation> {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            eprintln!("SKIP: broken-pipe differential requires pinned OTP: {error}");
            return None;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("broken-pipe oracle must use the workspace OTP pin");
    otp.require_canonical_beam()
        .expect("broken-pipe oracle must be C BEAM");
    Some(otp)
}

fn otp_command(otp: &OtpInstallation, script: &Path) -> Command {
    let mut command = Command::new(otp.executable("escript").expect("pinned escript"));
    command.arg(script);
    command
}

fn dream_command(otp: &OtpInstallation, script: &Path) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run_case(
    mut command: Command,
    mode: &str,
    stream: ClosedStream,
    directory: &Path,
    label: &str,
) -> Run {
    let gate_path = directory.join(format!("{label}.gate"));
    let result_path = directory.join(format!("{label}.result"));
    command.arg(mode).arg(&gate_path).arg(&result_path);
    run_with_closed_reader(command, stream, &gate_path, &result_path)
}

fn require_success(label: &str, run: &Run) {
    assert!(!run.timed_out, "{label} exceeded {WALL:?}");
    assert!(
        run.status.success(),
        "{label} failed with {}:\n{}",
        run.status,
        run.diagnostics
    );
    assert!(!run.result.is_empty(), "{label} wrote no result file");
}

#[test]
fn display_write_failures_match_canonical_otp() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let script = support::executable_tempfile("display-broken-pipe", ".escript", DRIVER);
    let directory = support::tempdir("display-broken-pipe");

    let otp_stdout = run_case(
        otp_command(&otp, &script),
        "stdout",
        ClosedStream::Stdout,
        &directory,
        "otp-stdout",
    );
    let otp_stderr = run_case(
        otp_command(&otp, &script),
        "stderr",
        ClosedStream::Stderr,
        &directory,
        "otp-stderr",
    );
    require_success("C BEAM stdout oracle", &otp_stdout);
    require_success("C BEAM stderr oracle", &otp_stderr);

    assert_eq!(
        otp_stdout.result,
        "[{display_string,{exception,error,badarg,epipe,erl_erts_errors}},{display,{return,true}}].\n",
        "C BEAM stdout oracle drifted"
    );
    assert_eq!(
        otp_stderr.result, "[{display_string,{exception,error,badarg,epipe,erl_erts_errors}}].\n",
        "C BEAM stderr oracle drifted"
    );

    let dream_stdout = run_case(
        dream_command(&otp, &script),
        "stdout",
        ClosedStream::Stdout,
        &directory,
        "dream-stdout",
    );
    let dream_stderr = run_case(
        dream_command(&otp, &script),
        "stderr",
        ClosedStream::Stderr,
        &directory,
        "dream-stderr",
    );
    require_success("DREAM stdout probe", &dream_stdout);
    require_success("DREAM stderr probe", &dream_stderr);

    assert_eq!(
        dream_stdout.result, otp_stdout.result,
        "DREAM stdout write-failure behavior diverged from C BEAM"
    );
    assert_eq!(
        dream_stderr.result, otp_stderr.result,
        "DREAM stderr write-failure behavior diverged from C BEAM"
    );
}
