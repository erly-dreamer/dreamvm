//! Differential: selected `code:which/1`, DREAM vs the pinned OTP 29.
//!
//! `code:which/1` first reports a loaded module's recorded source, then searches
//! the code path for an unloaded module, and finally returns `non_existing`.
//! A module loaded from bytes retains an atom filename. Non-atoms are rejected
//! by loaded `code.beam`, whose guarded function head owns the
//! `function_clause` frame.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_SRC: &str = r#"-module(dream_code_which_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

invalid() ->
    try code:which(123) of
        Value -> {returned, Value}
    catch
        Class:Reason:Stack ->
            [{M, F, Args, _} | _] = Stack,
            {Class, Reason, {M, F, length(Args), hd(Args)}}
    end.

main() ->
    line("preloaded", code:which(erlang)),
    line("loaded_path", filename:basename(code:which(?MODULE))),
    line("unloaded_path",
         filename:basename(code:which(dream_code_which_unloaded))),
    line("absent", code:which(dream_code_which_absent)),
    BytesDir = os:getenv("DREAM_WHICH_BYTES"),
    Beam = filename:join(BytesDir, "dream_code_which_loaded.beam"),
    {ok, Binary} = file:read_file(Beam),
    {module, dream_code_which_loaded} =
        code:load_binary(dream_code_which_loaded, cover_compiled, Binary),
    line("loaded_atom", code:which(dream_code_which_loaded)),
    line("invalid", invalid()),
    halt(0).
"#;

const UNLOADED_SRC: &str = r#"-module(dream_code_which_unloaded).
-export([value/0]).
value() -> unloaded.
"#;

const LOADED_SRC: &str = r#"-module(dream_code_which_loaded).
-export([value/0]).
value() -> loaded.
"#;

fn compile(erlc: &Path, out_dir: &Path, name: &str, source: &str) {
    let path = out_dir.join(format!("{name}.erl"));
    std::fs::write(&path, source).expect("write code which probe source");
    let output = Command::new(erlc)
        .arg("-o")
        .arg(out_dir)
        .arg(&path)
        .output()
        .expect("run pinned erlc");
    assert!(
        output.status.success(),
        "pinned erlc failed for {name}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn command(
    binary: PathBuf,
    dream: bool,
    otp_root: &Path,
    code_dir: &Path,
    bytes_dir: &Path,
) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(code_dir)
        .args(["-eval", "dream_code_which_probe:main()."])
        .env("DREAM_WHICH_BYTES", bytes_dir)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run(mut command: Command) -> String {
    let output = command.output().expect("run code which probe");
    assert!(
        output.status.success(),
        "code which probe failed: {}{}",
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
fn selected_code_which_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-which-selected-code");
    let bytes_dir = tempdir("code-which-selected-bytes");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &code_dir, "dream_code_which_probe", PROBE_SRC);
    compile(&erlc, &code_dir, "dream_code_which_unloaded", UNLOADED_SRC);
    compile(&erlc, &bytes_dir, "dream_code_which_loaded", LOADED_SRC);

    let oracle = run(command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &code_dir,
        &bytes_dir,
    ));
    let oracle_verdicts = verdicts(&oracle);
    for expected in [
        "preloaded -> preloaded",
        "loaded_path -> \"dream_code_which_probe.beam\"",
        "unloaded_path -> \"dream_code_which_unloaded.beam\"",
        "absent -> non_existing",
        "loaded_atom -> cover_compiled",
        "invalid -> {error,function_clause,{code,which,1,123}}",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "OTP code:which/1 oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}",
        );
    }

    let dream = run(command(
        support::dream_bin(),
        true,
        &otp_root,
        &code_dir,
        &bytes_dir,
    ));
    assert_eq!(
        verdicts(&dream),
        oracle_verdicts,
        "code:which/1 must match OTP\n=== DREAM ===\n{dream}\n=== OTP ===\n{oracle}",
    );
}
