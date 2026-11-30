//! Differential regression for the interactive `iex` TAB-completion FREEZE.
//!
//! Symptom: pressing TAB in
//! `iex` on DREAM locked the VM. A prior lane traced the group process and saw
//! the wedge at `edlin:edit/5 -> string:to_graphemes/1`, but that was a red
//! herring (the redraw path is fine -- it matches OTP byte-for-byte on every
//! input). The real cause is two BIF-surface gaps, both reproduced here without
//! a PTY:
//!
//! 1. **`io:setopts([{expand_fun, F}])` was not forwarded to the group leader.**
//!    `iex/server.ex` installs its `IEx.Autocomplete` expander via
//!    `:io.setopts(expand_fun: ...)`. OTP resolves the default / `standard_io`
//!    device to `group_leader()` and sends a `{io_request, _, _, {setopts,
//!    Opts}}` to that io_server (`lib/stdlib/src/io.erl::request/3`). DREAM's
//!    per-process opt-store shim swallowed the request, so the interactive
//!    `group.erl` kept its DEFAULT `fun edlin_expand:expand/2`. On TAB the
//!    default expander calls `shell:get_state()`, which sends `{shell_state,
//!    self()}` to the iex shell and blocks in a `receive` with no timeout
//!    forever (the iex shell does not speak that protocol). That `receive` IS
//!    the freeze.  `setopts_forwards_expand_fun_to_group_leader` asserts the GL
//!    io_server actually receives the `{setopts, [{expand_fun, _}]}` request.
//!
//! 2. **`erlang:loaded/0` was unimplemented** (`nif_error(undefined)`). Once the
//!    expand_fun reaches the group, `IEx.Autocomplete.match_modules/2` calls
//!    `:erlang.loaded()` to enumerate modules; the missing BIF crashed the
//!    expander. `erlang_loaded_reports_shape_and_membership` pins its shape and membership.
//!
//! Both drivers are plain escripts (NO interactive PTY -- a missing timeout on a
//! PTY repro is what wedged the prior lane), run on `dreamvm escript` and OTP's
//! own `escript` against the same pinned OTP, comparing the script's own
//! `io:format` stdout byte-for-byte.

#[allow(unused_imports)]
use crate::support;

use support::TempDir;

use std::path::Path;
use std::process::Command;

fn tempdir(tag: &str) -> TempDir {
    support::tempdir(&format!("iex-tab-{tag}"))
}

/// Run an escript on `bin` (DREAM via the `escript` subcommand, OTP directly)
/// and return its stdout. A hard process timeout is not needed: every driver
/// here is a bounded escript with its own `after` guards and `halt(0)`.
fn run_escript(bin: &Path, subcommand: bool, otp_root: &Path, script: &Path) -> String {
    let mut cmd = Command::new(bin);
    if subcommand {
        cmd.arg("escript");
    }
    let out = cmd
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        // K-A chunk 6: byte-exact iex/PTY-shaped diff -- pin the dream VM to a
        // single scheduler so the N=cores default does not perturb timing or
        // ordering (DREAMVM_SCHEDULERS outranks the debug test-pin; OTP ignores it).
        .env("DREAMVM_SCHEDULERS", "1")
        .output()
        .expect("spawn escript");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn assert_escript_matches(tag: &str, driver: &str, sanity_marker: &str) {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: {tag} requires the mise-pinned OTP (run `mise install`)");
        return;
    };
    let dir = tempdir(tag);
    let script = dir.join("driver.escript");
    std::fs::write(&script, driver).expect("write driver escript");

    let otp = run_escript(
        &support::tool_bin(&otp_root, "escript"),
        false,
        &otp_root,
        &script,
    );
    let dream = run_escript(&support::dream_bin(), true, &otp_root, &script);

    assert!(
        otp.contains(sanity_marker),
        "[{tag}] OTP oracle did not complete (missing {sanity_marker:?}):\n{otp}"
    );
    assert_eq!(
        dream, otp,
        "[{tag}] DREAM diverged from OTP\n--- OTP ---\n{otp}\n--- DREAM ---\n{dream}"
    );
}

/// The freeze root cause. A child process whose group leader is a custom
/// io_server calls `io:setopts([{expand_fun, F}])`; the io_server must receive
/// the `{setopts, [{expand_fun, F}]}` io_request (OTP forwards it to
/// `group_leader()`). Pre-fix, DREAM swallowed it in per-process storage and the
/// io_server saw nothing -- the exact reason the interactive group keeps the
/// default `edlin_expand` expander and deadlocks `shell:get_state()` on TAB.
#[test]
fn setopts_forwards_expand_fun_to_group_leader() {
    let driver = r#"#!/usr/bin/env escript
%%! -escript
main(_) ->
    Self = self(),
    Srv = spawn(fun() -> io_server([]) end),
    Child = spawn(fun() ->
        receive go -> ok end,
        F = fun(_Before, _Opts) -> {no, [], []} end,
        R = io:setopts([{expand_fun, F}]),
        Self ! {setopts_ret, R}
    end),
    group_leader(Srv, Child),
    Child ! go,
    Ret = receive {setopts_ret, R0} -> R0 after 5000 -> timeout end,
    Srv ! {report, Self},
    Captured = receive {captured, C} -> C after 5000 -> timeout end,
    case {Ret, Captured} of
        {timeout, _} -> io:format("TIMEOUT setopts_ret~n"), halt(1);
        {_, timeout} -> io:format("TIMEOUT captured~n"), halt(1);
        _ -> ok
    end,
    %% The server must receive the very callback the child installed: a
    %% function of arity 2 that answers like `F` does.
    SawExpandFun = lists:any(
        fun({setopts, Opts}) ->
                case proplists:get_value(expand_fun, Opts) of
                    G when is_function(G, 2) -> G("x", []) =:= {no, [], []};
                    _ -> false
                end;
           (_) -> false
        end, Captured),
    io:format("setopts_ret=~p~n", [Ret]),
    io:format("server_saw_setopts_expand_fun=~p~n", [SawExpandFun]),
    io:format("captured_count=~p~n", [length(Captured)]),
    io:format("DONEMARK~n"),
    halt(0).

io_server(Acc) ->
    receive
        {io_request, From, ReplyAs, Req} ->
            From ! {io_reply, ReplyAs, ok},
            io_server([Req | Acc]);
        {report, To} ->
            To ! {captured, lists:reverse(Acc)},
            io_server(Acc)
    end.
"#;
    assert_escript_matches("setopts_gl", driver, "DONEMARK");
}

/// `erlang:loaded/0` -- IEx.Autocomplete.match_modules/2 enumerates modules with
/// it. Must be a proper list of module atoms including the preloaded `erlang` /
/// `erts_internal` (which live on the native BIF surface, not in the loaded-code
/// table) and ordinary stdlib modules. Pre-fix it raised
/// `nif_error(undefined)`, crashing the iex expander after the setopts fix.
#[test]
fn erlang_loaded_reports_shape_and_membership() {
    let driver = r#"#!/usr/bin/env escript
%%! -escript
main(_) ->
    L = erlang:loaded(),
    io:format("is_list=~p~n", [is_list(L)]),
    io:format("all_atoms=~p~n", [lists:all(fun erlang:is_atom/1, L)]),
    io:format("has_erlang=~p~n", [lists:member(erlang, L)]),
    io:format("has_erts_internal=~p~n", [lists:member(erts_internal, L)]),
    io:format("has_lists=~p~n", [lists:member(lists, L)]),
    io:format("has_init=~p~n", [lists:member(init, L)]),
    io:format("no_dups=~p~n", [length(L) =:= length(lists:usort(L))]),
    %% Loading a module that was absent adds exactly that module.
    Probe = loaded_probe_module,
    io:format("probe_before=~p~n", [lists:member(Probe, L)]),
    {ok, Probe, Bin} = compile:forms(
        [{attribute, 1, module, Probe}, {attribute, 1, export, []}, {eof, 2}],
        [binary]),
    {module, Probe} = code:load_binary(Probe, "loaded_probe_module.beam", Bin),
    After = erlang:loaded(),
    io:format("probe_after=~p~n", [lists:member(Probe, After)]),
    io:format("added=~p~n", [lists:sort(After -- L)]),
    io:format("DONEMARK~n"),
    halt(0).
"#;
    assert_escript_matches("erlang_loaded", driver, "DONEMARK");
}
