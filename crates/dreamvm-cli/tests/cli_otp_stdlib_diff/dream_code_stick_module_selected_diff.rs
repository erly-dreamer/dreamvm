//! Differential: selected `code:{stick_mod,unstick_mod}/1`, DREAM vs OTP 29.
//!
//! Both functions admit only an atom and return `true`
//! (`kernel/src/code.erl:1000-1006`). A sticky loaded module rejects reload;
//! an unloaded module is not sticky until it has a current generation.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const LOADED_SRC: &str = r#"-module(dream_code_stick_loaded_target).
-export([ping/0]).

ping() -> pong.
"#;

const UNLOADED_SRC: &str = r#"-module(dream_code_stick_unloaded_target).
-export([ping/0]).

ping() -> pong.
"#;

const PROBE_SRC: &str = r#"-module(dream_code_stick_module_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

frame(Class, Reason, Stack) ->
    case Stack of
        [{M, F, Args, _} | _] when is_list(Args) ->
            {Class, Reason, {M, F, length(Args), hd(Args)}};
        [Unexpected | _] ->
            {unexpected_frame, Class, Reason, Unexpected};
        [] ->
            {unexpected_empty_stack, Class, Reason}
    end.

invalid_stick(Value) ->
    try code:stick_mod(Value) of
        Result -> {returned, Result}
    catch
        Class:Reason:Stack -> frame(Class, Reason, Stack)
    end.

invalid_unstick(Value) ->
    try code:unstick_mod(Value) of
        Result -> {returned, Result}
    catch
        Class:Reason:Stack -> frame(Class, Reason, Stack)
    end.

main() ->
    Loaded = dream_code_stick_loaded_target,
    Unloaded = dream_code_stick_unloaded_target,
    line("loaded_first", code:load_file(Loaded)),
    line("loaded_stick", code:stick_mod(Loaded)),
    line("loaded_is_sticky", code:is_sticky(Loaded)),
    line("loaded_reload_sticky", code:load_file(Loaded)),
    line("loaded_call", Loaded:ping()),
    line("loaded_unstick", code:unstick_mod(Loaded)),
    line("loaded_is_sticky_after", code:is_sticky(Loaded)),
    line("loaded_reload_after", code:load_file(Loaded)),
    line("unloaded_stick", code:stick_mod(Unloaded)),
    line("unloaded_is_sticky", code:is_sticky(Unloaded)),
    line("unloaded_unstick", code:unstick_mod(Unloaded)),
    line("unloaded_load", code:load_file(Unloaded)),
    line("stick_binary_invalid", invalid_stick(<<"dream_code_stick_loaded_target">>)),
    line("stick_list_invalid", invalid_stick([Loaded])),
    line("unstick_binary_invalid", invalid_unstick(<<"dream_code_stick_loaded_target">>)),
    line("unstick_list_invalid", invalid_unstick([Loaded])),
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
        .args(["-eval", "dream_code_stick_module_probe:main()."])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run(mut command: Command) -> String {
    let output = command.output().expect("run sticky-module probe");
    assert!(
        output.status.success(),
        "sticky-module probe failed: {}{}",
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
fn selected_code_stick_module_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-stick-module-selected");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[
            ("dream_code_stick_loaded_target", LOADED_SRC),
            ("dream_code_stick_unloaded_target", UNLOADED_SRC),
            ("dream_code_stick_module_probe", PROBE_SRC),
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
        "loaded_first -> {module,dream_code_stick_loaded_target}",
        "loaded_stick -> true",
        "loaded_is_sticky -> true",
        "loaded_reload_sticky -> {error,sticky_directory}",
        "loaded_call -> pong",
        "loaded_unstick -> true",
        "loaded_is_sticky_after -> false",
        "loaded_reload_after -> {module,dream_code_stick_loaded_target}",
        "unloaded_stick -> true",
        "unloaded_is_sticky -> false",
        "unloaded_unstick -> true",
        "unloaded_load -> {module,dream_code_stick_unloaded_target}",
        "stick_binary_invalid -> {error,function_clause,{code,stick_mod,1,<<\"dream_code_stick_loaded_target\">>}}",
        "stick_list_invalid -> {error,function_clause,{code,stick_mod,1,[dream_code_stick_loaded_target]}}",
        "unstick_binary_invalid -> {error,function_clause,{code,unstick_mod,1,<<\"dream_code_stick_loaded_target\">>}}",
        "unstick_list_invalid -> {error,function_clause,{code,unstick_mod,1,[dream_code_stick_loaded_target]}}",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "OTP sticky-module oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}",
        );
    }

    let dream = run(command(support::dream_bin(), true, &otp_root, &code_dir));
    assert_eq!(
        support::verdicts(&dream, " -> "),
        oracle_verdicts,
        "code sticky-module behavior must match OTP\n=== DREAM ===\n{dream}\n=== OTP ===\n{oracle}",
    );
}
