//! Differential: selected `code:ensure_loaded/1`, DREAM vs pinned OTP 29.
//!
//! OTP admits only an atom, returns `{module, Module}` for an existing or
//! newly loaded module, and returns `{error, nofile}` when the code path has no
//! matching image (`kernel/src/code.erl:574-589`). The guarded Erlang function
//! head owns the `function_clause` frame for other argument shapes.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const TARGET_SRC: &str = r#"-module(dream_code_ensure_loaded_target).
-export([ping/0]).

ping() -> pong.
"#;

const PROBE_SRC: &str = r#"-module(dream_code_ensure_loaded_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

invalid(Value) ->
    try code:ensure_loaded(Value) of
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

main() ->
    line("preloaded", code:ensure_loaded(erlang)),
    line("first", code:ensure_loaded(dream_code_ensure_loaded_target)),
    line("call", dream_code_ensure_loaded_target:ping()),
    line("repeat", code:ensure_loaded(dream_code_ensure_loaded_target)),
    line("absent", code:ensure_loaded(dream_code_ensure_loaded_absent)),
    line("binary_invalid", invalid(<<"dream_code_ensure_loaded_target">>)),
    line("list_invalid", invalid([dream_code_ensure_loaded_target])),
    halt(0).
"#;

fn compile(erlc: &Path, out_dir: &Path) {
    let target = out_dir.join("dream_code_ensure_loaded_target.erl");
    let probe = out_dir.join("dream_code_ensure_loaded_probe.erl");
    std::fs::write(&target, TARGET_SRC).expect("write ensure_loaded target source");
    std::fs::write(&probe, PROBE_SRC).expect("write ensure_loaded probe source");
    let output = Command::new(erlc)
        .arg("-o")
        .arg(out_dir)
        .arg(&target)
        .arg(&probe)
        .output()
        .expect("run pinned erlc");
    assert!(
        output.status.success(),
        "pinned erlc failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn command(binary: PathBuf, dream: bool, otp_root: &Path, code_dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(code_dir)
        .args(["-eval", "dream_code_ensure_loaded_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run(mut command: Command) -> String {
    let output = command.output().expect("run ensure_loaded probe");
    assert!(
        output.status.success(),
        "ensure_loaded probe failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    )
}

fn verdicts(output: &str) -> String {
    output
        .lines()
        .map(str::trim)
        .filter(|line| line.contains(" -> "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn selected_code_ensure_loaded_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-ensure-loaded-selected");
    compile(&otp_root.join("bin").join("erlc"), &code_dir);

    let oracle = run(command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &code_dir,
    ));
    let oracle_verdicts = verdicts(&oracle);
    for expected in [
        "preloaded -> {module,erlang}",
        "first -> {module,dream_code_ensure_loaded_target}",
        "call -> pong",
        "repeat -> {module,dream_code_ensure_loaded_target}",
        "absent -> {error,nofile}",
        "binary_invalid -> {error,function_clause,{code,ensure_loaded,1,<<\"dream_code_ensure_loaded_target\">>}}",
        "list_invalid -> {error,function_clause,{code,ensure_loaded,1,[dream_code_ensure_loaded_target]}}",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "OTP code:ensure_loaded/1 oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}",
        );
    }

    let dream = run(command(support::dream_bin(), true, &otp_root, &code_dir));
    assert_eq!(
        verdicts(&dream),
        oracle_verdicts,
        "code:ensure_loaded/1 must match OTP\n=== DREAM ===\n{dream}\n=== OTP ===\n{oracle}",
    );
}
