//! Differential: the `{caller}` match-spec action, DREAM vs the pinned OTP 29.
//!
//! `{caller}` is documented as "the calling function", which reads as "the
//! function that made this call". It is not. `matchCaller`
//! (`erts/emulator/beam/erl_db_util.c`) never looks at the running PC -- it
//! reads the word on top of the stack (`c_p->stop[0]`, or `c_p->stop[1]` under
//! `ERTS_FRAME_LAYOUT_FP_RA`) and resolves it with `erts_find_function_from_pc`,
//! answering `undefined` when that word is not a CP. So `{caller}` reports
//! whatever return address happens to be on top, and the CALL SHAPE decides
//! what that is.
//!
//! BEAM's frame layout (`erts/emulator/beam/emu/macros.tab`) puts each frame's
//! own CP slot at its topmost word: `AH` reserves `NeedStack + 1` words and
//! blanks the extra one (`*E = NIL`), `SAVE_CONTINUATION_POINTER` writes it and
//! `RETURN` reads it back with `cp_val(*E)`. Against that layout
//! (`erts/emulator/beam/emu/instrs.tab`):
//!
//! * `i_call` / `i_call_ext` save the continuation pointer immediately before
//!   dispatching, so a NON-tail callee sees its immediate caller's return
//!   address on top. `{caller}` is the calling function, as expected.
//! * `i_call_last` / `i_call_ext_last` `$deallocate` FIRST, popping the caller's
//!   frame *including its CP slot*, and `i_call_only` / `i_call_ext_only` never
//!   allocated a frame at all. Either way the tail-calling function leaves no
//!   return address behind, and `{caller}` names the nearest ancestor whose
//!   frame survives -- so a stacked tail chain collapses to the last function
//!   that made a non-tail call, and a tail call from a process entry point
//!   answers `undefined`.
//!
//! DREAM resolved `{caller}` from the running `(module, ip)` unconditionally,
//! which is right for the non-tail case and names the tail-CALLER for every
//! tail form -- a function OTP deliberately does not report, because its frame
//! is gone. Every tail shape was affected: local (`call_only` / `call_last`),
//! cross-module (`call_ext_only`), the stacked chain, and the `apply_last`
//! opcode.
//!
//! ## Why these arms
//!
//! Each arm reaches the same traced `target/1` by a different call shape, and
//! the answer discriminates them: an arm whose call is non-tail reports the
//! function containing the call, and an arm whose call is a tail call reports
//! the DRIVER one level further out. `-compile({no_inline, ...})` keeps the
//! compiler from folding the chain flat, and `nontail/1` consumes its callee's
//! result inside a tuple so it cannot be rewritten into a tail call.
//!
//! Two arms are spawned rather than called, because the interesting boundary is
//! the bottom of the stack: with the tail call one frame INSIDE the spawned fun
//! a frame still survives, and with the tail call made BY the entry point
//! nothing survives and OTP answers `undefined`.
//!
//! A separate `{return_trace}` run pins something the implementation depends
//! on: OTP pushes a `return_trace` continuation at exactly this seam, and it is
//! NOT what `{caller}` reports. DREAM's synthetic `TAIL_TRACE_RETURN_SENTINEL`
//! frame is the analogue, so it has to be equally invisible.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const HOP_SRC: &str = r#"-module(dream_caller_action_hop).
-export([hop/1]).
-compile({no_inline, [hop/1]}).

%% Cross-module TAIL call -> `call_ext_only`. This frame is gone by the time
%% the callee's breakpoint fires.
hop(X) -> dream_caller_action_probe:target(X).
"#;

const PROBE_SRC: &str = r#"-module(dream_caller_action_probe).
-export([main/0, target/1, nontail/1, tail_local/1,
         chain_a/1, chain_b/1, chain_c/1, dyn_tail/2, entry_tail/1,
         a_nontail/0, b_tail_local/0, c_tail_ext/0, d_tail_chain/0,
         e_dyn_tail/0, spawn_under_fun/0, spawn_at_entry/0,
         rt_a/1, rt_b/1, rt_driver/0]).
-compile({no_inline, [target/1, nontail/1, tail_local/1,
                      chain_a/1, chain_b/1, chain_c/1, dyn_tail/2,
                      entry_tail/1, a_nontail/0, b_tail_local/0,
                      c_tail_ext/0, d_tail_chain/0, e_dyn_tail/0,
                      rt_a/1, rt_b/1, rt_driver/0]}).

%% The traced callee. Every arm reaches THIS function by a different call
%% shape, and asks `{caller}` at its entry.
target(X) -> X.

%% Genuine NON-tail call: the result is consumed by the tuple build, so the
%% compiler cannot rewrite it into `call_only`.
nontail(X) -> {ok, target(X)}.

%% Tail, local, same module -> `call_only` / `call_last`.
tail_local(X) -> target(X).

%% Stacked tail chain: three frames that all vanish before the breakpoint.
chain_a(X) -> chain_b(X).
chain_b(X) -> chain_c(X).
chain_c(X) -> target(X).

%% Tail, dynamic -> `apply_last` (the name arrives as a parameter).
dyn_tail(F, X) -> ?MODULE:F(X).

%% Tail call used as a process entry point's last act.
entry_tail(X) -> target(X).

a_nontail()    -> _ = nontail(1), ok.
b_tail_local() -> _ = tail_local(1), ok.
c_tail_ext()   -> _ = dream_caller_action_hop:hop(1), ok.
d_tail_chain() -> _ = chain_a(1), ok.
e_dyn_tail()   -> _ = dyn_tail(target, 1), ok.

%% The tail call sits one frame INSIDE the spawned fun, so a frame survives.
spawn_under_fun() -> spawn(fun() -> receive go -> ok end, _ = entry_tail(1), ok end).
%% The tail call IS the entry point's last act, so nothing survives under it.
spawn_at_entry()  -> spawn(fun() -> receive go -> ok end, entry_tail(1) end).

%% `rt_a` is entered non-tail and TAIL-calls `rt_b`; both are traced. With
%% `{return_trace}` armed, OTP has pushed a return-trace continuation by the
%% time `rt_b`'s breakpoint runs, and `{caller}` must still ignore it.
rt_a(X) -> rt_b(X).
rt_b(X) -> X.
rt_driver() -> _ = rt_a(1), ok.

%% `~w`, not `~p`: the pretty-printer breaks a long term across lines and
%% `verdicts()` on the Rust side keeps one line per verdict.
line(Label, Value) -> io:format("~s -> ~w~n", [Label, Value]).

collect(Acc) ->
    receive
        {dump, To} -> To ! {events, lists:reverse(Acc)};
        {trace, _P, call, MFA, Caller} -> collect([{element(2, MFA), Caller} | Acc]);
        _ -> collect(Acc)
    end.

arm(Funs, MS)   -> [erlang:trace_pattern({?MODULE, F, 1}, MS, [local]) || F <- Funs].
disarm(Funs)    -> [erlang:trace_pattern({?MODULE, F, 1}, false, [local]) || F <- Funs].

%% Run `Fun` in THIS process with `{message,{caller}}` armed on `target/1`, and
%% report the caller MFA each delivered `call` event carried.
callers(Fun) ->
    C = spawn(fun() -> collect([]) end),
    _ = arm([target], [{'_', [], [{message, {caller}}]}]),
    _ = erlang:trace(self(), true, [call, {tracer, C}]),
    _ = Fun(),
    _ = erlang:trace(self(), false, [call]),
    _ = disarm([target]),
    dump(C).

%% Same, but the traced process is a freshly spawned one, parked in `receive`
%% until the tracer is attached.
spawned_callers(Spawn) ->
    C = spawn(fun() -> collect([]) end),
    _ = arm([target], [{'_', [], [{message, {caller}}]}]),
    P = Spawn(),
    _ = erlang:trace(P, true, [call, {tracer, C}]),
    Ref = erlang:monitor(process, P),
    P ! go,
    receive {'DOWN', Ref, process, P, _} -> ok after 5000 -> ok end,
    _ = disarm([target]),
    dump(C).

%% The `{return_trace}` control: same question, asked while OTP has a
%% return-trace continuation on the stack.
return_trace_callers(MS) ->
    C = spawn(fun() -> collect([]) end),
    _ = arm([rt_a, rt_b], MS),
    _ = erlang:trace(self(), true, [call, {tracer, C}]),
    _ = rt_driver(),
    _ = erlang:trace(self(), false, [call]),
    _ = disarm([rt_a, rt_b]),
    dump(C).

dump(C) ->
    C ! {dump, self()},
    receive {events, E} -> E after 5000 -> timeout end.

main() ->
    line("a_nontail",          callers(fun() -> a_nontail() end)),
    line("b_tail_local",       callers(fun() -> b_tail_local() end)),
    line("c_tail_ext",         callers(fun() -> c_tail_ext() end)),
    line("d_tail_chain",       callers(fun() -> d_tail_chain() end)),
    line("e_dyn_tail",         callers(fun() -> e_dyn_tail() end)),
    line("f_spawn_under_fun",  spawned_callers(fun() -> spawn_under_fun() end)),
    line("g_spawn_at_entry",   spawned_callers(fun() -> spawn_at_entry() end)),
    line("h_plain",            return_trace_callers([{'_', [], [{message, {caller}}]}])),
    line("i_return_trace",
         return_trace_callers([{'_', [], [{return_trace}, {message, {caller}}]}])),
    io:format("done -> ok~n"),
    halt(0).
"#;

fn compile(erlc: &Path, out_dir: &Path, name: &str, source: &str) {
    let path = out_dir.join(format!("{name}.erl"));
    std::fs::write(&path, source).expect("write probe source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(out_dir)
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
        .args(["-eval", "dream_caller_action_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

/// Keep only the probe's own verdict lines, so banner or logging differences
/// between the two engines cannot fail the comparison.
fn verdicts(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| line.contains(" -> "))
        .collect::<Vec<_>>()
        .join("\n")
}

fn run(mut command: Command) -> String {
    let out = command.output().expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn the_caller_action_reports_the_frame_a_tail_call_did_not_consume() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("caller-action");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_caller_action_hop", HOP_SRC);
    compile(&erlc, &dir, "dream_caller_action_probe", PROBE_SRC);

    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    let oracle = verdicts(&oracle_text);

    // State the oracle's own claim, so a future OTP that changed this semantics
    // fails here rather than letting the comparison below pass while silently
    // testing something else. `P` abbreviates the probe module below.
    const P: &str = "dream_caller_action_probe";
    for expected in [
        // Non-tail: the function containing the call, as documented.
        format!("a_nontail -> [{{target,{{{P},nontail,1}}}}]"),
        // Every tail form: the DRIVER, one level further out -- `tail_local/1`,
        // `dream_caller_action_hop:hop/1`, `chain_c/1` and `dyn_tail/2` are the
        // functions that made the call, and OTP names none of them.
        format!("b_tail_local -> [{{target,{{{P},b_tail_local,0}}}}]"),
        format!("c_tail_ext -> [{{target,{{{P},c_tail_ext,0}}}}]"),
        format!("d_tail_chain -> [{{target,{{{P},d_tail_chain,0}}}}]"),
        format!("e_dyn_tail -> [{{target,{{{P},e_dyn_tail,0}}}}]"),
        // A fun frame counts as a surviving frame.
        format!("f_spawn_under_fun -> [{{target,{{{P},'-spawn_under_fun/0-fun-0-',0}}}}]"),
        // Nothing survives under a process entry point's own tail call.
        "g_spawn_at_entry -> [{target,undefined}]".to_string(),
        // The return-trace continuation OTP pushes at this seam is invisible to
        // `{caller}`: both runs answer the same, and `rt_a/1` -- which made the
        // tail call into `rt_b/1` -- is named by neither.
        format!("h_plain -> [{{rt_a,{{{P},rt_driver,0}}}},{{rt_b,{{{P},rt_driver,0}}}}]"),
        format!("i_return_trace -> [{{rt_a,{{{P},rt_driver,0}}}},{{rt_b,{{{P},rt_driver,0}}}}]"),
        "done -> ok".to_string(),
    ] {
        assert!(
            oracle.contains(&expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle}"
        );
    }

    let dream = run(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert_eq!(
        verdicts(&dream),
        oracle,
        "`{{caller}}` must name the frame a tail call did not consume\
         \n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle_text}"
    );
}
