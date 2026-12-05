//! Differential: selected `code:delete/1`, DREAM vs pinned OTP 29.
//!
//! OTP admits only an atom and returns a boolean that distinguishes a deleted
//! current generation from absent code or an occupied old generation
//! (`kernel/src/code.erl:694-702`).

#[allow(unused_imports)]
use crate::support;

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

%% `code:is_loaded/1` returns `{file, Loaded}` for loaded code, where
%% `Loaded` is the absolute path of the module's `.beam` file. The directory
%% differs between runs, so a matching path becomes `{file, path}`.
loaded(M) ->
    Beam = atom_to_list(M) ++ ".beam",
    case code:is_loaded(M) of
        {file, Path} when is_list(Path) ->
            case filename:pathtype(Path) =:= absolute
                andalso filename:basename(Path) =:= Beam of
                true -> {file, path};
                false -> {unexpected, {file, Path}}
            end;
        false -> false;
        Other -> {unexpected, Other}
    end.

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
    line("loaded_before", loaded(M)),
    line("delete", code:delete(M)),
    line("loaded_after", loaded(M)),
    line("repeat", code:delete(M)),
    line("purge", code:purge(M)),
    line("reload", code:load_file(M)),
    line("loaded_reloaded", loaded(M)),
    %% Loading again keeps the previous generation as old code beside a live
    %% current one, so delete must refuse until that old code is purged.
    line("replace", code:load_file(M)),
    line("delete_with_old", code:delete(M)),
    line("loaded_with_old", loaded(M)),
    line("absent", code:delete(dream_code_delete_absent)),
    line("binary_invalid", invalid(<<"dream_code_delete_target">>)),
    line("list_invalid", invalid([M])),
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
        .args(["-eval", "dream_code_delete_probe:main()."])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

/// The probe's stdout; its stderr appears only in the failure message.
fn run(mut command: Command) -> String {
    let output = command.output().expect("run code:delete probe");
    assert!(
        output.status.success(),
        "code:delete probe failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn selected_code_delete_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-delete-selected");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[
            ("dream_code_delete_target", TARGET_SRC),
            ("dream_code_delete_probe", PROBE_SRC),
        ],
    );

    let oracle = run(command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &code_dir,
    ));
    let oracle_verdicts = support::verdicts(&oracle, " -> ");
    let expected = [
        "first -> {module,dream_code_delete_target}",
        "call -> pong",
        "loaded_before -> {file,path}",
        "delete -> true",
        "loaded_after -> false",
        "repeat -> false",
        "purge -> false",
        "reload -> {module,dream_code_delete_target}",
        "loaded_reloaded -> {file,path}",
        "replace -> {module,dream_code_delete_target}",
        "delete_with_old -> false",
        "loaded_with_old -> {file,path}",
        "absent -> false",
        "binary_invalid -> {error,function_clause,{code,delete,1,<<\"dream_code_delete_target\">>}}",
        "list_invalid -> {error,function_clause,{code,delete,1,[dream_code_delete_target]}}",
    ]
    .join("\n");
    assert_eq!(
        oracle_verdicts, expected,
        "OTP code:delete/1 oracle drifted\nOTP said:\n{oracle}",
    );

    let dream = run(command(support::dream_bin(), true, &otp_root, &code_dir));
    assert_eq!(
        support::verdicts(&dream, " -> "),
        oracle_verdicts,
        "code:delete/1 must match OTP\n=== DREAM ===\n{dream}\n=== OTP ===\n{oracle}",
    );
}
