//! Differential: invalid dynamic `Apply` and `ApplyLast` operands, DREAM vs
//! the pinned OTP 29.
//!
//! A source-level `M:F(A)` with dynamic module and function operands compiles
//! to the fixed-arity `apply` opcode family. When either operand is not an
//! atom, OTP reports the failed boundary as `erlang:apply/3`: the third frame
//! argument is the ordered list of ordinary call arguments. The tail opcode
//! detects this failure before deallocating its caller frame, so tail and
//! non-tail forms both retain the current BEAM function below the synthetic
//! frame.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_SRC: &str = r#"-module(dream_apply_badarg_probe).
-export([main/0, tail/3, non_tail/3]).
-compile({no_inline, [tail/3, non_tail/3]}).

tail(M, F, A) -> M:F(A).

non_tail(M, F, A) ->
    Value = M:F(A),
    {kept, Value}.

shape([{M, F, Args, Extra}, {CM, CF, CA, _} | _]) ->
    {M, F, Args, Extra, {CM, CF, CA}}.

capture(Fun) ->
    try Fun() of
        Value -> {ok, Value}
    catch
        error:badarg:Stack -> shape(Stack)
    end.

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

main() ->
    line("tail_bad_module", capture(fun() -> tail(42, foo, x) end)),
    line("tail_bad_function", capture(fun() -> tail(erlang, 42, x) end)),
    line("nontail_bad_module", capture(fun() -> non_tail(42, foo, x) end)),
    line("nontail_bad_function", capture(fun() -> non_tail(erlang, 42, x) end)),
    halt(0).
"#;

fn compile(erlc: &Path, out_dir: &Path) -> PathBuf {
    let source = out_dir.join("dream_apply_badarg_probe.erl");
    std::fs::write(&source, PROBE_SRC).expect("write apply badarg probe");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(out_dir)
        .arg(&source)
        .status()
        .expect("run pinned erlc");
    assert!(status.success(), "the pinned erlc must compile the probe");
    out_dir.join("dream_apply_badarg_probe.beam")
}

fn command(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_apply_badarg_probe:main()."])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run(mut command: Command) -> String {
    let output = command.output().expect("run apply badarg probe");
    assert!(
        output.status.success(),
        "apply badarg probe failed: {}{}",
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
fn apply_opcode_badarg_frames_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("apply-opcode-badarg");
    let _beam = compile(&otp_root.join("bin").join("erlc"), &dir);

    let oracle = run(command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    let oracle_verdicts = support::verdicts(&oracle, " -> ");
    let expected_oracle = [
        "tail_bad_module -> {erlang,apply,[42,foo,[x]],[{error_info,#{module => erl_erts_errors}}],{dream_apply_badarg_probe,tail,3}}",
        "tail_bad_function -> {erlang,apply,[erlang,42,[x]],[{error_info,#{module => erl_erts_errors}}],{dream_apply_badarg_probe,tail,3}}",
        "nontail_bad_module -> {erlang,apply,[42,foo,[x]],[{error_info,#{module => erl_erts_errors}}],{dream_apply_badarg_probe,non_tail,3}}",
        "nontail_bad_function -> {erlang,apply,[erlang,42,[x]],[{error_info,#{module => erl_erts_errors}}],{dream_apply_badarg_probe,non_tail,3}}",
    ]
    .join("\n");
    assert_eq!(
        oracle_verdicts, expected_oracle,
        "OTP apply badarg oracle drifted (want the exact four-row inventory)\nOTP said:\n{oracle_verdicts}",
    );

    {
        let dream = run(command(support::dream_bin(), true, &otp_root, &dir));
        assert_eq!(
            support::verdicts(&dream, " -> "),
            oracle_verdicts,
            "Apply and ApplyLast badarg frames must match OTP\n\
             === DREAM ===\n{dream}\n=== ORACLE ===\n{oracle}",
        );
    }
}
