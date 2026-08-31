//! Differential: selected `code:delete/1`, DREAM vs pinned OTP 29.
//!
//! OTP admits only an atom and returns a boolean that distinguishes a deleted
//! current generation from absent code or an occupied old generation
//! (`kernel/src/code.erl:694-702`).

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const TARGET_SRC: &str = r#"-module(dream_code_delete_target).
-export([ping/0]).

ping() -> pong.
"#;

const PROBE_SRC: &str = r#"-module(dream_code_delete_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

invalid(Value) ->
    try code:delete(Value) of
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
    M = dream_code_delete_target,
    line("first", code:load_file(M)),
    line("call", M:ping()),
    line("loaded_before", code:is_loaded(M) =/= false),
    line("delete", code:delete(M)),
    line("loaded_after", code:is_loaded(M)),
    line("repeat", code:delete(M)),
    line("purge", code:purge(M)),
    line("reload", code:load_file(M)),
    line("loaded_reloaded", code:is_loaded(M) =/= false),
    line("absent", code:delete(dream_code_delete_absent)),
    line("binary_invalid", invalid(<<"dream_code_delete_target">>)),
    line("list_invalid", invalid([M])),
    halt(0).
"#;

fn compile(erlc: &Path, out_dir: &Path) {
    let target = out_dir.join("dream_code_delete_target.erl");
    let probe = out_dir.join("dream_code_delete_probe.erl");
    std::fs::write(&target, TARGET_SRC).expect("write delete target source");
    std::fs::write(&probe, PROBE_SRC).expect("write delete probe source");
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
        .args(["-eval", "dream_code_delete_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run(mut command: Command) -> String {
    let output = command.output().expect("run code:delete probe");
    assert!(
        output.status.success(),
        "code:delete probe failed: {}{}",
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
fn selected_code_delete_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-delete-selected");
    compile(&otp_root.join("bin").join("erlc"), &code_dir);

    let oracle = run(command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &code_dir,
    ));
    let oracle_verdicts = verdicts(&oracle);
    for expected in [
        "first -> {module,dream_code_delete_target}",
        "call -> pong",
        "loaded_before -> true",
        "delete -> true",
        "loaded_after -> false",
        "repeat -> false",
        "purge -> false",
        "reload -> {module,dream_code_delete_target}",
        "loaded_reloaded -> true",
        "absent -> false",
        "binary_invalid -> {error,function_clause,{code,delete,1,<<\"dream_code_delete_target\">>}}",
        "list_invalid -> {error,function_clause,{code,delete,1,[dream_code_delete_target]}}",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "OTP code:delete/1 oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}",
        );
    }

    let dream = run(command(support::dream_bin(), true, &otp_root, &code_dir));
    assert_eq!(
        verdicts(&dream),
        oracle_verdicts,
        "code:delete/1 must match OTP\n=== DREAM ===\n{dream}\n=== OTP ===\n{oracle}",
    );
}
