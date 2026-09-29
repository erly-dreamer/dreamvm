//! Differential: calling `fun M:F/A` whose target does not resolve, DREAM vs
//! the pinned OTP 29.
//!
//! `fun M:F/A` with a *variable* module compiles to `make_fun/3`, and calling
//! the result goes through `call_fun` rather than `call_ext`. That arm had two
//! defects, both of which this pins:
//!
//! 1. **It signalled autoload on any unresolved target, not just an absent
//!    module.** Autoload's "already failed" guard is keyed on the MODULE, so a
//!    module that loads perfectly well but does not export the function never
//!    trips it: signal, load, re-run the `call_fun`, miss again, signal again
//!    -- a livelock that burns a core and never raises. The `CallExt` arm has
//!    always drawn the distinction the comment there spells out ("Module
//!    PRESENT but the export is missing -> a genuine catchable undef"); the
//!    `call_fun` arm did not.
//!
//! 2. **An absent module raised `badfun` instead of `undef`.** `badfun` is for
//!    calling a term that is not a fun. Here the term IS a fun; what failed is
//!    resolving its target, which OTP reports as `undef` in all three miss
//!    shapes -- absent module, absent function, and function present but not
//!    exported.
//!
//! ## Why this shape and not a simpler one
//!
//! `fun lists:'__info__'/1` written literally does NOT reproduce it: the
//! compiler folds a literal module into the non-`make_fun/3` form, which
//! resolves down a different path. Dynamic `apply(Fun, Args)` has its own
//! handler-disposition oracle in `dreamvm-sched`; using it here would stop this
//! test from isolating the direct CallFun family. The module and function
//! therefore arrive here through `list_to_atom/1`, which no compiler can
//! constant-fold, and the fun is invoked with a direct call.
//!
//! ## What it cost in practice
//!
//! `elixir_import:import/6` asks a module for its macros with
//! `fun Ref:'__info__'/1`. Erlang modules answer by not having that function,
//! so **every `import :lists` in Elixir wedged the VM**. That took out
//! `warning_test.exs` (117 cases) and blocked re-recording 20 Elixir corpus
//! baselines. A wall bound is mandatory here: the regression is a hang, so an
//! unbounded test would trade a fast failure for a stuck CI job.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Generous next to the ~1s the whole battery needs on either engine, and far
/// under nextest's slow-timeout, so the livelock reports as a test failure
/// naming the variant rather than as an aborted run.
const WALL: Duration = Duration::from_secs(120);

/// The probe. `main/0` walks every miss shape and prints one line each.
///
/// `list_to_atom/1` defeats constant folding, so `fun M:F/1` really is the
/// `make_fun/3` form. `no_inline` keeps `probe/2` from being folded into its
/// caller, where the literals would become visible again.
const PROBE_SRC: &str = r#"-module(dream_extfun_probe).
-export([main/0, probe/2]).
-compile({no_inline, [probe/2]}).

probe(MStr, FStr) ->
    M = list_to_atom(MStr),
    F = list_to_atom(FStr),
    G = fun M:F/1,
    try G([a, b]) of
        V -> {ok, V}
    catch
        C:E -> {C, case E of {R, _} -> R; _ -> E end}
    end.

tail_probe(MStr, FStr) ->
    M = list_to_atom(MStr),
    F = list_to_atom(FStr),
    G = fun M:F/1,
    G([a, b]).

nontail_probe(MStr, FStr) ->
    M = list_to_atom(MStr),
    F = list_to_atom(FStr),
    G = fun M:F/1,
    Value = G([a, b]),
    {kept, Value}.

frame_probe(Fun) ->
    try Fun() of
        Value -> {ok, Value}
    catch
        error:undef:Stack ->
            {undef, [{M, F, A} || {M, F, A, _} <- Stack,
                                  lists:member(M, [dream_extfun_probe, lists])]}
    end.

main() ->
    MakeFun = fun(M, F, A) ->
        try is_function(erlang:make_fun(M, F, A))
        catch error:badarg -> badarg end
    end,
    io:format("make_fun_args -> ~p~n",
              [[MakeFun(42, abs, 1), MakeFun(erlang, 42, 1),
                MakeFun(erlang, abs, -1), MakeFun(erlang, abs, 256),
                MakeFun(erlang, abs, 1 bsl 80),
                MakeFun(dream_no_such_module_xyz, foo, 255)]]),
    io:format("fun_to_list_external -> ~s~n",
              [erlang:fun_to_list(erlang:make_fun(erlang, abs, 1))]),
    io:format("fun_to_list_quoted -> ~s~n",
              [erlang:fun_to_list(erlang:make_fun('a-esc', 'b-esc', 1))]),
    io:format("fun_to_list_unicode -> ~w~n",
              [erlang:fun_to_list(erlang:make_fun(list_to_atom([233]), f, 1))]),
    io:format("fun_to_list_local -> ~s~n",
              [erlang:fun_to_list(fun() -> ok end)]),
    io:format("fun_to_list_badarg -> ~p~n",
              [try erlang:fun_to_list(42) of _ -> accepted
               catch error:badarg -> badarg end]),
    io:format("present    -> ~p~n", [probe("lists", "reverse")]),
    io:format("no_function-> ~p~n", [probe("lists", "__info__")]),
    io:format("no_module  -> ~p~n", [probe("dream_no_such_module_xyz", "foo")]),
    io:format("private    -> ~p~n", [probe("lists", "-map/2-lists^map/1-0-")]),
    io:format("handler    -> ~p~n", [probe("dream_extfun_handler", "nope")]),
    io:format("tail_frame -> ~0p~n",
              [frame_probe(fun() -> tail_probe("lists", "__info__") end)]),
    io:format("nontail_frame-> ~0p~n",
              [frame_probe(fun() -> nontail_probe("lists", "__info__") end)]),
    io:format("done~n"),
    halt(0).
"#;

/// A module that answers for its own missing functions. OTP reaches
/// `'$handle_undefined_function'/2` from a fun call too, not only from a
/// static remote call, so the miss above must arrive here rather than raise.
const HANDLER_SRC: &str = r#"-module(dream_extfun_handler).
-export(['$handle_undefined_function'/2]).

'$handle_undefined_function'(F, Args) -> {handled, F, Args}.
"#;

struct Run {
    text: String,
    timed_out: bool,
    elapsed: Duration,
}

fn run_bounded(mut command: Command) -> Run {
    let started = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn probe");
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll probe") {
            Some(_) => break,
            None if started.elapsed() >= WALL => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    let out = child.wait_with_output().expect("collect probe");
    Run {
        text: format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        timed_out,
        elapsed: started.elapsed(),
    }
}

/// Keep only the probe's own verdict lines, so incidental banner or logging
/// differences between the two engines cannot fail the comparison.
fn verdicts(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| line.contains("->"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn compile(erlc: &Path, dir: &Path, name: &str, source: &str) {
    let path = dir.join(format!("{name}.erl"));
    std::fs::write(&path, source).expect("write probe source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&path)
        .status()
        .expect("run erlc");
    assert!(status.success(), "the pinned erlc must compile {name}.erl");
}

fn erl_command(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_extfun_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn dream_external_fun_misses_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("external-fun-undef");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_extfun_probe", PROBE_SRC);
    compile(&erlc, &dir, "dream_extfun_handler", HANDLER_SRC);

    let oracle = run_bounded(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    assert!(
        !oracle.timed_out,
        "the OTP oracle must not hang (took {:?}):\n{}",
        oracle.elapsed, oracle.text
    );

    // State the oracle's claim explicitly. If a future OTP stopped reporting
    // these as `undef`, the comparison below would still pass while silently
    // testing something else.
    let oracle_verdicts = verdicts(&oracle.text);
    for expected in [
        "fun_to_list_external -> fun erlang:abs/1",
        "fun_to_list_quoted -> fun 'a-esc':'b-esc'/1",
        "fun_to_list_unicode -> [102,117,110,32,195,169,58,102,47,49]",
        "fun_to_list_badarg -> badarg",
        "present    -> {ok,[b,a]}",
        "no_function-> {error,undef}",
        "no_module  -> {error,undef}",
        "private    -> {error,undef}",
        "handler    -> {ok,{handled,nope,[[a,b]]}}",
        "tail_frame -> {undef,[{lists,'__info__',[[a,b]]},{dream_extfun_probe,frame_probe,1},{dream_extfun_probe,main,0}]}",
        "nontail_frame-> {undef,[{lists,'__info__',[[a,b]]},{dream_extfun_probe,nontail_probe,2},{dream_extfun_probe,frame_probe,1},{dream_extfun_probe,main,0}]}",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}"
        );
    }
    assert!(
        oracle_verdicts.contains("fun_to_list_local -> #Fun<dream_extfun_probe."),
        "OTP did not print the local fun from the probe module: {oracle_verdicts}"
    );

    let dream = run_bounded(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert!(
        !dream.timed_out,
        "DREAM hung calling an unresolvable `fun M:F/A` -- the autoload retry \
         livelock is back (ran {:?} before the {WALL:?} bound). Output so far:\n{}",
        dream.elapsed, dream.text
    );
    assert_eq!(
        verdicts(&dream.text),
        oracle_verdicts,
        "every `fun M:F/A` miss must answer exactly as OTP does\n\
         === DREAM ===\n{}\n=== ORACLE ===\n{}",
        dream.text,
        oracle.text
    );
}
