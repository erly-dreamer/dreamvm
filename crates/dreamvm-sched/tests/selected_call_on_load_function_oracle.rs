#![cfg(feature = "beam")]

//! Pinned-OTP oracle for `erlang:call_on_load_function/1`.
//!
//! OTP's BEAMASM BIF entry deliberately raises `badarg`; compiled CallExt
//! instructions rewrite to the private on-load entry instruction. Compile the
//! probe with the pinned toolchain so the oracle exercises that real route.

use std::path::PathBuf;
use std::process::Command;

fn unique_tmpdir() -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "dreamvm-call-on-load-oracle-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock follows the Unix epoch")
            .as_nanos(),
    ));
    std::fs::create_dir_all(&path).expect("create on-load oracle directory");
    path
}

fn run_pinned_otp() -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().ok()?;
    let erl = otp.executable("erl").ok()?;
    let erlc = otp.executable("erlc").ok()?;
    if !erl.is_file() || !erlc.is_file() {
        return None;
    }

    let directory = unique_tmpdir();
    let source_path = directory.join("call_on_load_function_probe.erl");
    std::fs::write(
        &source_path,
        r#"-module(call_on_load_function_probe).
-export([run/2]).

run(Binary, DuplicateBinary) ->
    BadType = badarg_shape(42),
    BadMissing = badarg_shape(on_load_missing),
    FinishBadType = finish_badarg_shape(42, true),
    FinishBadMissing = finish_badarg_shape(on_load_missing, true),
    FinishBadKeep = finish_badarg_shape(on_load_ok, invalid_keep),
    Prepared = erlang:prepare_loading(on_load_ok, Binary),
    FinishLoadingBadType = finish_loading_badarg_shape([{not_a_handle}]),
    FinishLoadingImproper = finish_loading_badarg_shape([Prepared | improper]),
    FinishLoadingMissing = finish_loading_badarg_shape([make_ref()]),
    DuplicatePrepared = erlang:prepare_loading(factorial, DuplicateBinary),
    Duplicate = erlang:finish_loading([DuplicatePrepared, DuplicatePrepared]),
    DuplicateRecovery = erlang:finish_loading([DuplicatePrepared]),
    FinishLoading = erlang:finish_loading([Prepared]),
    Success = erlang:call_on_load_function(on_load_ok),
    FinishAfter = erlang:finish_after_on_load(on_load_ok, true),
    {BadType, BadMissing, FinishBadType, FinishBadMissing, FinishBadKeep,
     FinishLoadingBadType, FinishLoadingImproper, FinishLoadingMissing,
     Duplicate, DuplicateRecovery,
     FinishLoading, Success, FinishAfter,
     on_load_ok:answer(),
     persistent_term:get(on_load_ok_key, missing)}.

badarg_shape(Argument) ->
    try erlang:call_on_load_function(Argument) of
        Value -> {unexpected, Value}
    catch
        error:badarg:Stack ->
            case Stack of
                [{erlang, call_on_load_function, [Argument], _} | _] -> badarg;
                _ -> {bad_stack, Stack}
            end
    end.

finish_badarg_shape(Module, Keep) ->
    try erlang:finish_after_on_load(Module, Keep) of
        Value -> {unexpected, Value}
    catch
        error:badarg:Stack ->
            case Stack of
                [{erlang, finish_after_on_load, [Module, Keep], _} | _] -> badarg;
                _ -> {bad_stack, Stack}
            end
    end.

finish_loading_badarg_shape(Prepared) ->
    try erlang:finish_loading(Prepared) of
        Value -> {unexpected, Value}
    catch
        error:badarg:Stack ->
            case Stack of
                [{erlang, finish_loading, [Prepared], _} | _] -> badarg;
                _ -> {bad_stack, Stack}
            end
    end.
"#,
    )
    .expect("write pinned OTP on-load probe");
    let compile = Command::new(&erlc)
        .arg("-o")
        .arg(&directory)
        .arg(&source_path)
        .output()
        .expect("compile pinned OTP on-load probe");
    assert!(
        compile.status.success(),
        "pinned OTP on-load probe compilation failed: {}",
        String::from_utf8_lossy(&compile.stderr),
    );

    let target = dreamvm_test_fixtures::fixture_path("on_load_ok");
    let duplicate_target = dreamvm_test_fixtures::fixture_path("factorial");
    let eval = format!(
        "{{ok,Binary}} = file:read_file(\"{}\"), \
         {{ok,DuplicateBinary}} = file:read_file(\"{}\"), \
         {{module,call_on_load_function_probe}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [call_on_load_function_probe:run(Binary, DuplicateBinary)]), halt().",
        target.display(),
        duplicate_target.display(),
        directory.join("call_on_load_function_probe").display(),
    );
    let output = Command::new(&erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP on-load oracle");
    let _ = std::fs::remove_dir_all(&directory);
    assert!(
        output.status.success(),
        "pinned OTP on-load oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("pinned OTP output is UTF-8"))
}

#[test]
fn call_on_load_invalid_and_success_shapes_match_pinned_otp() {
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; call-on-load oracle excluded precisely");
        return;
    };
    assert_eq!(
        output,
        "{badarg,badarg,badarg,badarg,badarg,badarg,badarg,badarg,{duplicated,[factorial]},ok,{on_load,[on_load_ok]},ok,true,42,on_load_ran}\n",
    );
}
