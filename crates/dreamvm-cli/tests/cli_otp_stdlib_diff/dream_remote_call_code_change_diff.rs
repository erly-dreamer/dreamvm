//! Differential: what a fully qualified call reaches across code changes, DREAM
//! vs the pinned OTP 29.
//!
//! A call site that names `M:F(...)` must reach whatever generation of `M` is
//! current when the call runs. OTP gets that from the export entry, which
//! `erts_commit_staging_code_ix` repoints on every load and `delete_code`
//! repoints at the error handler (`erts/emulator/beam/beam_bif_load.c`,
//! `erts/emulator/beam/code_ix.c`). A caller that has made the same call many
//! times has no fresher claim on the old code than one calling it for the first
//! time. These probes warm one call site, then change the code underneath it
//! and read the next answer, so a runtime that remembers where a call site went
//! last time is held to the same answers as one that looks it up:
//!
//! * `upgrade`: a load makes the new generation current for the warmed site,
//!   for dynamic `apply`, and for an external fun, while a process still inside
//!   the old generation keeps its local calls there; soft purge refuses, purge
//!   kills.
//! * `delete`: `delete_module` and `purge` turn the warmed site into `undef`
//!   with OTP's stack head, and a reload brings it back.
//! * `handler`: `'$handle_undefined_function'/2` and a process's own
//!   `error_handler` see the call whenever the target is missing, and stop
//!   seeing it once the target exists.
//! * `autoload`: a module reachable on the code path loads again after delete
//!   and purge.
//! * `on_load`: a second process calling in while a hook runs, then after it
//!   succeeds and after it fails, both for a first load (where OTP suspends the
//!   caller until the hook decides) and for an upgrade.
//! * `trace`: call tracing switched on and off at a warmed site.
//!
//! The modules under test are loaded from bytes with `code:load_binary/3`, off
//! the code path, so "not loaded" is unambiguous and nothing autoloads behind
//! the probe's back. Only `autoload` puts a module on the path.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

fn target_src(version: u32) -> String {
    format!(
        r#"-module(rc_target).
-export([f/0, serve_local/0]).
f() -> {version}.
%% Stays in this generation: the recursion is a local call.
serve_local() ->
    receive {{From, Tag}} -> From ! {{Tag, f(), rc_target:f()}}, serve_local() end.
"#
    )
}

const ONLOAD_OLD_SRC: &str = r#"-module(rc_onl).
-export([g/0]).
g() -> old.
"#;

fn onload_src(outcome: &str, value: &str) -> String {
    format!(
        r#"-module(rc_onl).
-export([g/0]).
-on_load(init/0).
init() ->
    rc_probe ! {{hook, self()}},
    receive continue -> {outcome} after 5000 -> {{error, hook_timeout}} end.
g() -> {value}.
"#
    )
}

const HANDLER_SRC: &str = r#"-module(rc_eh).
-export(['$handle_undefined_function'/2]).
'$handle_undefined_function'(F, A) -> {handled, F, A}.
"#;

const HANDLER_REAL_SRC: &str = r#"-module(rc_eh).
-export([nope/2, '$handle_undefined_function'/2]).
nope(A, B) -> {real, A, B}.
'$handle_undefined_function'(F, A) -> {handled, F, A}.
"#;

const ERROR_HANDLER_SRC: &str = r#"-module(rc_error_handler).
-export([undefined_function/3, undefined_lambda/3]).
undefined_function(M, F, A) -> {via_error_handler, M, F, A}.
undefined_lambda(M, F, A) -> {via_error_handler_lambda, M, F, A}.
"#;

const MISSING_SRC: &str = r#"-module(rc_missing).
-export([g/1]).
g(X) -> {real, X}.
"#;

const AUTOLOAD_SRC: &str = r#"-module(rc_auto).
-export([h/0]).
h() -> autoloaded.
"#;

const PROBE_SRC: &str = r#"-module(rc_probe).
-export([main/1]).

line(K, V) -> io:format("~s -> ~w~n", [K, V]).

%% Each of these is one call site that stays the same across the whole run.
site_f() -> rc_target:f().
site_apply(M, F) -> M:F().
site_missing() -> rc_missing:g(1).
site_eh() -> rc_eh:nope(1, 2).
site_onl() -> rc_onl:g().
site_auto() -> rc_auto:h().

recv() -> receive M -> M after 5000 -> timeout end.

load(Dir, Sub, Mod) ->
    {ok, Bin} = file:read_file(filename:join([Dir, Sub, atom_to_list(Mod) ++ ".beam"])),
    code:load_binary(Mod, Sub, Bin).

unload(Mod) ->
    case code:is_loaded(Mod) of
        false -> ok;
        _ -> code:delete(Mod), code:purge(Mod), ok
    end.

warm(0, _F) -> ok;
warm(N, F) -> _ = F(), warm(N - 1, F).

%% The class, reason and the head of the stack, without file and line.
outcome(F) ->
    try F() catch C:R:S -> {C, R, [{M, Fn, A} || {M, Fn, A, _} <- lists:sublist(S, 1)]} end.

main([Dir, Scenario]) ->
    true = register(rc_probe, self()),
    scenario(list_to_atom(Scenario), Dir),
    halt(0).

scenario(upgrade, Dir) ->
    {module, rc_target} = load(Dir, "v1", rc_target),
    warm(20, fun site_f/0),
    line("v1_site", site_f()),
    W = spawn(fun() -> rc_target:serve_local() end),
    W ! {self(), a},
    line("worker_before", recv()),
    {module, rc_target} = load(Dir, "v2", rc_target),
    line("v2_same_site", site_f()),
    line("v2_apply", site_apply(rc_target, f)),
    line("v2_export_fun", (fun rc_target:f/0)()),
    line("v2_erlang_apply", erlang:apply(rc_target, f, [])),
    W ! {self(), b},
    line("worker_after", recv()),
    line("soft_purge", code:soft_purge(rc_target)),
    line("check_process_code", erlang:check_process_code(W, rc_target)),
    Ref = erlang:monitor(process, W),
    line("purge", code:purge(rc_target)),
    receive {'DOWN', Ref, process, W, Why} -> line("worker_down", Why) after 5000 -> line("worker_down", timeout) end,
    line("after_purge_site", site_f()),
    line("old_gone", erlang:check_old_code(rc_target));

scenario(delete, Dir) ->
    {module, rc_target} = load(Dir, "v1", rc_target),
    warm(20, fun site_f/0),
    true = code:delete(rc_target),
    line("deleted_site", outcome(fun site_f/0)),
    line("deleted_apply", outcome(fun() -> site_apply(rc_target, f) end)),
    line("old_present", erlang:check_old_code(rc_target)),
    line("purge", code:purge(rc_target)),
    line("purged_site", outcome(fun site_f/0)),
    {module, rc_target} = load(Dir, "v2", rc_target),
    line("reloaded_site", site_f()),
    true = code:delete(rc_target),
    line("deleted_again", outcome(fun site_f/0)),
    line("purge_again", code:purge(rc_target)),
    {module, rc_target} = load(Dir, "v1", rc_target),
    line("v1_back", site_f());

scenario(handler, Dir) ->
    {module, rc_eh} = load(Dir, "eh", rc_eh),
    warm(5, fun() -> site_eh() end),
    line("hudf_first", site_eh()),
    line("hudf_second", site_eh()),
    {module, rc_eh} = load(Dir, "eh_real", rc_eh),
    line("hudf_real", site_eh()),
    {module, rc_error_handler} = load(Dir, "handler", rc_error_handler),
    erlang:process_flag(error_handler, rc_error_handler),
    line("custom_missing", site_missing()),
    erlang:process_flag(error_handler, error_handler),
    line("default_missing", outcome(fun site_missing/0)),
    erlang:process_flag(error_handler, rc_error_handler),
    {module, rc_missing} = load(Dir, "missing", rc_missing),
    line("custom_present", site_missing()),
    true = code:delete(rc_missing),
    _ = code:purge(rc_missing),
    line("custom_deleted", site_missing()),
    erlang:process_flag(error_handler, error_handler);

scenario(autoload, Dir) ->
    line("first", site_auto()),
    warm(20, fun site_auto/0),
    true = code:delete(rc_auto),
    _ = code:purge(rc_auto),
    line("after_delete_purge", site_auto()),
    line("loaded_again", code:is_loaded(rc_auto) =/= false),
    _ = Dir;

scenario(on_load_first, Dir) ->
    unload(rc_onl),
    on_load_case(Dir, "onl_ok", none),
    unload(rc_onl),
    on_load_case(Dir, "onl_fail", none);

scenario(on_load_upgrade, Dir) ->
    unload(rc_onl),
    on_load_case(Dir, "onl_ok", "onl_old"),
    unload(rc_onl),
    on_load_case(Dir, "onl_fail", "onl_old");

scenario(trace, Dir) ->
    {module, rc_target} = load(Dir, "v1", rc_target),
    warm(20, fun site_f/0),
    Self = self(),
    T = spawn(fun Loop() -> receive {go, From} -> From ! {r, site_f()}, Loop(); stop -> ok end end),
    Call = fun() -> T ! {go, Self}, receive {r, V} -> V after 5000 -> timeout end end,
    1 = erlang:trace(T, true, [call]),
    Drain = fun D() -> receive {trace, T, Tag, MFA} -> [{Tag, MFA} | D()];
                              {trace, T, Tag, MFA, Extra} -> [{Tag, MFA, Extra} | D()]
                        after 100 -> [] end end,
    line("untraced", {Call(), Drain()}),
    line("global_on_matched", erlang:trace_pattern({rc_target, f, 0}, true, [global])),
    line("global_on", {Call(), Drain()}),
    line("global_off_matched", erlang:trace_pattern({rc_target, f, 0}, false, [global])),
    line("global_off", {Call(), Drain()}),
    line("local_on_matched", erlang:trace_pattern({rc_target, f, 0}, true, [local])),
    line("local_on", {Call(), Drain()}),
    line("local_off_matched", erlang:trace_pattern({rc_target, f, 0}, false, [local])),
    line("local_off", {Call(), Drain()}),
    line("return_trace_matched",
         erlang:trace_pattern({rc_target, f, 0}, [{'_', [], [{return_trace}]}], [local])),
    line("return_trace", {Call(), Drain()}),
    line("return_trace_off", erlang:trace_pattern({rc_target, f, 0}, false, [local])),
    line("count_on_matched", erlang:trace_pattern({rc_target, f, 0}, true, [call_count])),
    _ = Call(), _ = Call(), _ = Call(),
    line("count_three", erlang:trace_info({rc_target, f, 0}, call_count)),
    line("count_off_matched", erlang:trace_pattern({rc_target, f, 0}, false, [call_count])),
    _ = Call(),
    line("count_off", erlang:trace_info({rc_target, f, 0}, call_count)),
    line("count_again_matched", erlang:trace_pattern({rc_target, f, 0}, true, [call_count])),
    _ = Call(),
    line("count_one", erlang:trace_info({rc_target, f, 0}, call_count)),
    line("global_rearmed", erlang:trace_pattern({rc_target, f, 0}, true, [global])),
    {module, rc_target} = load(Dir, "v2", rc_target),
    line("after_reload", {Call(), Drain()}),
    T ! stop.

%% Load a module whose hook blocks, call into it from a second process while the
%% hook runs, then let the hook finish. `Old` names the generation already
%% loaded (and warmed), or `none` for a first load.
on_load_case(Dir, Sub, Old) ->
    case Old of
        none -> ok;
        OldSub -> {module, rc_onl} = load(Dir, OldSub, rc_onl), warm(20, fun site_onl/0)
    end,
    Tag = Sub ++ "_" ++ case Old of none -> "first"; _ -> "upgrade" end,
    Parent = self(),
    spawn(fun() -> Parent ! {loaded, load(Dir, Sub, rc_onl)} end),
    Hook = receive {hook, Pid} -> Pid after 5000 -> error(hook_not_entered) end,
    spawn(fun() -> Parent ! {called, during, outcome(fun site_onl/0)} end),
    line(Tag ++ "_during",
         receive {called, during, R1} -> R1 after 300 -> no_answer_yet end),
    Hook ! continue,
    line(Tag ++ "_load",
         receive {loaded, L} -> element(1, L) after 5000 -> timeout end),
    spawn(fun() -> Parent ! {called, after_hook, outcome(fun site_onl/0)} end),
    line(Tag ++ "_after",
         receive {called, after_hook, R2} -> R2 after 5000 -> timeout end),
    case Old of
        none -> receive {called, during, R3} -> line(Tag ++ "_during_late", R3) after 300 -> ok end;
        _ -> ok
    end.
"#;

struct Fixture {
    dir: support::TempDir,
}

fn compile(otp_root: &Path, dir: &Path, sub: &str, sources: &[(&str, &str)]) {
    let out = dir.join(sub);
    std::fs::create_dir_all(&out).expect("create module directory");
    support::erlc(&otp_root.join("bin").join("erlc"), &out, sources);
}

fn fixture(otp_root: &Path) -> Fixture {
    let dir = tempdir("remote-call-code-change");
    let root: &Path = &dir;
    compile(otp_root, root, ".", &[("rc_probe", PROBE_SRC)]);
    compile(otp_root, root, "v1", &[("rc_target", &target_src(1))]);
    compile(otp_root, root, "v2", &[("rc_target", &target_src(2))]);
    compile(otp_root, root, "eh", &[("rc_eh", HANDLER_SRC)]);
    compile(otp_root, root, "eh_real", &[("rc_eh", HANDLER_REAL_SRC)]);
    compile(
        otp_root,
        root,
        "handler",
        &[("rc_error_handler", ERROR_HANDLER_SRC)],
    );
    compile(otp_root, root, "missing", &[("rc_missing", MISSING_SRC)]);
    compile(otp_root, root, "onl_old", &[("rc_onl", ONLOAD_OLD_SRC)]);
    compile(
        otp_root,
        root,
        "onl_ok",
        &[("rc_onl", &onload_src("ok", "new"))],
    );
    compile(
        otp_root,
        root,
        "onl_fail",
        &[("rc_onl", &onload_src("{error, refused}", "new"))],
    );
    // The autoload module is the only one on the code path.
    compile(otp_root, root, "path", &[("rc_auto", AUTOLOAD_SRC)]);
    Fixture { dir }
}

fn erl_command(
    binary: PathBuf,
    dream: bool,
    otp_root: &Path,
    dir: &Path,
    scenario: &str,
) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .arg("-pa")
        .arg(dir.join("path"))
        .args(["-run", "rc_probe", "main"])
        .arg(dir)
        .arg(scenario)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run(mut command: Command) -> String {
    let out = command.output().expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Run `scenario` on the pinned OTP and on DREAM and require the same lines.
/// `claims` states the OTP answers that matter in full, so a drifted oracle
/// fails here instead of letting the comparison pass vacuously.
fn assert_matches_otp(scenario: &str, claims: &[&str]) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let fixture = fixture(&otp_root);
    let dir: &Path = &fixture.dir;
    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        dir,
        scenario,
    ));
    let oracle = support::verdicts(&oracle_text, " -> ");
    for claim in claims {
        assert!(
            oracle.lines().any(|line| line == *claim),
            "OTP oracle drifted: expected `{claim}`\nOTP said:\n{oracle_text}"
        );
    }
    let dream_text = run(erl_command(
        support::dream_bin(),
        true,
        &otp_root,
        dir,
        scenario,
    ));
    assert_eq!(
        support::verdicts(&dream_text, " -> "),
        oracle,
        "{scenario}: DREAM diverges from OTP\n=== DREAM ===\n{dream_text}\n=== OTP ===\n{oracle_text}"
    );
}

#[test]
fn a_load_reaches_a_warmed_call_site() {
    assert_matches_otp(
        "upgrade",
        &[
            "v1_site -> 1",
            "v2_same_site -> 2",
            "v2_apply -> 2",
            "v2_export_fun -> 2",
            "v2_erlang_apply -> 2",
            "worker_after -> {b,1,2}",
            "soft_purge -> false",
            "purge -> true",
        ],
    );
}

#[test]
fn delete_and_purge_turn_a_warmed_call_site_into_undef() {
    assert_matches_otp(
        "delete",
        &[
            "reloaded_site -> 2",
            "old_present -> true",
            "purge_again -> false",
            "v1_back -> 1",
        ],
    );
}

#[test]
fn undefined_function_handlers_see_a_warmed_call_site() {
    assert_matches_otp(
        "handler",
        &[
            "hudf_first -> {handled,nope,[1,2]}",
            "hudf_real -> {real,1,2}",
        ],
    );
}

#[test]
fn an_autoloaded_module_loads_again_after_delete_and_purge() {
    assert_matches_otp(
        "autoload",
        &["first -> autoloaded", "after_delete_purge -> autoloaded"],
    );
}

#[test]
fn a_call_during_an_upgrade_on_load_hook_matches_otp() {
    assert_matches_otp(
        "on_load_upgrade",
        &[
            "onl_ok_upgrade_during -> old",
            "onl_fail_upgrade_during -> old",
        ],
    );
}

#[test]
fn a_call_during_a_first_load_on_load_hook_matches_otp() {
    assert_matches_otp(
        "on_load_first",
        &[
            "onl_ok_first_during -> no_answer_yet",
            "onl_ok_first_during_late -> new",
            "onl_fail_first_during -> no_answer_yet",
            "onl_fail_first_during_late -> {error,undef,[{rc_onl,g,[]}]}",
        ],
    );
}

#[test]
fn call_tracing_switched_mid_run_applies_at_a_warmed_call_site() {
    assert_matches_otp(
        "trace",
        &[
            "untraced -> {1,[]}",
            "global_on -> {1,[{call,{rc_target,f,[]}}]}",
        ],
    );
}
