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
//! An on-load candidate also clears the previous generation's breakpoints at
//! staging admission, before its hook runs (`beam_bif_load.c::finish_loading`).
//! This happens even if the hook refuses and the old code remains current.
//! The blocked-hook control distinguishes that boundary from failure cleanup:
//! a pattern rearmed while the hook runs must survive its refusal.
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
//!
//! ## The other ordering
//!
//! Everything above arms a pattern and then loads. The second test here runs
//! the reverse -- load, THEN arm -- because that ordering is the one a rule
//! expressed at the load seam can get wrong, and no amount of pattern-then-load
//! coverage can see it.
//!
//! A pattern armed after a load is installed against the generation that is
//! already current, so it must simply stay installed. What makes it worth
//! pinning is that a load in DREAM is not one event: a module can be published
//! for the running slot and then reconciled into the scheduler-wide registry
//! afterwards, and a "forget this module's breakpoints" rule attached to a
//! publication seam retracts a live pattern if it runs a second time for the
//! same generation. So each route below leaves the slot the load ran in --
//! by yielding, by suspending on a timer, and by waiting for another process --
//! and then keeps counting.
//!
//! It walks every `code:*` entry point that publishes a module, plus a plain
//! module-miss autoload, because they do not share one publication path.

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

/// The routes a module can become current by, in the order the probe walks
/// them. Each is a distinct entry point rather than a rename of one path.
const LOAD_ROUTES: [&str; 6] = [
    "b_load_binary",
    "c_load_file",
    "d_ensure_loaded",
    "e_load_abs",
    "f_atomic_load",
    "g_autoload",
];

/// The reverse-ordering probe: load first, arm the pattern second, then leave
/// the slot the load ran in and keep counting.
const ORDER_PROBE_SRC: &str = r#"-module(dream_codeload_order_probe).
-export([main/1]).

line(Label, Value) -> io:format("~s -> ~p~n", [Label, Value]).

cc() -> erlang:trace_info({dream_late_mod, f, 0}, call_count).

%% Return at once so `init` finishes booting. The worker then runs under the
%% ordinary post-boot scheduler, where a load and the bookkeeping that follows
%% it at the end of the slot are separate events. Driving the probe from the
%% boot evaluator instead would exercise a different loop.
main([Dir]) ->
    Worker = spawn(fun() -> worker(Dir) end),
    _ = spawn(fun() -> watchdog(Worker) end),
    ok.

%% The worker halts on success, so arriving here means it died or wedged.
%% Turn either into a failed comparison rather than a hung test run.
watchdog(Worker) ->
    Ref = erlang:monitor(process, Worker),
    receive
        {'DOWN', Ref, _, _, Reason} -> line("watchdog", {worker_died, Reason})
    after 30000 -> line("watchdog", timeout)
    end,
    halt(1).

worker(Dir) ->
    await_boot(),
    Beam = filename:join(Dir, "dream_late_mod.beam"),
    {ok, Bin} = file:read_file(Beam),
    line("a_not_loaded_yet", code:is_loaded(dream_late_mod) =:= false),
    Rows =
        route("b_load_binary",
              fun() ->
                  {module, dream_late_mod} =
                      code:load_binary(dream_late_mod, "dream_late_mod.beam", Bin)
              end) ++
        route("c_load_file",
              fun() -> {module, dream_late_mod} = code:load_file(dream_late_mod) end) ++
        route("d_ensure_loaded",
              fun() -> {module, dream_late_mod} = code:ensure_loaded(dream_late_mod) end) ++
        route("e_load_abs",
              fun() -> {module, dream_late_mod} = code:load_abs(filename:rootname(Beam)) end) ++
        route("f_atomic_load",
              fun() ->
                  ok = code:atomic_load([{dream_late_mod, "dream_late_mod.beam", Bin}])
              end) ++
        %% No `code:*` call at all -- the module miss autoloads it.
        route("g_autoload", fun() -> ok = dream_late_mod:f() end),
    [line(Label, Value) || {Label, Value} <- Rows],
    io:format("done -> ok~n"),
    halt(0).

await_boot() ->
    case init:get_status() of
        {started, _} -> ok;
        _ -> receive after 10 -> ok end, await_boot()
    end.

%% Load by one route, THEN arm a pattern over the module, then leave the slot
%% the load ran in. The count must keep climbing across the boundary: the
%% pattern was installed against the generation that is current, so nothing the
%% load's own bookkeeping does afterwards may retract it.
route(Name, Load) ->
    unload(),
    _ = Load(),
    Matched = erlang:trace_pattern({dream_late_mod, f, 0}, true, [call_count]),
    ok = dream_late_mod:f(),
    Same = cc(),
    cross_a_slot_boundary(),
    ok = dream_late_mod:f(),
    After = cc(),
    Off = erlang:trace_pattern({dream_late_mod, f, 0}, false, [call_count]),
    [{Name ++ "_matched", Matched},
     {Name ++ "_same_slot", Same},
     {Name ++ "_after_boundary", After},
     {Name ++ "_disarm_matched", Off},
     {Name ++ "_after_disarm", cc()}].

unload() ->
    case code:is_loaded(dream_late_mod) of
        false -> ok;
        _ ->
            true = code:delete(dream_late_mod),
            _ = code:purge(dream_late_mod),
            ok
    end.

%% Three different ways to leave the slot: a voluntary yield, a timer suspend,
%% and a wait on another process.
cross_a_slot_boundary() ->
    erlang:yield(),
    receive after 10 -> ok end,
    Me = self(),
    spawn(fun() -> Me ! crossed end),
    receive crossed -> ok end.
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

fn erl_command(
    binary: PathBuf,
    dream: bool,
    otp_root: &Path,
    code_path: &Path,
    probe: &str,
    probe_arg: &Path,
) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(code_path)
        .args(["-run", probe, "main"])
        .arg(probe_arg)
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

    // The late module's directory is passed as an argument rather than added to
    // the code path, so nothing can load it before the pattern is set.
    let probe_arg = dir.join("late");
    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
        "dream_codeload_probe",
        &probe_arg,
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

    let dream = run(erl_command(
        support::dream_bin(),
        true,
        &otp_root,
        &dir,
        "dream_codeload_probe",
        &probe_arg,
    ));
    assert_eq!(
        verdicts(&dream),
        oracle,
        "a trace pattern must cover exactly the code that was loaded when it ran\
         \n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle_text}"
    );
}

/// The reverse ordering: arm the pattern AFTER the load, then cross a slot
/// boundary.
///
/// The module lives on the code path here, because the subject is the ordering
/// rather than the discovery -- `g_autoload` needs a module a miss can find,
/// and the probe still asserts nothing loaded it before the walk starts.
#[test]
fn a_pattern_armed_after_a_load_survives_the_slot_boundary() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("trace-pattern-code-load-order");

    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_late_mod", LATE_SRC);
    compile(&erlc, &dir, "dream_codeload_order_probe", ORDER_PROBE_SRC);

    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
        "dream_codeload_order_probe",
        &dir,
    ));
    let oracle = verdicts(&oracle_text);

    // State the oracle's own claim in full, so a future OTP that changed any of
    // this fails here rather than letting the comparison below pass while
    // silently testing something else.
    let mut expected = vec!["a_not_loaded_yet -> true".to_string()];
    for route in LOAD_ROUTES {
        expected.push(format!("{route}_matched -> 1"));
        // Armed against the generation the load made current, so it counts.
        expected.push(format!("{route}_same_slot -> {{call_count,1}}"));
        // Still armed one slot later: the load is finished, and finishing it
        // does not retract a pattern installed against the code it published.
        expected.push(format!("{route}_after_boundary -> {{call_count,2}}"));
        // Disarming is observable, so the reads above were real answers rather
        // than a surface that had already been emptied.
        expected.push(format!("{route}_disarm_matched -> 1"));
        expected.push(format!("{route}_after_disarm -> {{call_count,false}}"));
    }
    expected.push("done -> ok".to_string());
    let expected = expected.join("\n");
    assert_eq!(
        oracle, expected,
        "OTP oracle drifted\nOTP said:\n{oracle_text}"
    );

    let dream = run(erl_command(
        support::dream_bin(),
        true,
        &otp_root,
        &dir,
        "dream_codeload_order_probe",
        &dir,
    ));
    assert_eq!(
        verdicts(&dream),
        oracle,
        "a pattern armed after a load must survive the rest of the load\
         \n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle_text}"
    );
}

const REFUSED_ON_LOAD_SRC: &str = r#"-module(dream_late_mod).
-on_load(init/0).
-export([f/0]).
init() ->
    whereis(dream_onload_trace_probe) !
        {hook,self(),erlang:trace_info({?MODULE,f,0},call_count)},
    receive continue -> {error,refused} after 5000 -> {error,hook_timeout} end.
f() -> new.
"#;

const REFUSED_ON_LOAD_PROBE_SRC: &str = r#"-module(dream_onload_trace_probe).
-export([main/1]).
line(K,V) -> io:format("~s -> ~w~n",[K,V]).
cc() -> erlang:trace_info({dream_late_mod,f,0},call_count).
main([Dir]) ->
    true = register(?MODULE,self()),
    {ok,Old} = file:read_file(filename:join([Dir,"old","dream_late_mod.beam"])),
    {ok,Refused} = file:read_file(filename:join([Dir,"refused","dream_late_mod.beam"])),
    {module,dream_late_mod} = code:load_binary(dream_late_mod,"old",Old),
    exercise("unarmed",false,Refused),
    exercise("rearmed",true,Refused),
    halt(0).
exercise(Label,Rearm,Bin) ->
    1 = erlang:trace_pattern({dream_late_mod,f,0},true,[call_count]),
    ok = dream_late_mod:f(),
    line(Label ++ "_before",cc()),
    Parent = self(),
    spawn(fun() -> Parent ! {loaded,code:load_binary(dream_late_mod,"refused",Bin)} end),
    Hook = receive {hook,Pid,Count} -> line(Label ++ "_hook",Count),Pid
           after 5000 -> error(hook_not_entered) end,
    ok = dream_late_mod:f(),
    line(Label ++ "_during",cc()),
    case Rearm of
        true -> 1 = erlang:trace_pattern({dream_late_mod,f,0},true,[call_count]),
                ok = dream_late_mod:f();
        false -> ok
    end,
    Hook ! continue,
    receive {loaded,Result} -> line(Label ++ "_load",Result)
    after 5000 -> error(load_not_finished) end,
    line(Label ++ "_after",cc()),
    ok = dream_late_mod:f(),
    line(Label ++ "_later",cc()).
"#;

#[test]
fn on_load_admission_clears_old_breakpoints_before_the_hook() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("trace-pattern-refused-on-load");
    let old = dir.join("old");
    let refused = dir.join("refused");
    std::fs::create_dir_all(&old).expect("create old code directory");
    std::fs::create_dir_all(&refused).expect("create refused code directory");
    let erlc = otp_root.join("bin/erlc");
    compile(&erlc, &old, "dream_late_mod", LATE_SRC);
    compile(&erlc, &refused, "dream_late_mod", REFUSED_ON_LOAD_SRC);
    compile(
        &erlc,
        &dir,
        "dream_onload_trace_probe",
        REFUSED_ON_LOAD_PROBE_SRC,
    );
    let otp = verdicts(&run(erl_command(
        otp_root.join("bin/erl"),
        false,
        &otp_root,
        &dir,
        "dream_onload_trace_probe",
        &dir,
    )));
    assert_eq!(
        otp,
        [
            "unarmed_before -> {call_count,1}",
            "unarmed_hook -> {call_count,false}",
            "unarmed_during -> {call_count,false}",
            "unarmed_load -> {error,on_load_failure}",
            "unarmed_after -> {call_count,false}",
            "unarmed_later -> {call_count,false}",
            "rearmed_before -> {call_count,1}",
            "rearmed_hook -> {call_count,false}",
            "rearmed_during -> {call_count,false}",
            "rearmed_load -> {error,on_load_failure}",
            "rearmed_after -> {call_count,1}",
            "rearmed_later -> {call_count,2}",
        ]
        .join("\n")
    );
    let dream = verdicts(&run(erl_command(
        support::dream_bin(),
        true,
        &otp_root,
        &dir,
        "dream_onload_trace_probe",
        &dir,
    )));
    assert_eq!(dream, otp);
}
