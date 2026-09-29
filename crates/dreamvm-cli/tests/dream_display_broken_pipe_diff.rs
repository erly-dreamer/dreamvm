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
              call(fun() -> erlang:display_string(stderr, Large) end)}];
        "validation" ->
            Bytes = list_to_binary([255, 0, 128]),
            Backing = <<5:3, Bytes/binary, 17:5>>,
            <<_:3, Unaligned:3/binary, _:5>> = Backing,
            [{empty, call_string(stdout, [])},
             {unicode, call_string(stdout, [0, 127, 128, 16#7ff, 16#800,
                                           16#d7ff, 16#e000, 16#10ffff])},
             {raw_binary, call_string(stdout, Bytes)},
             {unaligned, call_string(stdout, Unaligned)},
             {stderr_binary, call_string(stderr, <<254, 1, 129>>)},
             {long_list, call_string(stdout, lists:duplicate(600, $x))},
             {long_binary, call_string(stdout, binary:copy(<<0, 255>>, 2049))},
             {late_improper, call_string(stdout, lists:duplicate(600, $x) ++ tail)},
             {late_invalid, call_string(stdout, lists:duplicate(600, $x) ++ [16#d800])},
             {unknown_device, call_string(unknown_device, [[65]])},
             {non_atom_device, call_string(7, <<65>>)},
             {nested_list, call_string(stdout, [[65]])},
             {binary_element, call_string(stdout, [<<65>>])},
             {improper, call_string(stdout, [65 | tail])},
             {negative, call_string(stdout, [-1])},
             {surrogate, call_string(stdout, [16#d800])},
             {above_unicode, call_string(stdout, [16#110000])},
             {bignum, call_string(stdout, [1 bsl 80])},
             {float, call_string(stdout, [65.0])},
             {non_string, call_string(stdout, atom)},
             {partial_byte, call_string(stdout, <<1:1>>)}];
        "stdin_no_tty" ->
            [{malformed_string, call_string(stdin, [[65]])},
             {empty_string, call_string(stdin, [])}]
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

call_string(Device, String) ->
    try erlang:display_string(Device, String) of
        Value -> {return, Value}
    catch
        Class:Reason:Stack ->
            {Cause, Module} = error_info(Stack),
            OriginalArguments = case Stack of
                [{erlang, display_string, Args, _} | _] ->
                    Args =:= [Device, String];
                _ -> false
            end,
            {exception, Class, Reason, Cause, Module, OriginalArguments}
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

// These probes use the same real escript and out-of-band result channel as the
// failed-write fixture. Output is deliberately small enough to fit the pipe
// while the parent polls, including binary bytes that are not UTF-8.
struct OpenRun {
    output: std::process::Output,
    result: String,
    timed_out: bool,
}

fn run_with_open_readers(mut command: Command, directory: &Path, label: &str) -> OpenRun {
    let gate = directory.join(format!("{label}.gate"));
    let result = directory.join(format!("{label}.result"));
    command.arg(&gate).arg(&result).env("LC_ALL", "C");
    let started = Instant::now();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn display-string input probe");
    std::fs::write(&gate, b"write").expect("open input probe gate");
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll display-string input probe") {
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
        .expect("collect display-string input probe");
    OpenRun {
        output,
        result: std::fs::read_to_string(result).unwrap_or_default(),
        timed_out,
    }
}

fn require_open_success(label: &str, run: &OpenRun) {
    assert!(!run.timed_out, "{label} exceeded {WALL:?}");
    assert!(
        run.output.status.success(),
        "{label} failed: {}\n{}",
        run.output.status,
        String::from_utf8_lossy(&run.output.stderr)
    );
    assert!(!run.result.is_empty(), "{label} wrote no result file");
}

#[test]
fn display_string_validation_and_binary_bytes_match_canonical_otp() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let script = support::executable_tempfile("display-string-validation", ".escript", DRIVER);
    let directory = support::tempdir("display-string-validation");
    let mut reference_command = otp_command(&otp, &script);
    reference_command.arg("validation");
    let reference = run_with_open_readers(reference_command, &directory, "otp");
    require_open_success("C BEAM input oracle", &reference);
    let mut expected = "\0\u{7f}\u{80}\u{7ff}\u{800}\u{d7ff}\u{e000}\u{10ffff}"
        .as_bytes()
        .to_vec();
    expected.extend_from_slice(&[255, 0, 128, 255, 0, 128]);
    expected.extend(std::iter::repeat_n(b'x', 600));
    expected.extend([0, 255].repeat(2049));
    assert_eq!(
        reference.output.stdout, expected,
        "C BEAM byte contract drifted"
    );
    assert_eq!(
        reference.output.stderr,
        [254, 1, 129],
        "C BEAM stderr bytes drifted"
    );
    assert!(reference.result.contains("{unaligned,{return,true}}"));
    assert!(
        reference
            .result
            .contains("{partial_byte,{exception,error,badarg,none,erl_erts_errors,true}}"),
        "C BEAM partial-byte contract drifted: {}",
        reference.result
    );
    let mut command = dream_command(&otp, &script);
    command.arg("validation");
    let dream = run_with_open_readers(command, &directory, "dream");
    require_open_success("DREAM input probe", &dream);
    assert_eq!(
        dream.result, reference.result,
        "display-string validation or original frame diverged"
    );
    assert_eq!(
        dream.output.stdout, reference.output.stdout,
        "display-string stdout bytes diverged"
    );
    assert_eq!(
        dream.output.stderr, reference.output.stderr,
        "display-string stderr bytes diverged"
    );
}

#[cfg(target_os = "linux")]
fn without_controlling_terminal(command: Command) -> Command {
    // A new session has no controlling terminal even when nextest itself was
    // launched from one. Use the host utility rather than a pre-exec unsafe
    // syscall; --wait keeps the spawned command under this fixture's deadline.
    let mut detached = Command::new("setsid");
    detached
        .arg("--wait")
        .arg(command.get_program())
        .args(command.get_args());
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            detached.env(key, value);
        } else {
            detached.env_remove(key);
        }
    }
    detached
}

#[test]
#[cfg(target_os = "linux")]
fn display_string_opens_stdin_before_validating_string() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let script = support::executable_tempfile("display-string-stdin", ".escript", DRIVER);
    let directory = support::tempdir("display-string-stdin");
    let mut reference_command = otp_command(&otp, &script);
    reference_command.arg("stdin_no_tty");
    let reference = run_with_open_readers(
        without_controlling_terminal(reference_command),
        &directory,
        "otp",
    );
    require_open_success("C BEAM stdin oracle", &reference);
    assert!(
        reference
            .result
            .contains("{malformed_string,{exception,error,badarg,enxio,erl_erts_errors,true}}"),
        "C BEAM device-before-string contract drifted: {}",
        reference.result
    );
    assert!(reference.output.stdout.is_empty());
    assert_eq!(reference.output.stderr,
        b"failed to open /dev/tty (No such device or address)\r\nfailed to open /dev/tty (No such device or address)\r\n");
    let mut command = dream_command(&otp, &script);
    command.arg("stdin_no_tty");
    let dream = run_with_open_readers(without_controlling_terminal(command), &directory, "dream");
    require_open_success("DREAM stdin probe", &dream);
    assert_eq!(
        dream.result, reference.result,
        "stdin device ordering or POSIX metadata diverged"
    );
    assert_eq!(dream.output.stdout, reference.output.stdout);
    assert_eq!(
        dream.output.stderr, reference.output.stderr,
        "stdin diagnostic diverged"
    );
}
