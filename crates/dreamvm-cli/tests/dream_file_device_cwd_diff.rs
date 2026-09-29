//! Per-drive current-directory differential against pinned OTP 29.0.5.
//!
//! `file:get_cwd/1` reaches `prim_file:get_device_cwd_nif/1` through
//! `file_server_2`. POSIX has no per-drive current directory, so the native
//! boundary returns `{error, enotsup}`. The surrounding `prim_file` bytecode
//! retains the drive-letter, longer-list, and non-list precedence.
//! The boundary itself is a private NIF helper: the loaded `prim_file` module
//! may bind its local stub, but reflection omits it and an external call raises
//! `undef`.
//! Safe external-fun admission runs in a separate escript. If the direct-call
//! probe lived in that same module, its import table would create the export
//! stub before the supposedly fresh safe decode.
//!
//! A missing native entry raises from inside `file_server_2`. Repeating the
//! call can therefore spend its supervisor restart budget and stop the node.
//! The probe checks both values and the server pid across repeated calls.

#![cfg(unix)]

mod support;

use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test_toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Before = whereis(file_server_2),
    Cases = [
        {upper, "C:"},
        {lower, "c:"},
        {first, "A:"},
        {last, "Z:"},
        {out_of_range, "1:"},
        {one_character, "c"},
        {long_path, "/tmp"},
        {empty, []},
        {not_a_list, <<"c:">>}
    ],
    [emit(Tag, call(fun() -> file:get_cwd(Arg) end)) || {Tag, Arg} <- Cases],
    [emit(list_to_atom("prim_" ++ atom_to_list(Tag)),
          call(fun() -> prim_file:get_cwd(Arg) end)) || {Tag, Arg} <- Cases],
    emit(private_nif_exported,
         lists:member({get_device_cwd_nif, 1},
                      prim_file:module_info(exports))),
    emit(private_nif_external,
         call(fun() -> prim_file:get_device_cwd_nif(3) end)),
    emit(private_nif_apply,
         call(fun() -> apply(prim_file, get_device_cwd_nif, [3]) end)),
    [file:get_cwd("d:") || _ <- lists:seq(1, 10)],
    emit(file_server_survived, Before =/= undefined andalso
                               whereis(file_server_2) =:= Before),
    emit(get_cwd_0_still_works, element(1, file:get_cwd())),
    halt(0).

call(Fun) ->
    try Fun() of
        Value -> {return, Value}
    catch
        Class:Reason -> {exception, Class, Reason}
    end.

emit(Tag, Value) ->
    io:format("~p|~0p~n", [Tag, Value]).
"#;

const VISIBILITY_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([FlipRoot]) ->
    emit(builtin_safe,
         call(fun() ->
                  is_function(binary_to_term(term_to_binary(fun math:sin/1),
                                             [safe]))
              end)),
    emit(private_nif_function_exported,
         erlang:function_exported(prim_file, get_device_cwd_nif, 1)),
    emit(private_nif_is_builtin,
         erlang:is_builtin(prim_file, get_device_cwd_nif, 1)),
    PrivateFun = <<131, 113, 119, 9, "prim_file",
                   119, 18, "get_device_cwd_nif", 97, 1>>,
    emit(private_nif_fresh_safe,
         call(fun() -> is_function(binary_to_term(PrivateFun, [safe])) end)),
    emit(private_nif_trusted,
         call(fun() -> is_function(binary_to_term(PrivateFun)) end)),
    {module, d1c_stub} = code:load_abs(FlipRoot),
    emit(private_nif_later_safe,
         call(fun() -> is_function(binary_to_term(PrivateFun, [safe])) end)),
    halt(0).

call(Fun) ->
    try Fun() of
        Value -> {return, Value}
    catch
        Class:Reason -> {exception, Class, Reason}
    end.

emit(Tag, Value) ->
    io:format("~p|~0p~n", [Tag, Value]).
"#;

struct Run {
    status: ExitStatus,
    output: String,
    timed_out: bool,
}

fn run_bounded(mut command: Command) -> Run {
    let started = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn device-cwd probe");
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll device-cwd probe") {
            Some(_) => break,
            None if started.elapsed() >= WALL => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let output = child.wait_with_output().expect("collect device-cwd probe");
    Run {
        status: output.status,
        output: format!(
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
            eprintln!("SKIP: device-cwd differential requires pinned OTP: {error}");
            return None;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("device-cwd oracle must use the workspace OTP pin");
    otp.require_canonical_beam()
        .expect("device-cwd oracle must be C BEAM");
    Some(otp)
}

fn otp_command(
    otp: &OtpInstallation,
    script: &std::path::Path,
    argument: Option<&std::path::Path>,
) -> Command {
    let mut command = Command::new(otp.executable("escript").expect("pinned escript"));
    command.arg(script);
    if let Some(argument) = argument {
        command.arg(argument);
    }
    command
}

fn dream_command(
    otp: &OtpInstallation,
    script: &std::path::Path,
    argument: Option<&std::path::Path>,
) -> Command {
    let mut command = Command::new(support::dream_bin());
    command.arg("escript").arg(script);
    if let Some(argument) = argument {
        command.arg(argument);
    }
    command
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn file_device_cwd_matches_canonical_otp_without_restarting_file_server() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let script = support::executable_tempfile("file-device-cwd", ".escript", DRIVER);
    let visibility_script =
        support::executable_tempfile("file-device-cwd-visibility", ".escript", VISIBILITY_DRIVER);
    let flip_dir = support::tempdir("file-device-cwd-flip");
    let flip_beam = flip_dir.join("d1c_stub.beam");
    std::fs::write(&flip_beam, dreamvm_test_fixtures::fixture_bytes("d1c_stub"))
        .expect("write code-index flip fixture");
    let flip_root = flip_beam.with_extension("");

    let oracle_visibility = run_bounded(otp_command(&otp, &visibility_script, Some(&flip_root)));
    assert!(
        !oracle_visibility.timed_out,
        "C BEAM visibility oracle exceeded {WALL:?}"
    );
    assert!(
        oracle_visibility.status.success(),
        "C BEAM visibility oracle failed:\n{}",
        oracle_visibility.output
    );
    let oracle = run_bounded(otp_command(&otp, &script, None));
    assert!(!oracle.timed_out, "C BEAM device oracle exceeded {WALL:?}");
    assert!(
        oracle.status.success(),
        "C BEAM device oracle failed:\n{}",
        oracle.output
    );
    let oracle_output = format!("{}{}", oracle_visibility.output, oracle.output);
    let expected = support::result_lines(&oracle_output);
    assert_eq!(
        expected.len(),
        29,
        "C BEAM device-cwd oracle was incomplete:\n{}",
        oracle_output
    );
    assert!(
        expected
            .iter()
            .any(|line| line == "private_nif_exported|false"),
        "C BEAM unexpectedly exported the private device-cwd NIF:\n{}",
        oracle_output
    );
    assert!(
        expected
            .iter()
            .any(|line| line == "private_nif_external|{exception,error,undef}"),
        "C BEAM external private-NIF call did not raise undef:\n{}",
        oracle_output
    );
    assert!(
        expected
            .iter()
            .any(|line| line == "private_nif_apply|{exception,error,undef}"),
        "C BEAM dynamic private-NIF call did not raise undef:\n{}",
        oracle_output
    );
    for line in [
        "builtin_safe|{return,true}",
        "private_nif_function_exported|false",
        "private_nif_is_builtin|false",
        "private_nif_fresh_safe|{exception,error,badarg}",
        "private_nif_trusted|{return,true}",
        "private_nif_later_safe|{return,true}",
    ] {
        assert!(
            expected.iter().any(|actual| actual == line),
            "C BEAM private-NIF visibility/export lifecycle omitted {line}:\n{}",
            oracle_output
        );
    }
    assert_eq!(
        expected.last().map(String::as_str),
        Some("get_cwd_0_still_works|ok"),
        "C BEAM device-cwd oracle drifted"
    );

    let dream_visibility = run_bounded(dream_command(&otp, &visibility_script, Some(&flip_root)));
    assert!(
        !dream_visibility.timed_out,
        "DREAM visibility probe exceeded {WALL:?}"
    );
    assert!(
        dream_visibility.status.success(),
        "DREAM visibility probe failed:\n{}",
        dream_visibility.output
    );
    let dream = run_bounded(dream_command(&otp, &script, None));
    assert!(
        !dream.timed_out,
        "DREAM exceeded {WALL:?}; file_server_2 may have restarted"
    );
    assert!(dream.status.success(), "DREAM failed:\n{}", dream.output);
    let dream_output = format!("{}{}", dream_visibility.output, dream.output);
    let actual = support::result_lines(&dream_output);
    support::assert_result_lines_match(
        &actual,
        &expected,
        &dream_output,
        "file:get_cwd/1 device and private-NIF visibility",
    );
}
