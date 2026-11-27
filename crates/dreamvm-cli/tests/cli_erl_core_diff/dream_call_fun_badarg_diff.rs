//! Differential: CallFun badfun and badarity publication, DREAM vs pinned OTP.
//!
//! The probe retains both legacy `call_fun` and annotated `call_fun2`, plus
//! their fused tail forms. OTP detects badfun and badarity before a tail
//! instruction deallocates, so each failure retains the faulting BEAM helper
//! as the live top frame. A call that returns has pushed its continuation
//! before `call_fun` fails (beam_common.c), so a generic non-tail failure --
//! badfun, badarity, or `undef` for a fun whose code is gone and whose process
//! has no error handler -- names the helper again as the second frame. A typed
//! `call_fun2` reaches the fun's own arity check instead, and does not.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_SRC: &str = r#"-module(dream_call_fun_badarg_probe).
-export([main/0, gone_undef/0, generic_tail/2, generic_non_tail/2,
         generic2_tail/3, generic2_non_tail/3,
         typed_badarity_tail/2, typed_badarity_non_tail/2,
         typed_value_tail/1, typed_value_non_tail/1]).
-compile({no_inline, [generic_tail/2, generic_non_tail/2,
                      generic2_tail/3, generic2_non_tail/3,
                      typed_badarity_tail/2, typed_badarity_non_tail/2,
                      typed_value_tail/1, typed_value_non_tail/1]}).

generic_tail(F, A) -> F(A).
generic_non_tail(F, A) ->
    Value = F(A),
    {kept, Value}.

generic2_tail(F, A, B) -> F(A, B).
generic2_non_tail(F, A, B) ->
    Value = F(A, B),
    {kept, Value}.

typed_badarity_tail(A, B) ->
    F = fun(X) -> {typed, X} end,
    F(A, B).
typed_badarity_non_tail(A, B) ->
    F = fun(X) -> {typed, X} end,
    Value = F(A, B),
    {kept, Value}.

typed_value_tail(A) ->
    F = fun(X) -> {typed, A, X} end,
    F(value).
typed_value_non_tail(A) ->
    F = fun(X) -> {typed, A, X} end,
    Value = F(value),
    {kept, Value}.

%% The two innermost frames.
top([{M1, F1, A1, _}, {M2, F2, A2, _} | _]) -> [{M1, F1, A1}, {M2, F2, A2}].

%% Calls a fun whose module was deleted and purged, in a process with no error
%% handler: `call_fun` raises `undef` itself.
gone_undef() ->
    F = dream_call_fun_gone:make(),
    true = code:delete(dream_call_fun_gone),
    _ = code:purge(dream_call_fun_gone),
    process_flag(error_handler, dream_call_fun_no_handler),
    Value = F(),
    {kept, Value}.

capture(Fun) ->
    try Fun() of
        Value -> {ok, Value}
    catch
        error:{badfun, Value}:Stack -> {badfun, Value, top(Stack)};
        error:{badarity, {BadFun, Args}}:Stack ->
            {arity, Arity} = erlang:fun_info(BadFun, arity),
            {badarity, Arity, Args, top(Stack)};
        error:undef:Stack -> {undef, top(Stack)}
    end.

in_process(Fun) ->
    Self = self(),
    spawn(fun() -> Self ! {captured, capture(Fun)} end),
    receive {captured, Captured} -> Captured end.

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

main() ->
    One = fun(X) -> {one, X} end,
    line("call_fun_tail_badfun", capture(fun() -> generic_tail(not_a_fun, a) end)),
    line("call_fun_nontail_badfun", capture(fun() -> generic_non_tail(not_a_fun, a) end)),
    line("call_fun_tail_badarity", capture(fun() -> generic2_tail(One, a, b) end)),
    line("call_fun_nontail_badarity", capture(fun() -> generic2_non_tail(One, a, b) end)),
    line("call_fun_tail_value", capture(fun() -> generic_tail(One, a) end)),
    line("call_fun_nontail_value", capture(fun() -> generic_non_tail(One, a) end)),
    line("call_fun2_tail_badarity", capture(fun() -> typed_badarity_tail(a, b) end)),
    line("call_fun2_nontail_badarity", capture(fun() -> typed_badarity_non_tail(a, b) end)),
    line("call_fun2_tail_value", capture(fun() -> typed_value_tail(a) end)),
    line("call_fun2_nontail_value", capture(fun() -> typed_value_non_tail(a) end)),
    line("call_fun_nontail_gone_undef", in_process(fun gone_undef/0)),
    halt(0).
"#;

const GONE_SRC: &str = r#"-module(dream_call_fun_gone).
-export([make/0]).

make() -> fun() -> gone end.
"#;

fn compile(erlc: &Path, out_dir: &Path) -> PathBuf {
    let source = out_dir.join("dream_call_fun_badarg_probe.erl");
    std::fs::write(&source, PROBE_SRC).expect("write call-fun badarg probe");
    let gone = out_dir.join("dream_call_fun_gone.erl");
    std::fs::write(&gone, GONE_SRC).expect("write purged-module probe");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(out_dir)
        .arg(&source)
        .arg(&gone)
        .status()
        .expect("run pinned erlc");
    assert!(status.success(), "the pinned erlc must compile the probe");
    out_dir.join("dream_call_fun_badarg_probe.beam")
}

fn command(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_call_fun_badarg_probe:main()."])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run(mut command: Command) -> String {
    let output = command.output().expect("run call-fun badarg probe");
    assert!(
        output.status.success(),
        "call-fun badarg probe failed: {}{}",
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
fn call_fun_badarg_frames_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("call-fun-badarg");
    let _beam = compile(&otp_root.join("bin").join("erlc"), &dir);

    let oracle = run(command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    let oracle_verdicts = support::verdicts(&oracle, " -> ");
    for expected in [
        "call_fun_tail_badfun -> {badfun,not_a_fun,[{dream_call_fun_badarg_probe,generic_tail,2},{dream_call_fun_badarg_probe,capture,1}]}",
        "call_fun_nontail_badfun -> {badfun,not_a_fun,[{dream_call_fun_badarg_probe,generic_non_tail,2},{dream_call_fun_badarg_probe,generic_non_tail,2}]}",
        "call_fun_tail_badarity -> {badarity,1,[a,b],[{dream_call_fun_badarg_probe,generic2_tail,3},{dream_call_fun_badarg_probe,capture,1}]}",
        "call_fun_nontail_badarity -> {badarity,1,[a,b],[{dream_call_fun_badarg_probe,generic2_non_tail,3},{dream_call_fun_badarg_probe,generic2_non_tail,3}]}",
        "call_fun_tail_value -> {ok,{one,a}}",
        "call_fun_nontail_value -> {ok,{kept,{one,a}}}",
        "call_fun2_tail_badarity -> {badarity,1,[a,b],[{dream_call_fun_badarg_probe,typed_badarity_tail,2},{dream_call_fun_badarg_probe,capture,1}]}",
        "call_fun2_nontail_badarity -> {badarity,1,[a,b],[{dream_call_fun_badarg_probe,typed_badarity_non_tail,2},{dream_call_fun_badarg_probe,capture,1}]}",
        "call_fun2_tail_value -> {ok,{typed,a,value}}",
        "call_fun2_nontail_value -> {ok,{kept,{typed,a,value}}}",
        "call_fun_nontail_gone_undef -> {undef,[{dream_call_fun_badarg_probe,gone_undef,0},{dream_call_fun_badarg_probe,gone_undef,0}]}",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "OTP CallFun oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}",
        );
    }

    {
        let dream = run(command(support::dream_bin(), true, &otp_root, &dir));
        assert_eq!(
            support::verdicts(&dream, " -> "),
            oracle_verdicts,
            "CallFun badarg frames and closure values must match OTP\n\
             === DREAM ===\n{dream}\n=== ORACLE ===\n{oracle}",
        );
    }
}
