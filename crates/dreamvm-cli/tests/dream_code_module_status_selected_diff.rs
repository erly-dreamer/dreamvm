//! Differential: selected `code:module_status/1`, DREAM vs pinned OTP 29.
//!
//! OTP returns one status atom for a scalar module and an ordered list of
//! `{Module, Status}` pairs for a module list. The list form preserves
//! duplicates, while malformed elements and tails retain their code.erl error
//! semantics (`kernel/src/code.erl:2049-2119`).

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const TARGET_SRC: &str = r#"-module(dream_code_module_status_target).
-export([ping/0]).

ping() -> pong.
"#;

const MODIFIED_TARGET_SRC: &str = r#"-module(dream_code_module_status_target).
-export([ping/0]).

ping() -> changed.
"#;

const PROBE_SRC: &str = r#"-module(dream_code_module_status_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

caught(Fun) ->
    try Fun() of
        Result -> {returned, Result}
    catch
        Class:Reason -> {Class, Reason}
    end.

main() ->
    Target = dream_code_module_status_target,
    Absent = dream_code_module_status_absent,
    line("preloaded", code:module_status(erlang)),
    line("absent", code:module_status(Absent)),
    line("target_before", code:module_status(Target)),
    line("load", code:ensure_loaded(Target)),
    line("target_call", Target:ping()),
    line("target_after", code:module_status(Target)),
    AllLoaded = code:module_status(),
    line("all_preloaded", proplists:get_value(erlang, AllLoaded, missing)),
    line("all_target", proplists:get_value(Target, AllLoaded, missing)),
    line("ordered_duplicate", code:module_status([Target, Absent, Target])),
    line("empty", code:module_status([])),
    line("invalid_element", caught(fun() -> code:module_status([Target, 7]) end)),
    line("improper", caught(fun() -> code:module_status([Target | improper_tail]) end)),
    line("invalid_scalar", caught(fun() -> code:module_status(7) end)),
    {file, BeamPath} = code:is_loaded(Target),
    {ok, OriginalBeam} = file:read_file(BeamPath),
    ModifiedPath = filename:join([filename:dirname(BeamPath), "modified", "dream_code_module_status_target.beam"]),
    {ok, ModifiedBeam} = file:read_file(ModifiedPath),
    ok = file:write_file(BeamPath, ModifiedBeam),
    line("modified", code:module_status(Target)),
    line("all_modified", proplists:get_value(Target, code:module_status(), missing)),
    ok = file:delete(BeamPath),
    line("removed", code:module_status(Target)),
    line("all_removed", proplists:get_value(Target, code:module_status(), missing)),
    ok = file:write_file(BeamPath, OriginalBeam),
    line("restored", code:module_status(Target)),
    halt(0).
"#;

fn compile(erlc: &Path, out_dir: &Path) {
    let target = out_dir.join("dream_code_module_status_target.erl");
    let probe = out_dir.join("dream_code_module_status_probe.erl");
    let modified_dir = out_dir.join("modified");
    std::fs::create_dir_all(&modified_dir).expect("create modified module directory");
    let modified_target = modified_dir.join("dream_code_module_status_target.erl");
    std::fs::write(&target, TARGET_SRC).expect("write module-status target source");
    std::fs::write(&probe, PROBE_SRC).expect("write module-status probe source");
    std::fs::write(&modified_target, MODIFIED_TARGET_SRC)
        .expect("write modified module-status target source");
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
    let modified_output = Command::new(erlc)
        .arg("-o")
        .arg(&modified_dir)
        .arg(&modified_target)
        .output()
        .expect("run pinned erlc for modified target");
    assert!(
        modified_output.status.success(),
        "pinned modified erlc failed: {}",
        String::from_utf8_lossy(&modified_output.stderr)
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
        .args(["-eval", "dream_code_module_status_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run(mut command: Command) -> String {
    let output = command.output().expect("run module-status probe");
    assert!(
        output.status.success(),
        "module-status probe failed: {}{}",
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
fn selected_code_module_status_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-module-status-selected");
    compile(&otp_root.join("bin").join("erlc"), &code_dir);

    let oracle = run(command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &code_dir,
    ));
    let oracle_verdicts = verdicts(&oracle);
    for expected in [
        "preloaded -> loaded",
        "absent -> not_loaded",
        "target_before -> not_loaded",
        "load -> {module,dream_code_module_status_target}",
        "target_call -> pong",
        "target_after -> loaded",
        "all_preloaded -> loaded",
        "all_target -> loaded",
        "ordered_duplicate -> [{dream_code_module_status_target,loaded},{dream_code_module_status_absent,not_loaded},{dream_code_module_status_target,loaded}]",
        "empty -> []",
        "invalid_element -> {error,function_clause}",
        "improper -> {error,{bad_generator,improper_tail}}",
        "invalid_scalar -> {error,function_clause}",
        "modified -> modified",
        "all_modified -> modified",
        "removed -> removed",
        "all_removed -> removed",
        "restored -> loaded",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "OTP code:module_status/1 oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}",
        );
    }

    let dream = run(command(support::dream_bin(), true, &otp_root, &code_dir));
    assert_eq!(
        verdicts(&dream),
        oracle_verdicts,
        "code:module_status/1 must match OTP\n=== DREAM ===\n{dream}\n=== OTP ===\n{oracle}",
    );
}
