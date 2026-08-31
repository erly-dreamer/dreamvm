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

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{Instruction, lower};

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

fn assert_opcode_shapes(beam: &Path) {
    let bytes = std::fs::read(beam).expect("read compiled apply badarg probe");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse apply badarg probe");
    let module = lower(&repr, &BifTable::new()).expect("lower apply badarg probe");
    assert!(
        module
            .instructions
            .iter()
            .any(|instruction| matches!(instruction, Instruction::Apply { arity: 1 })),
        "non_tail/3 must contain the fixed-arity Apply opcode",
    );
    assert!(
        module.instructions.iter().any(|instruction| matches!(
            instruction,
            Instruction::ApplyLast {
                arity: 1,
                dealloc: 0,
            }
        )),
        "tail/3 must contain the fixed-arity ApplyLast opcode",
    );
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
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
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

fn verdicts(output: &str) -> String {
    output
        .lines()
        .map(str::trim)
        .filter(|line| line.contains(" -> "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn apply_opcode_badarg_frames_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("apply-opcode-badarg");
    let beam = compile(&otp_root.join("bin").join("erlc"), &dir);
    assert_opcode_shapes(&beam);

    let oracle = run(command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    let oracle_verdicts = verdicts(&oracle);
    for expected in [
        "tail_bad_module -> {erlang,apply,[42,foo,[x]],[{error_info,#{module => erl_erts_errors}}],{dream_apply_badarg_probe,tail,3}}",
        "tail_bad_function -> {erlang,apply,[erlang,42,[x]],[{error_info,#{module => erl_erts_errors}}],{dream_apply_badarg_probe,tail,3}}",
        "nontail_bad_module -> {erlang,apply,[42,foo,[x]],[{error_info,#{module => erl_erts_errors}}],{dream_apply_badarg_probe,non_tail,3}}",
        "nontail_bad_function -> {erlang,apply,[erlang,42,[x]],[{error_info,#{module => erl_erts_errors}}],{dream_apply_badarg_probe,non_tail,3}}",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "OTP apply badarg oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}",
        );
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    {
        let dream = run(command(support::dream_bin(), true, &otp_root, &dir));
        assert_eq!(
            verdicts(&dream),
            oracle_verdicts,
            "Apply and ApplyLast badarg frames must match OTP\n\
             === DREAM ===\n{dream}\n=== ORACLE ===\n{oracle}",
        );
    }
}
