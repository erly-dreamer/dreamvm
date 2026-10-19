//! Differential: selected `code:ensure_modules_loaded/1`, DREAM vs pinned OTP 29.
//!
//! OTP accepts one proper list of module atoms, deduplicates it, loads normal
//! candidates as a batch, and completes on-load candidates before returning
//! (`kernel/src/code.erl:1314-1356`). The Erlang function owns
//! `function_clause` metadata for every other input shape.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const TARGET_SRC: &str = r#"-module(dream_code_ensure_many_target).
-export([ping/0]).

ping() -> pong.
"#;

const ON_LOAD_SRC: &str = r#"-module(dream_code_ensure_many_on_load).
-on_load(init/0).
-export([ping/0]).

init() -> ok.
ping() -> on_load_ok.
"#;

const COV_SRC: &str = r#"-module(dream_code_ensure_many_cov).
-export([call/0]).

call() -> ok.
"#;

const PROBE_SRC: &str = r#"-module(dream_code_ensure_many_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

invalid(Value) ->
    try code:ensure_modules_loaded(Value) of
        Result -> {returned, Result}
    catch
        Class:Reason:Stack ->
            case Stack of
                [{M, F, Args, _} | _] when is_list(Args) ->
                    {Class, Reason, {M, F, length(Args), hd(Args)}};
                [Frame | _] ->
                    {unexpected_frame, Class, Reason, Frame};
                [] ->
                    {unexpected_empty_stack, Class, Reason}
            end
    end.

loader_check(Fun) ->
    try Fun() catch error:Reason -> {error, Reason} end.

prepared_images(Target, OnLoad) ->
    {ok, Binary} = file:read_file(code:where_is_file(atom_to_list(Target) ++ ".beam")),
    {ok, OnLoadBinary} = file:read_file(code:where_is_file(atom_to_list(OnLoad) ++ ".beam")),
    Prepared = erlang:prepare_loading(Target, Binary),
    WithOnLoad = erlang:prepare_loading(OnLoad, OnLoadBinary),
    Recovered = binary_to_term(term_to_binary(Prepared)),
    Container = <<0:1, Binary/binary, 0:7>>,
    <<_:1, Unaligned:(byte_size(Binary))/binary, _:7>> = Container,
    UnalignedPrepared = erts_internal:prepare_loading(Target, Unaligned),
    Initial = {is_reference(Prepared),
        erlang:has_prepared_code_on_load(Prepared),
        erlang:has_prepared_code_on_load(WithOnLoad),
        erlang:has_prepared_code_on_load(Recovered),
        erlang:has_prepared_code_on_load(UnalignedPrepared)},
    Rejected = [loader_check(fun() -> erlang:has_prepared_code_on_load(make_ref()) end),
        loader_check(fun() -> erlang:has_prepared_code_on_load(counters:new(1, [])) end),
        loader_check(fun() -> erts_internal:prepare_loading(7, Binary) end),
        loader_check(fun() -> erts_internal:prepare_loading(Target, <<0:1>>) end),
        erts_internal:prepare_loading(Target, <<>>),
        erts_internal:prepare_loading(wrong_loader_module, Binary)],
    Finished = erlang:finish_loading([Prepared]),
    Consumed = [loader_check(fun() -> erlang:has_prepared_code_on_load(Recovered) end),
        loader_check(fun() -> erlang:finish_loading([Recovered]) end)],
    {Initial, Rejected, Finished, Consumed}.

main() ->
    Target = dream_code_ensure_many_target,
    OnLoad = dream_code_ensure_many_on_load,
    line("empty", code:ensure_modules_loaded([])),
    line("loaded", code:ensure_modules_loaded([erlang])),
    line("target_before", code:is_loaded(Target)),
    line("coverage_before", loader_check(fun() -> code:get_coverage_mode(Target) end)),
    line("unloaded", code:ensure_modules_loaded([Target])),
    line("target_call", Target:ping()),
    line("coverage_loaded", code:get_coverage_mode(Target)),
    line("coverage_global", code:get_coverage_mode()),
    line("coverage_missing", loader_check(fun() -> apply(code, get_coverage_mode, [dream_code_ensure_many_absent]) end)),
    line("coverage_type", loader_check(fun() -> apply(code, get_coverage_mode, [7]) end)),
    line("coverage_get", loader_check(fun() -> code:get_coverage(function, Target) end)),
    line("coverage_reset", loader_check(fun() -> code:reset_coverage(Target) end)),
    line("coverage_invalid_mode", loader_check(fun() -> code:set_coverage_mode(invalid) end)),
    line("coverage_support", code:coverage_support()),
    OldMode = code:set_coverage_mode(function_counters),
    line("coverage_set_mode", OldMode),
    line("cov_load", code:ensure_modules_loaded([dream_code_ensure_many_cov])),
    line("cov_mode", code:get_coverage_mode(dream_code_ensure_many_cov)),
    line("cov_initial", code:get_coverage(function, dream_code_ensure_many_cov)),
    ok = dream_code_ensure_many_cov:call(),
    line("cov_called", code:get_coverage(function, dream_code_ensure_many_cov)),
    line("cov_reset", code:reset_coverage(dream_code_ensure_many_cov)),
    line("cov_after_reset", code:get_coverage(function, dream_code_ensure_many_cov)),
    code:set_coverage_mode(OldMode),
    line("duplicate", code:ensure_modules_loaded([Target, Target])),
    line("missing_mix", code:ensure_modules_loaded([Target, dream_code_ensure_many_absent])),
    line("on_load", code:ensure_modules_loaded([OnLoad])),
    line("on_load_call", OnLoad:ping()),
    line("prepared_images", prepared_images(Target, OnLoad)),
    line("invalid_element", invalid([Target, 7])),
    line("improper", invalid([Target | improper_tail])),
    line("non_list", invalid(Target)),
    halt(0).
"#;

fn command(binary: PathBuf, dream: bool, otp_root: &Path, code_dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(code_dir)
        .args(["-eval", "dream_code_ensure_many_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run(mut command: Command) -> String {
    let output = command.output().expect("run ensure-many probe");
    assert!(
        output.status.success(),
        "ensure-many probe failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    )
}

#[test]
fn selected_code_ensure_modules_loaded_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-ensure-modules-loaded-selected");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[
            ("dream_code_ensure_many_target", TARGET_SRC),
            ("dream_code_ensure_many_on_load", ON_LOAD_SRC),
            ("dream_code_ensure_many_cov", COV_SRC),
            ("dream_code_ensure_many_probe", PROBE_SRC),
        ],
    );

    let oracle = run(command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &code_dir,
    ));
    let oracle_verdicts = support::verdicts(&oracle, " -> ");
    for expected in [
        "empty -> ok",
        "loaded -> ok",
        "target_before -> false",
        "unloaded -> ok",
        "target_call -> pong",
        "coverage_before -> {error,badarg}",
        "coverage_loaded -> none",
        "coverage_global -> none",
        "coverage_missing -> {error,badarg}",
        "coverage_type -> {error,badarg}",
        "coverage_get -> {error,badarg}",
        "coverage_reset -> {error,badarg}",
        "coverage_invalid_mode -> {error,badarg}",
        "coverage_support -> true",
        "coverage_set_mode -> none",
        "cov_load -> ok",
        "cov_mode -> function_counters",
        "cov_initial -> [{{call,0},0}]",
        "cov_called -> [{{call,0},1}]",
        "cov_reset -> ok",
        "cov_after_reset -> [{{call,0},0}]",
        "duplicate -> ok",
        "missing_mix -> {error,[{dream_code_ensure_many_absent,nofile}]}",
        "on_load -> ok",
        "on_load_call -> on_load_ok",
        "prepared_images -> {{true,false,true,false,false},[{error,badarg},{error,badarg},{error,badarg},{error,badarg},{error,badfile},{error,badfile}],ok,[false,{error,badarg}]}",
        "invalid_element -> {error,function_clause,{code,ensure_modules_loaded,1,[dream_code_ensure_many_target,7]}}",
        "improper -> {error,function_clause,{code,ensure_modules_loaded,1,[dream_code_ensure_many_target|improper_tail]}}",
        "non_list -> {error,function_clause,{code,ensure_modules_loaded,1,dream_code_ensure_many_target}}",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "OTP code:ensure_modules_loaded/1 oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}",
        );
    }

    let dream = run(command(support::dream_bin(), true, &otp_root, &code_dir));
    assert_eq!(
        support::verdicts(&dream, " -> "),
        oracle_verdicts,
        "code:ensure_modules_loaded/1 must match OTP\n=== DREAM ===\n{dream}\n=== OTP ===\n{oracle}",
    );
}
