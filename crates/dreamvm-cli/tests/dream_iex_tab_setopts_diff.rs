//! Differential regression for the interactive `iex` TAB-completion FREEZE.
//!
//! Symptom (filed top-priority in `docs/process/backlog.md`): pressing TAB in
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
//!    expander. `erlang_loaded_lists_all_loaded_modules` pins its shape.
//!
//! Both drivers are plain escripts (NO interactive PTY -- a missing timeout on a
//! PTY repro is what wedged the prior lane), run on `dream escript` and OTP's
//! own `escript` against the same pinned OTP 29.0.1, comparing the script's own
//! `io:format` stdout byte-for-byte.

use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

fn tempdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-iex-tab-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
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
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        // K-A chunk 6: byte-exact iex/PTY-shaped diff -- pin the dream VM to a
        // single scheduler so the N=cores default does not perturb timing or
        // ordering (DREAM_SCHEDULERS outranks the debug test-pin; OTP ignores it).
        .env("DREAM_SCHEDULERS", "1")
        .output()
        .expect("spawn escript");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn assert_escript_matches(tag: &str, driver: &str, sanity_marker: &str) {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: {tag} requires the mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };
    let dir = tempdir(tag);
    let script = dir.join("driver.escript");
    std::fs::write(&script, driver).expect("write driver escript");

    let otp = run_escript(&otp_bin(&otp_root, "escript"), false, &otp_root, &script);
    let dream = run_escript(&dream_bin(), true, &otp_root, &script);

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
/// the `{setopts, [{expand_fun, _}]}` io_request (OTP forwards it to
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
    SawExpandFun = lists:any(
        fun({setopts, Opts}) -> proplists:is_defined(expand_fun, Opts);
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
fn erlang_loaded_lists_all_loaded_modules() {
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
    io:format("DONEMARK~n"),
    halt(0).
"#;
    assert_escript_matches("erlang_loaded", driver, "DONEMARK");
}
