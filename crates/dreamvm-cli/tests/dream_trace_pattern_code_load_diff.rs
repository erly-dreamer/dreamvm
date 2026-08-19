//! Differential: which code an installed `trace_pattern` covers, DREAM vs the
//! pinned OTP 29.
//!
//! A trace pattern is not a standing query over "every function that will ever
//! exist". OTP resolves it once, against the code that is loaded when
//! `trace_pattern/3` runs: `erts_set_trace_pattern`
//! (`erts/emulator/beam/erl_bif_trace.c`) reads `erts_active_code_ix()` and
//! hands it to `erts_bp_match_functions`, and the breakpoint word it installs
//! lives in each matched function's `ErtsCodeInfo`. Two consequences follow,
//! and both are what this differential pins:
//!
//! 1. **A module loaded afterwards is not covered.** Not even by
//!    `{'_','_','_'}`, the wildcard `cprof:start/0`, `eprof`, `fprof` and
//!    `tprof` all install. Covering future loads is a separate, explicitly
//!    requested subject -- `trace_pattern(on_load, How, Flags)`, the
//!    `MFA == am_on_load` branch that stores `on_load_trace_pattern_flags` for
//!    the loader to consult.
//!
//! 2. **Reloading a module drops its breakpoints.** They stayed with the code
//!    generation that was current at pattern time, so the new generation starts
//!    with none, and the accumulator that lived behind the breakpoint is gone
//!    with it (`beam_bp.c::consolidate_bp_data` frees it).
//!
//! DREAM stores the pattern rather than materialising a breakpoint per loaded
//! function, so a stored wildcard silently kept growing over modules loaded
//! later: `cprof` reported rows for code that was not loaded when it started,
//! and `dbg:tpl({'_','_','_'}, ...)` delivered `call` events from it. The
//! committed call-profile differentials could not see this, because their
//! fixtures are all loaded before any pattern is set.
//!
//! ## Why this shape and not a simpler one
//!
//! **The late module is loaded from a directory that is NOT on the code path.**
//! `-pa` would let the pattern install itself against an autoload, or let the
//! module be loaded early by something else, and either way the probe would
//! stop testing the ordering it is about. `code:load_binary/3` from bytes read
//! off disk makes "not loaded yet" unambiguous.
//!
//! **Both surfaces are compared, not just the counters.** `call_count` and the
//! `call` trace MESSAGE are separate breakpoint classes in OTP, stored on
//! separate registry surfaces in DREAM, and the coverage bug hit both. A probe
//! that checked only the counter would pass while `dbg` still traced code the
//! pattern never matched.
//!
//! **Read-back happens while the module IS loaded.** Every `trace_info/2` call
//! below names a function that exists by the time it runs, so the answers
//! separate "no breakpoint" (`false`) from "counting" (`{call_count, N}`)
//! without depending on OTP's third answer for a function that does not exist
//! at all (`undefined`), which is a different gap.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

/// The module that is loaded *after* the pattern is installed.
const LATE_SRC: &str = r#"-module(dream_late_mod).
-export([f/0, g/1]).
-compile({no_inline, [f/0, g/1]}).
f() -> ok.
g(X) -> X + 1.
"#;

/// The probe. Takes the directory holding `dream_late_mod.beam` (deliberately
/// NOT on the code path) and prints one `label -> value` line per step.
const PROBE_SRC: &str = r#"-module(dream_codeload_probe).
-export([main/1]).

line(Label, Value) -> io:format("~s -> ~p~n", [Label, Value]).

cc(F) -> erlang:trace_info({dream_late_mod, F, 0}, call_count).

load(Bin) ->
    {module, dream_late_mod} =
        code:load_binary(dream_late_mod, "dream_late_mod.beam", Bin),
    ok.

main([Dir]) ->
    {ok, Bin} = file:read_file(filename:join(Dir, "dream_late_mod.beam")),
    line("a_not_loaded_yet", code:is_loaded(dream_late_mod) =:= false),

    %% --- a wildcard installed BEFORE the module exists ---------------------
    Matched = erlang:trace_pattern({'_', '_', '_'}, true, [call_count]),
    line("b_wildcard_matched_something", Matched > 0),
    ok = load(Bin),
    ok = dream_late_mod:f(),
    ok = dream_late_mod:f(),
    3 = dream_late_mod:g(2),
    line("c_late_module_uncovered_f", cc(f)),
    line("d_late_module_uncovered_g", erlang:trace_info({dream_late_mod, g, 1}, call_count)),

    %% Re-installing the same wildcard now that the module IS loaded covers it.
    _ = erlang:trace_pattern({'_', '_', '_'}, true, [call_count]),
    ok = dream_late_mod:f(),
    line("e_rearm_after_load_covers", cc(f)),

    %% --- reloading drops the breakpoint and its accumulator ---------------
    ok = load(Bin),
    line("f_reload_drops_breakpoint", cc(f)),
    ok = dream_late_mod:f(),
    line("g_reload_stays_uncounted", cc(f)),
    _ = erlang:trace_pattern({'_', '_', '_'}, false, [call_count]),

    %% --- the `call` MESSAGE surface, same ordering ------------------------
    line("h_late_module_call_events", late_call_events(Bin)),

    io:format("done -> ok~n"),
    halt(0).

%% Install a `[local]` wildcard, THEN load the module and call it, and tally the
%% `call` events a separate tracer process received for it. The tracer must be a
%% separate process: OTP delivers nothing when a process is its own tracer.
late_call_events(Bin) ->
    Collector = spawn(fun() -> collect([]) end),
    _ = erlang:trace_pattern({'_', '_', '_'}, true, [local]),
    _ = erlang:trace(self(), true, [call, arity, {tracer, Collector}]),
    ok = load(Bin),
    ok = dream_late_mod:f(),
    _ = erlang:trace(self(), false, [call]),
    _ = erlang:trace_pattern({'_', '_', '_'}, false, [local]),
    Collector ! {dump, self()},
    receive
        {events, Events} -> [Mfa || {dream_late_mod, _, _} = Mfa <- Events]
    after 5000 -> timeout
    end.

collect(Acc) ->
    receive
        {dump, To} -> To ! {events, lists:reverse(Acc)};
        {trace, _Pid, call, Mfa} -> collect([Mfa | Acc]);
        _ -> collect(Acc)
    end.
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
        .args(["-run", "dream_codeload_probe", "main"])
        // The late module's directory, passed as an argument rather than added
        // to the code path, so nothing can load it before the pattern is set.
        .arg(dir.join("late"))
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
fn trace_pattern_covers_only_code_loaded_when_it_ran() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("trace-pattern-code-load");
    let late_dir = dir.join("late");
    std::fs::create_dir_all(&late_dir).expect("create the off-path late directory");

    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &late_dir, "dream_late_mod", LATE_SRC);
    compile(&erlc, &dir, "dream_codeload_probe", PROBE_SRC);

    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    let oracle = verdicts(&oracle_text);

    // State the oracle's own claim, so a future OTP that changed one of these
    // semantics fails here rather than letting the comparison below pass while
    // silently testing something else.
    for expected in [
        "a_not_loaded_yet -> true",
        "b_wildcard_matched_something -> true",
        // An already-installed wildcard does not reach into code loaded later.
        "c_late_module_uncovered_f -> {call_count,false}",
        "d_late_module_uncovered_g -> {call_count,false}",
        // Re-running the same pattern after the load does cover it.
        "e_rearm_after_load_covers -> {call_count,1}",
        // Reloading drops the breakpoint AND its accumulator.
        "f_reload_drops_breakpoint -> {call_count,false}",
        "g_reload_stays_uncounted -> {call_count,false}",
        // Same rule on the `call` message surface: no events from late code.
        "h_late_module_call_events -> []",
        "done -> ok",
    ] {
        assert!(
            oracle.contains(expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle}"
        );
    }

    let dream = run(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert_eq!(
        verdicts(&dream),
        oracle,
        "a trace pattern must cover exactly the code that was loaded when it ran\
         \n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle_text}"
    );
}
