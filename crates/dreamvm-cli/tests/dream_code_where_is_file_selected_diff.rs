//! Differential: selected `code:where_is_file/1`, DREAM vs pinned OTP 29.
//!
//! OTP accepts a proper filename charlist, asks the code server for the first
//! matching code-path entry, and returns either its full path or
//! `non_existing` (`kernel/src/code.erl:1795-1808`). The guarded Erlang
//! function head owns the `function_clause` frame for atoms and binaries.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_SRC: &str = r#"-module(dream_code_where_is_file_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

invalid(Value) ->
    try code:where_is_file(Value) of
        Result -> {returned, Result}
    catch
        Class:Reason:Stack ->
            [{M, F, Args, _} | _] = Stack,
            {Class, Reason, {M, F, length(Args), hd(Args)}}
    end.

main() ->
    line("present",
         filename:basename(code:where_is_file("dream_where_marker.app"))),
    line("beam",
         filename:basename(
           code:where_is_file("dream_code_where_is_file_probe.beam"))),
    line("absent", code:where_is_file("dream_where_absent.app")),
    line("unicode_absent", code:where_is_file([16#2603, $., $a, $p, $p])),
    line("atom_invalid", invalid(dream_where_marker)),
    line("binary_invalid", invalid(<<"dream_where_marker.app">>)),
    halt(0).
"#;

fn compile(erlc: &Path, out_dir: &Path) {
    let source = out_dir.join("dream_code_where_is_file_probe.erl");
    std::fs::write(&source, PROBE_SRC).expect("write where_is_file probe source");
    let output = Command::new(erlc)
        .arg("-o")
        .arg(out_dir)
        .arg(&source)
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
        .args(["-eval", "dream_code_where_is_file_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run(mut command: Command) -> String {
    let output = command.output().expect("run where_is_file probe");
    assert!(
        output.status.success(),
        "where_is_file probe failed: {}{}",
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
fn selected_code_where_is_file_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-where-is-file-selected");
    compile(&otp_root.join("bin").join("erlc"), &code_dir);
    std::fs::write(code_dir.join("dream_where_marker.app"), "marker")
        .expect("write code-path marker");

    let oracle = run(command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &code_dir,
    ));
    let oracle_verdicts = verdicts(&oracle);
    for expected in [
        "present -> \"dream_where_marker.app\"",
        "beam -> \"dream_code_where_is_file_probe.beam\"",
        "absent -> non_existing",
        "unicode_absent -> non_existing",
        "atom_invalid -> {error,function_clause,{code,where_is_file,1,dream_where_marker}}",
        "binary_invalid -> {error,function_clause,{code,where_is_file,1,<<\"dream_where_marker.app\">>}}",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "OTP code:where_is_file/1 oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}",
        );
    }

    let dream = run(command(support::dream_bin(), true, &otp_root, &code_dir));
    assert_eq!(
        verdicts(&dream),
        oracle_verdicts,
        "code:where_is_file/1 must match OTP\n=== DREAM ===\n{dream}\n=== OTP ===\n{oracle}",
    );
}
