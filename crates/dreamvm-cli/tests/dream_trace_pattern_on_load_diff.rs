//! Differential: `trace_pattern(on_load, ...)`, DREAM vs the pinned OTP 29.
//!
//! An ordinary trace pattern covers the code that was loaded when it ran and no
//! more, which `dream_trace_pattern_code_load_diff` pins from both orderings.
//! `on_load` is the one mechanism OTP offers for the other question -- cover the
//! code that is NOT loaded yet -- and it is a separate subject rather than a
//! property of any pattern: `erts_set_trace_pattern` never sees it, because
//! `erl_bif_trace.c`'s `MFA == am_on_load` branch stores the request on the
//! session and returns `matches = 0`. The loader replays it afterwards:
//! `beam_bif_load.c::set_on_load_trace_pattern`, reached from
//! `staging_epilogue` once the staging code index is committed, calls
//! `erts_set_trace_pattern` with `specified = 1` -- a module-scope `{M,'_','_'}`
//! spec -- for every session that carries one.
//!
//! It is not an exotic corner. `eprof` installs one on every run
//! (`tools/src/eprof.erl::set_pattern_trace` -> `trace_pattern(on_load, Flag,
//! [call_time])`) and so does `fprof` (`tools/src/fprof.erl::trace_on` ->
//! `trace_pattern(on_load, MatchSpec, [local])`), each right beside the
//! `{'_','_','_'}` wildcard it is there to complete. A module loaded during the
//! profiling window is in the OTP profile because of this subject and nothing
//! else.
//!
//! ## Why this shape
//!
//! **The late module is loaded from a directory that is NOT on the code path.**
//! `-pa` would let something load it before the pattern is set, and the probe
//! would stop testing the ordering it is about. `code:load_binary/3` from bytes
//! read off disk makes "not loaded yet" unambiguous. This is the shape every
//! other committed pattern differential lacks, and it is where the defects on
//! this surface have kept living.
//!
//! **Both surfaces are compared.** `call_count` and the `call` trace MESSAGE are
//! separate breakpoint classes in OTP and separate registry surfaces in DREAM,
//! and the `on_load` request selects between them the same way an ordinary
//! pattern does.
//!
//! **The read-back is compared separately**, because `trace_info(on_load, _)`
//! answers from the stored request rather than from any breakpoint, and OTP
//! merges successive requests into it with a four-way state machine
//! (`change_on_load_trace_pattern`) instead of replacing it. Two of its answers
//! are easy to get wrong by inference and are asserted explicitly: with nothing
//! installed EVERY item answers `false`, including an item name that is
//! otherwise `badarg`; and `all` reports five items, omitting `call_time` and
//! `call_memory` even though both read back individually.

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

/// A module with an `-on_load` hook, which OTP's loader treats as a distinct
/// case: `staging_epilogue` skips `set_on_load_trace_pattern` for a module
/// whose `exception` is `am_on_load` (`beam_bif_load.c:524`), because that
/// module is not current yet. It becomes current when the hook returns, and
/// that is where its on-load pattern has to arrive.
const HOOK_SRC: &str = r#"-module(dream_late_hook_mod).
-export([f/0, init/0]).
-on_load(init/0).
-compile({no_inline, [f/0]}).
init() -> ok.
f() -> ok.
"#;

/// Coverage: does an installed `on_load` pattern reach code loaded later?
const COVERAGE_PROBE_SRC: &str = r#"-module(dream_onload_probe).
-export([main/1]).

line(Label, Value) -> io:format("~s -> ~w~n", [Label, Value]).
cc(F, A) -> erlang:trace_info({dream_late_mod, F, A}, call_count).

load(Bin) ->
    {module, dream_late_mod} =
        code:load_binary(dream_late_mod, "dream_late_mod.beam", Bin),
    ok.

main([Dir]) ->
    {ok, Bin} = file:read_file(filename:join(Dir, "dream_late_mod.beam")),
    line("a_not_loaded_yet", code:is_loaded(dream_late_mod) =:= false),

    %% `on_load` names no function, so it matches none.
    line("b_on_load_matched_nothing", erlang:trace_pattern(on_load, true, [call_count])),

    ok = load(Bin),
    ok = dream_late_mod:f(),
    ok = dream_late_mod:f(),
    3 = dream_late_mod:g(2),
    line("c_late_module_covered_f", cc(f, 0)),
    line("d_late_module_covered_g", cc(g, 1)),

    %% A reload is a new generation: the old breakpoint went with the old code,
    %% and the on-load pattern arms the new one from zero rather than resuming.
    ok = load(Bin),
    line("e_reload_rearmed_at_zero", cc(f, 0)),
    ok = dream_late_mod:f(),
    line("f_reload_counts_again", cc(f, 0)),

    %% Clearing the subject stops it covering later loads.
    line("g_clear_matched_nothing", erlang:trace_pattern(on_load, false, [call_count])),
    ok = load(Bin),
    ok = dream_late_mod:f(),
    line("h_after_clear_uncovered", cc(f, 0)),

    %% An ORDINARY wildcard is the control: it does NOT reach later code, which
    %% is what makes the rows above a property of the `on_load` subject rather
    %% than of DREAM storing patterns.
    _ = erlang:trace_pattern({'_', '_', '_'}, true, [call_count]),
    ok = load(Bin),
    ok = dream_late_mod:f(),
    line("i_ordinary_wildcard_uncovered", cc(f, 0)),
    _ = erlang:trace_pattern({'_', '_', '_'}, false, [call_count]),

    %% The `call` MESSAGE surface, same ordering.
    line("j_on_load_call_events", late_call_events(Bin)),
    line("k_on_load_meta_events", late_meta_events(Bin)),

    io:format("done -> ok~n"),
    halt(0).

%% Install `[local]` on the on-load subject, THEN load the module and call it,
%% and tally the `call` events a separate tracer received for it. The tracer
%% must be a separate process: OTP delivers nothing when a process traces
%% itself.
late_call_events(Bin) ->
    Collector = spawn(fun() -> collect([]) end),
    _ = erlang:trace_pattern(on_load, true, [local]),
    _ = erlang:trace(self(), true, [call, arity, {tracer, Collector}]),
    ok = load(Bin),
    ok = dream_late_mod:f(),
    _ = erlang:trace(self(), false, [call]),
    _ = erlang:trace_pattern(on_load, false, [local]),
    Collector ! {dump, self()},
    receive
        {events, Events} -> [Mfa || {dream_late_mod, _, _} = Mfa <- Events]
    after 5000 -> timeout
    end.

%% Meta tracing reaches newly loaded code independently of process call flags.
late_meta_events(Bin) ->
    Collector = spawn(fun() -> collect_meta([]) end),
    _ = erlang:trace_pattern(on_load, true, [{meta, Collector}]),
    ok = load(Bin),
    ok = dream_late_mod:f(),
    _ = erlang:trace_pattern(on_load, false, [meta]),
    Collector ! {dump, self()},
    receive
        {events, Events} -> [Event || {{dream_late_mod, _, _}, true} = Event <- Events]
    after 5000 -> timeout
    end.

collect_meta(Acc) ->
    receive
        {dump, To} -> To ! {events, lists:reverse(Acc)};
        {trace_ts, _Pid, call, Mfa, Timestamp} ->
            collect_meta([{Mfa, is_tuple(Timestamp) andalso tuple_size(Timestamp) =:= 3} | Acc]);
        _ -> collect_meta(Acc)
    end.

collect(Acc) ->
    receive
        {dump, To} -> To ! {events, lists:reverse(Acc)};
        {trace, _Pid, call, Mfa} -> collect([Mfa | Acc]);
        _ -> collect(Acc)
    end.
"#;

/// Read-back: what `trace_info(on_load, Item)` answers as requests are merged.
const INFO_PROBE_SRC: &str = r#"-module(dream_onload_info_probe).
-export([main/1]).

line(Label, Value) -> io:format("~s -> ~w~n", [Label, Value]).

%% `meta` answers with a tracer identity, which is a pid whose VM-local number
%% differs between two independent runs. Replace it with the atom `self` here
%% -- in the `all` list too, which embeds the same term -- so the comparison
%% still asserts WHICH process was selected without asserting its number.
item(meta) -> mask(info(meta));
item(all) ->
    case info(all) of
        {all, Items} when is_list(Items) -> {all, [mask(Item) || Item <- Items]};
        Other -> Other
    end;
item(Key) -> info(Key).

mask({meta, Tracer}) when Tracer =:= self() -> {meta, self};
mask(Other) -> Other.

info(Key) ->
    try erlang:trace_info(on_load, Key)
    catch error:badarg -> badarg
    end.

pattern(How, Flags) ->
    try erlang:trace_pattern(on_load, How, Flags)
    catch error:badarg -> badarg
    end.

%% `no_such_item` separates "nothing installed" -- where OTP returns before it
%% validates the item -- from "installed", where the same name is badarg.
dump(Tag) ->
    [line(Tag ++ "_" ++ atom_to_list(K), item(K))
     || K <- [traced, match_spec, meta, meta_match_spec, call_count, call_time,
              call_memory, all, no_such_item]].

set(Label, How, Flags) -> line(Label, pattern(How, Flags)).

main([_Dir]) ->
    dump("a_nothing_installed"),

    set("b_set_global", true, []),
    dump("b"),

    set("c_set_local_with_spec", [{'_', [], [{message, hello}]}], [local]),
    dump("c"),

    %% Breakpoint -> breakpoint merges class by class: the local scope and its
    %% spec survive while the counter is added.
    set("d_add_call_count", true, [call_count]),
    dump("d"),
    set("e_add_call_time", true, [call_time]),
    dump("e"),

    %% `pause` is "on" without adding a class, so it neither arms nor clears.
    set("f_pause_call_count", pause, [call_count]),
    dump("f"),
    set("g_restart_call_count", restart, [call_count]),
    dump("g"),

    %% `false` removes only the classes it names.
    set("h_drop_call_time", false, [call_time]),
    dump("h"),

    set("i_add_meta", true, [{meta, self()}]),
    dump("i"),

    %% Breakpoint -> global replaces every breakpoint class at once.
    set("j_back_to_global", true, []),
    dump("j"),

    set("k_clear_global", false, []),
    dump("k"),

    %% Rejections: an unknown flag, and a compiled program paired with a
    %% profile-only class.
    line("l_bad_flag", pattern(true, [no_such_flag])),
    line("m_spec_with_call_count_only", pattern([{'_', [], []}], [call_count])),

    io:format("done -> ok~n"),
    halt(0).
"#;

/// Coverage for a module whose `-on_load` hook runs as part of the load.
const HOOK_PROBE_SRC: &str = r#"-module(dream_onload_hook_probe).
-export([main/1]).

line(Label, Value) -> io:format("~s -> ~w~n", [Label, Value]).

main([Dir]) ->
    {ok, Bin} = file:read_file(filename:join(Dir, "dream_late_hook_mod.beam")),
    line("a_not_loaded_yet", code:is_loaded(dream_late_hook_mod) =:= false),
    line("b_on_load_matched_nothing", erlang:trace_pattern(on_load, true, [call_count])),
    {module, dream_late_hook_mod} =
        code:load_binary(dream_late_hook_mod, "dream_late_hook_mod.beam", Bin),
    ok = dream_late_hook_mod:f(),
    line("c_hook_module_covered", erlang:trace_info({dream_late_hook_mod, f, 0}, call_count)),
    %% The hook itself ran during the load, BEFORE the module was current, so
    %% whether it is counted is the question this row settles rather than
    %% assumes.
    line("d_hook_itself", erlang:trace_info({dream_late_hook_mod, init, 0}, call_count)),
    _ = erlang:trace_pattern(on_load, false, [call_count]),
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
fn an_on_load_pattern_covers_the_modules_loaded_after_it() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("trace-pattern-on-load");
    let late_dir = dir.join("late");
    std::fs::create_dir_all(&late_dir).expect("create the off-path late directory");

    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &late_dir, "dream_late_mod", LATE_SRC);
    compile(&erlc, &dir, "dream_onload_probe", COVERAGE_PROBE_SRC);

    let probe_arg = dir.join("late");
    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
        "dream_onload_probe",
        &probe_arg,
    ));
    let oracle = verdicts(&oracle_text);

    // State the oracle's own claim, so a future OTP that changed one of these
    // semantics fails here rather than letting the comparison below pass while
    // silently testing something else.
    for expected in [
        "a_not_loaded_yet -> true",
        // `on_load` names no function, so it reports no matches.
        "b_on_load_matched_nothing -> 0",
        // ... and yet the module loaded afterwards IS covered.
        "c_late_module_covered_f -> {call_count,2}",
        "d_late_module_covered_g -> {call_count,1}",
        // A reload re-arms from zero rather than resuming the earlier total.
        "e_reload_rearmed_at_zero -> {call_count,0}",
        "f_reload_counts_again -> {call_count,1}",
        "g_clear_matched_nothing -> 0",
        "h_after_clear_uncovered -> {call_count,false}",
        // The control: an ordinary wildcard does NOT reach later code.
        "i_ordinary_wildcard_uncovered -> {call_count,false}",
        // Same subject on the `call` message surface.
        "j_on_load_call_events -> [{dream_late_mod,f,0}]",
        "k_on_load_meta_events -> [{{dream_late_mod,f,[]},true}]",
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
        "dream_onload_probe",
        &probe_arg,
    ));
    assert_eq!(
        verdicts(&dream),
        oracle,
        "an on_load pattern must cover the code loaded after it\
         \n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle_text}"
    );
}

#[test]
fn trace_info_on_load_reads_back_the_merged_request() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("trace-info-on-load");

    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_onload_info_probe", INFO_PROBE_SRC);

    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
        "dream_onload_info_probe",
        &dir,
    ));
    let oracle = verdicts(&oracle_text);

    for expected in [
        // Nothing installed: every item answers `false`, including `all` and an
        // item name that is otherwise badarg.
        "a_nothing_installed_traced -> {traced,false}",
        "a_nothing_installed_all -> {all,false}",
        "a_nothing_installed_no_such_item -> {no_such_item,false}",
        // Global scope, with the empty match spec `true` stands for.
        "b_traced -> {traced,global}",
        "b_match_spec -> {match_spec,[]}",
        "b_no_such_item -> badarg",
        // Local scope keeps its own spec.
        "c_traced -> {traced,local}",
        "c_match_spec -> {match_spec,[{'_',[],[{message,hello}]}]}",
        // Adding a profile class does not displace the local scope or its spec.
        "d_traced -> {traced,local}",
        "d_call_count -> {call_count,true}",
        "d_match_spec -> {match_spec,[{'_',[],[{message,hello}]}]}",
        "e_call_time -> {call_time,true}",
        // `pause` is "on" without adding a class: it neither arms nor clears.
        "f_call_count -> {call_count,true}",
        "f_call_time -> {call_time,true}",
        "g_call_count -> {call_count,true}",
        // `false` removes only the class it names.
        "h_call_time -> {call_time,false}",
        "h_call_count -> {call_count,true}",
        // Meta carries its own tracer and its own (here empty) spec.
        "i_meta -> {meta,self}",
        "i_meta_match_spec -> {meta_match_spec,[]}",
        // Going global replaces every breakpoint class at once.
        "j_traced -> {traced,global}",
        "j_call_count -> {call_count,false}",
        "j_meta -> {meta,false}",
        // `all` reports FIVE items: no call_time, no call_memory.
        "j_all -> {all,[{traced,global},{match_spec,[]},{meta,false},{meta_match_spec,false},{call_count,false}]}",
        // Cleared.
        "k_traced -> {traced,false}",
        "k_all -> {all,false}",
        "l_bad_flag -> badarg",
        "m_spec_with_call_count_only -> badarg",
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
        "dream_onload_info_probe",
        &dir,
    ));
    assert_eq!(
        verdicts(&dream),
        oracle,
        "trace_info(on_load, Item) must read back the merged request\
         \n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle_text}"
    );
}

/// A module whose `-on_load` hook runs as part of the load is the case OTP's
/// loader singles out: `staging_epilogue` skips it in the pass that installs
/// on-load patterns, because it is not current at that point.
#[test]
fn an_on_load_pattern_reaches_a_module_with_an_on_load_hook() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("trace-pattern-on-load-hook");
    let late_dir = dir.join("late");
    std::fs::create_dir_all(&late_dir).expect("create the off-path late directory");

    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &late_dir, "dream_late_hook_mod", HOOK_SRC);
    compile(&erlc, &dir, "dream_onload_hook_probe", HOOK_PROBE_SRC);

    let probe_arg = dir.join("late");
    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
        "dream_onload_hook_probe",
        &probe_arg,
    ));
    let oracle = verdicts(&oracle_text);

    for expected in [
        "a_not_loaded_yet -> true",
        "b_on_load_matched_nothing -> 0",
        "done -> ok",
    ] {
        assert!(
            oracle.contains(expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle}"
        );
    }
    // The two rows this test exists for are deliberately NOT asserted against a
    // literal here: which side of the hook the pattern lands on is exactly what
    // is being measured, so the oracle's answer is the specification and the
    // comparison below is the whole assertion.
    assert!(
        oracle.contains("c_hook_module_covered -> {call_count,"),
        "the oracle must answer the covered-module row at all\nOTP said:\n{oracle}"
    );

    let dream = run(erl_command(
        support::dream_bin(),
        true,
        &otp_root,
        &dir,
        "dream_onload_hook_probe",
        &probe_arg,
    ));
    assert_eq!(
        verdicts(&dream),
        oracle,
        "an on_load pattern must reach a module with an `-on_load` hook the same way\
         \n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle_text}"
    );
}
