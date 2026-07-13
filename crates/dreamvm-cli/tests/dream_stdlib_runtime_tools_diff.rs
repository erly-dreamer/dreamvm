//! Differential sweep of `runtime_tools`, `observer` (headless data path),
//! and `sasl`/`release_handler` vs OTP 29.0.1.
//!
//! ## Modules covered
//!
//! - **`observer_backend`** (`observer` app): `sys_info/0`, `get_table_list/2`,
//!   `vsn/0`, `get_port_list/0`, `get_socket_list/0`. These are the headless
//!   data-collection entry points used by `observer` and `etop` -- no GUI
//!   required. `socket_info/0` is excluded: it calls `socket:info()` which
//!   requires the `prim_socket` NIF (esock); both DREAM and an esock-disabled
//!   OTP crash on this call, so the crash is OTP-faithful, not a DREAM bug.
//!
//! - **`dbg`** (`runtime_tools` app): full tracer lifecycle
//!   (start/tracer/p/tp/tpl/ltp/ln/ctp/ctpl/stop_clear) exercised at the
//!   pure-API level without an attached trace port.
//!
//! - **`scheduler`** (`runtime_tools` app): `sample/0`, `sample_all/0`,
//!   `utilization/1,2`, `get_sample/0`. Shape-checked (not value-checked,
//!   since wall-clock counts vary).
//!
//! - **`msacc`** (`runtime_tools` app): the full run-to-completion contract --
//!   `available/0` (now `true`, matching OTP: msacc presents as compiled-in),
//!   `start/0`, `stats/0`, `stop/0`, `reset/0`, and `print/0` returning `ok`.
//!   `statistics(microstate_accounting)` returns the per-scheduler list whether
//!   the flag is on or off (`undefined` is the not-compiled-in value); returning
//!   it when off used to crash `msacc:print/0` with `{case_clause, undefined}`.
//!
//! - **`sasl` / `release_handler`**: `which_releases/0` after starting the
//!   `sasl` app, `release_handler:which_releases/1`.
//!
//! - **`system_information`**: `sanity_check/0`; `load_report/2` via a
//!   pre-built report term (bypasses the `report()` internal that calls
//!   `erl_parse:parse_term/1` on ~158K tokens -- 400x slower in DREAM's
//!   interpreter than OTP's JIT, tracked as the Gate-2 dispatch perf wall in
//!   backlog.md).
//!
//! ## What this guards
//!
//! These modules are pure OTP stdlib bytecode loaded from the code path.
//! DREAM does not intercept them as BIFs. Passing here proves that the full
//! dispatch path -- `dreamvm escript` -> OTP `.beam` -> interpreter -> lower
//! BIF surface -- produces byte-identical output vs OTP 29.0.1's own `escript`
//! on the same battery. Regressions in the BIF surface DREAM owns surface
//! immediately.
//!
//! ## OTP citation
//!
//! OTP 29.0.1.

use std::path::{Path, PathBuf};
use std::process::Command;

// ---------------------------------------------------------------------------
// Infrastructure helpers
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_escript(otp_root: &Path) -> PathBuf {
    otp_root.join("bin").join("escript")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

fn tempfile(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-rt-sweep-{tag}-{}-{nanos}.escript",
        std::process::id()
    ));
    p
}

fn write_escript(tag: &str, body: &str) -> PathBuf {
    let path = tempfile(tag);
    std::fs::write(&path, body).expect("write escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&path)
            .expect("stat escript")
            .permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&path, perm).expect("chmod escript");
    }
    path
}

/// Run an escript to completion and return stdout.
fn run_escript_simple(bin: &Path, prefix_args: &[&str], script: &Path) -> String {
    let mut cmd = Command::new(bin);
    cmd.args(prefix_args).arg(script).env("RUST_LOG", "off");
    // K-A chunk 6: this suite reads erlang:system_info(schedulers)/scheduler
    // counters, so it is count-sensitive. Pin the dream VM to a single
    // scheduler so the new N=cores default does not perturb the assertion
    // (DREAM_SCHEDULERS outranks the debug test-pin; OTP's escript ignores it).
    cmd.env("DREAM_SCHEDULERS", "1");
    let out = cmd.output().expect("spawn escript");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Run `system_information:sanity_check/0` with the pinned Elixir code path.
///
/// The shipped DREAM binary includes Elixir applications even when entered as
/// `escript`. The matching reference is therefore Elixir, not bare OTP:
/// prerelease Elixir versions are reported as invalid application versions by
/// OTP's numeric-only runtime dependency checker.
fn run_elixir_sanity_check() -> Option<String> {
    let out = Command::new("elixir")
        .args([
            "-e",
            ":io.format('sanity_check=~p~n', [:system_information.sanity_check()])",
        ])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Extract lines that start with a given label prefix like "KEY=".
fn line_value<'a>(stdout: &'a str, key: &str) -> Option<&'a str> {
    stdout
        .lines()
        .find(|l| l.starts_with(key))
        .map(|l| l[key.len()..].trim())
}

// ---------------------------------------------------------------------------
// observer_backend sweep
// ---------------------------------------------------------------------------

/// Escript that probes the headless `observer_backend` surface and emits
/// KEY=VALUE lines comparable across DREAM and OTP.
const OBSERVER_BACKEND_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% sys_info/0 -- must return a proplist with known keys.
    Info = observer_backend:sys_info(),
    io:format("sys_info_is_list=~p~n", [is_list(Info)]),
    io:format("sys_info_len=~p~n", [length(Info) > 10]),
    %% vsn/0 -- returns {ok, VersionString}.
    {ok, Vsn} = observer_backend:vsn(),
    io:format("vsn_is_list=~p~n", [is_list(Vsn)]),
    %% get_table_list/2 -- returns list of proplists for ETS tables.
    Tables = observer_backend:get_table_list(ets, []),
    io:format("get_table_list_is_list=~p~n", [is_list(Tables)]),
    %% get_port_list/0 -- returns list of port info proplists.
    Ports = observer_backend:get_port_list(),
    io:format("get_port_list_is_list=~p~n", [is_list(Ports)]),
    %% get_socket_list/0 -- returns list (may be empty when esock not loaded).
    Socks = observer_backend:get_socket_list(),
    io:format("get_socket_list_is_list=~p~n", [is_list(Socks)]),
    halt(0).
"#;

/// DREAM's `observer_backend` data surface matches OTP 29.0.1 byte-for-byte
/// on every structural predicate in the battery.
#[test]
fn dream_observer_backend_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: observer_backend sweep requires mise OTP 29.0.1");
        return;
    };
    let script = write_escript("obs-backend", OBSERVER_BACKEND_PROBE);
    let otp_out = run_escript_simple(&otp_escript(&otp_root), &[], &script);
    let dream_out = run_escript_simple(&dream_bin(), &["escript"], &script);
    let _ = std::fs::remove_file(&script);

    for key in &[
        "sys_info_is_list=",
        "sys_info_len=",
        "vsn_is_list=",
        "get_table_list_is_list=",
        "get_port_list_is_list=",
        "get_socket_list_is_list=",
    ] {
        let otp_val = line_value(&otp_out, key);
        let dream_val = line_value(&dream_out, key);
        assert_eq!(
            otp_val, dream_val,
            "observer_backend divergence on {key}\notp={otp_out}\ndream={dream_out}"
        );
    }
}

// ---------------------------------------------------------------------------
// dbg lifecycle sweep
// ---------------------------------------------------------------------------

const DBG_LIFECYCLE_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% Full tracer lifecycle: start -> tp -> tpl -> p -> ltp -> ln -> stop.
    {ok, _Pid} = dbg:start(),
    {ok, _} = dbg:tracer(process, {fun(Msg, Acc) -> [Msg|Acc] end, []}),
    {ok, _} = dbg:p(self(), call),
    {ok, _} = dbg:tp(lists, sum, []),
    {ok, _} = dbg:tpl(lists, sum, [{'_',[],[{return_trace}]}]),
    %% ltp/0 prints pattern info to stdout; it returns ok, not a list.
    ok = dbg:ltp(),
    %% ln/0 prints traced nodes; same.
    ok = dbg:ln(),
    %% ctp/ctpl/ctpg return {ok, [{matched,...}]} not plain ok.
    {ok, _} = dbg:ctp(),
    {ok, _} = dbg:ctpl(),
    {ok, _} = dbg:ctpg(),
    ok = dbg:stop(),
    io:format("dbg_lifecycle=ok~n"),
    halt(0).
"#;

/// DREAM's `dbg` module lifecycle matches OTP 29.0.1.
#[test]
fn dream_dbg_lifecycle_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dbg lifecycle sweep requires mise OTP 29.0.1");
        return;
    };
    let script = write_escript("dbg-lifecycle", DBG_LIFECYCLE_PROBE);
    let otp_out = run_escript_simple(&otp_escript(&otp_root), &[], &script);
    let dream_out = run_escript_simple(&dream_bin(), &["escript"], &script);
    let _ = std::fs::remove_file(&script);

    let otp_val = line_value(&otp_out, "dbg_lifecycle=");
    let dream_val = line_value(&dream_out, "dbg_lifecycle=");
    assert_eq!(
        otp_val,
        Some("ok"),
        "OTP dbg_lifecycle failed unexpectedly\notp={otp_out}"
    );
    assert_eq!(
        dream_val,
        Some("ok"),
        "DREAM dbg_lifecycle failed\ndream={dream_out}"
    );
}

// ---------------------------------------------------------------------------
// scheduler module sweep
// ---------------------------------------------------------------------------

const SCHEDULER_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% sample/0 returns a {scheduler_wall_time, Entries} tuple.
    Sample = scheduler:sample(),
    io:format("sample_is_tuple=~p~n", [is_tuple(Sample)]),
    {scheduler_wall_time, Entries} = Sample,
    io:format("entries_nonempty=~p~n", [length(Entries) > 0]),
    %% sample_all/0 same shape.
    SampleAll = scheduler:sample_all(),
    io:format("sample_all_is_tuple=~p~n", [is_tuple(SampleAll)]),
    %% utilization/2 returns a list of 4-tuples.
    S1 = scheduler:sample(),
    S2 = scheduler:sample(),
    Util = scheduler:utilization(S1, S2),
    io:format("util_is_list=~p~n", [is_list(Util)]),
    io:format("util_has_total=~p~n", [lists:keymember(total, 1, Util)]),
    io:format("util_has_weighted=~p~n", [lists:keymember(weighted, 1, Util)]),
    %% utilization/1 (from single sample) also returns a list.
    Util1 = scheduler:utilization(S1),
    io:format("util1_is_list=~p~n", [is_list(Util1)]),
    %% get_sample/0 and get_sample_all/0 are aliases.
    GS = scheduler:get_sample(),
    io:format("get_sample_is_tuple=~p~n", [is_tuple(GS)]),
    GSA = scheduler:get_sample_all(),
    io:format("get_sample_all_is_tuple=~p~n", [is_tuple(GSA)]),
    halt(0).
"#;

/// DREAM's `scheduler` module returns structurally correct results matching
/// OTP 29.0.1. Values (wall-clock counters) are not compared.
#[test]
fn dream_scheduler_module_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: scheduler sweep requires mise OTP 29.0.1");
        return;
    };
    let script = write_escript("scheduler", SCHEDULER_PROBE);
    let otp_out = run_escript_simple(&otp_escript(&otp_root), &[], &script);
    let dream_out = run_escript_simple(&dream_bin(), &["escript"], &script);
    let _ = std::fs::remove_file(&script);

    for key in &[
        "sample_is_tuple=",
        "entries_nonempty=",
        "sample_all_is_tuple=",
        "util_is_list=",
        "util_has_total=",
        "util_has_weighted=",
        "util1_is_list=",
        "get_sample_is_tuple=",
        "get_sample_all_is_tuple=",
    ] {
        let otp_val = line_value(&otp_out, key);
        let dream_val = line_value(&dream_out, key);
        assert_eq!(
            otp_val, dream_val,
            "scheduler divergence on {key}\notp={otp_out}\ndream={dream_out}"
        );
    }
}

// ---------------------------------------------------------------------------
// msacc: available/0 behavior
// ---------------------------------------------------------------------------

const MSACC_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Avail = msacc:available(),
    io:format("msacc_available=~p~n", [Avail]),
    %% start/stop/reset return the erlang:system_flag(microstate_accounting, ...)
    %% prior-boolean; shapes match across both VMs.
    StartR = msacc:start(),
    io:format("msacc_start_is_bool=~p~n", [is_boolean(StartR)]),
    _ = burn(50000, 0),
    %% stats/0 must be a proper list (the per-thread microstate records).
    Stats = msacc:stats(),
    io:format("msacc_stats_is_list=~p~n", [is_list(Stats) andalso Stats =/= []]),
    StopR = msacc:stop(),
    io:format("msacc_stop_is_bool=~p~n", [is_boolean(StopR)]),
    ResetR = msacc:reset(),
    io:format("msacc_reset_is_bool=~p~n", [is_boolean(ResetR)]),
    %% print/0 folds over the gathered stats -- it CRASHES on a VM that returns
    %% `undefined` from statistics(microstate_accounting) (the pre-fix DREAM bug:
    %% `{case_clause, undefined}` inside lists:map/2). Capture whether it runs.
    PrintR = try msacc:print() of R -> R catch C:E -> {C, E} end,
    io:format("msacc_print_ok=~p~n", [PrintR =:= ok]),
    halt(0).

burn(0, Acc) -> Acc;
burn(N, Acc) -> burn(N - 1, Acc + N).
"#;

/// DREAM's `msacc` tool RUNS end-to-end, matching a standard OTP 29 node.
///
/// A standard (msacc-compiled-in) OTP build returns a per-thread list from
/// `erlang:statistics(microstate_accounting)` whether the flag is on or off
/// (`erl_msacc.c`: the GATHER request never yields a non-value, so `undefined`
/// is only the *not-compiled-in* value). DREAM used to return `undefined` when
/// the flag was off, which made `msacc:available/0` report `false` and, worse,
/// `msacc:print/0` CRASH with `{case_clause, undefined}` inside `lists:map/2`
/// -- a user-observable divergence from OTP, which prints a microstate table.
///
/// This test pins the no-surprises fix: `msacc:available/0` matches OTP (both
/// `true`), `msacc:stats/0` is a non-empty per-scheduler list on both, and
/// `msacc:print/0` returns `ok` on both (no crash). The counter *values* differ
/// (DREAM accounts a faithful 5-state subset and its scheduler set differs), so
/// only the run-to-completion contract is diffed, not the numbers.
#[test]
fn dream_msacc_available_and_print_match_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: msacc sweep requires mise OTP 29.0.1");
        return;
    };
    let script = write_escript("msacc", MSACC_PROBE);
    let otp_out = run_escript_simple(&otp_escript(&otp_root), &[], &script);
    let dream_out = run_escript_simple(&dream_bin(), &["escript"], &script);
    let _ = std::fs::remove_file(&script);

    // Every observable must now MATCH OTP byte-for-byte: available/stats-shape/
    // start/stop/reset booleans, and -- the load-bearing pin -- print returning
    // ok (a VM that returns `undefined` from the msacc statistics primitive
    // would crash print and report `msacc_print_ok=false`).
    for key in &[
        "msacc_available=",
        "msacc_start_is_bool=",
        "msacc_stats_is_list=",
        "msacc_stop_is_bool=",
        "msacc_reset_is_bool=",
        "msacc_print_ok=",
    ] {
        let otp_val = line_value(&otp_out, key);
        let dream_val = line_value(&dream_out, key);
        assert_eq!(
            otp_val, dream_val,
            "msacc divergence on {key}\notp={otp_out}\ndream={dream_out}"
        );
    }
    // Absolute assertions (not just DREAM==OTP): a standard OTP node is
    // available and prints, so DREAM must too.
    assert_eq!(
        line_value(&dream_out, "msacc_available="),
        Some("true"),
        "DREAM msacc:available/0 must be true (msacc presents as compiled-in): {dream_out}"
    );
    assert_eq!(
        line_value(&dream_out, "msacc_print_ok="),
        Some("true"),
        "DREAM msacc:print/0 must run to completion (no {{case_clause, undefined}}): {dream_out}"
    );
}

// ---------------------------------------------------------------------------
// sasl / release_handler sweep
// ---------------------------------------------------------------------------

const SASL_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    ok = application:start(sasl),
    %% which_releases/0 returns a list of {Name, Vsn, Apps, Status} tuples.
    Rels = release_handler:which_releases(),
    io:format("which_releases_is_list=~p~n", [is_list(Rels)]),
    io:format("which_releases_nonempty=~p~n", [length(Rels) > 0]),
    case Rels of
        [{Name, Vsn, Apps, Status}|_] ->
            io:format("release_name_is_list=~p~n", [is_list(Name)]),
            io:format("release_vsn_is_list=~p~n", [is_list(Vsn)]),
            io:format("release_apps_is_list=~p~n", [is_list(Apps)]),
            io:format("release_status_is_atom=~p~n", [is_atom(Status)]);
        _ ->
            io:format("release_name_is_list=unexpected~n")
    end,
    %% which_releases/1 with a filter returns a list (may be empty for non-permanent).
    Current = release_handler:which_releases(current),
    io:format("which_releases_current_is_list=~p~n", [is_list(Current)]),
    Permanent = release_handler:which_releases(permanent),
    io:format("which_releases_permanent_is_list=~p~n", [is_list(Permanent)]),
    halt(0).
"#;

/// DREAM's `sasl`/`release_handler` surface matches OTP 29.0.1.
#[test]
fn dream_sasl_release_handler_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: sasl sweep requires mise OTP 29.0.1");
        return;
    };
    let script = write_escript("sasl", SASL_PROBE);
    let otp_out = run_escript_simple(&otp_escript(&otp_root), &[], &script);
    let dream_out = run_escript_simple(&dream_bin(), &["escript"], &script);
    let _ = std::fs::remove_file(&script);

    for key in &[
        "which_releases_is_list=",
        "which_releases_nonempty=",
        "release_name_is_list=",
        "release_vsn_is_list=",
        "release_apps_is_list=",
        "release_status_is_atom=",
        "which_releases_current_is_list=",
        "which_releases_permanent_is_list=",
    ] {
        let otp_val = line_value(&otp_out, key);
        let dream_val = line_value(&dream_out, key);
        assert_eq!(
            otp_val, dream_val,
            "sasl divergence on {key}\notp={otp_out}\ndream={dream_out}"
        );
    }
}

// ---------------------------------------------------------------------------
// system_information sweep (using pre-built report to avoid parse perf wall)
// ---------------------------------------------------------------------------

const SYSTEM_INFORMATION_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% sanity_check/0 does not require the gen_server to be running.
    SC = system_information:sanity_check(),
    io:format("sanity_check=~p~n", [SC]),
    %% load_report/2 with a pre-built report bypasses the internal report()
    %% call that invokes erl_parse:parse_term/1 on ~158K tokens (400x slower
    %% in DREAM's interpreter than OTP's JIT -- the Gate-2 dispatch perf wall).
    {ok, _} = system_information:start(),
    Report = [{system_information_version, "1.0"},
              {system_information, [{system_info,
                                      [{system_version, "test"}]},
                                    {init_arguments, []},
                                    {code_paths, []},
                                    {code, []},
                                    {erts_compile_info, []},
                                    {beam_dynamic_libraries, "n/a"},
                                    {environment_erts, []},
                                    {environment, []},
                                    {sanity_check, ok}]}],
    LoadR = system_information:load_report(data, Report),
    io:format("load_report=~p~n", [LoadR]),
    system_information:stop(),
    halt(0).
"#;

/// DREAM's `system_information` surface matches OTP 29.0.1.
///
/// `sanity_check/0` runs without the gen_server. `load_report/2` is called
/// with a pre-built report term to bypass the `report()` internal which
/// invokes `erl_parse:parse_term/1` on ~158K tokens. On the current
/// interpreter that call takes ~14s vs ~34ms on OTP's JIT, causing the escript
/// boot-driver budget to be exhausted. The pre-built path tests the full
/// gen_server dispatch without triggering the performance wall.
#[test]
fn dream_system_information_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: system_information sweep requires mise OTP 29.0.1");
        return;
    };
    let script = write_escript("sys-info", SYSTEM_INFORMATION_PROBE);
    let otp_out = run_escript_simple(&otp_escript(&otp_root), &[], &script);
    let dream_out = run_escript_simple(&dream_bin(), &["escript"], &script);
    let _ = std::fs::remove_file(&script);

    let Some(elixir_out) = run_elixir_sanity_check() else {
        eprintln!("skip sanity_check comparison: pinned Elixir is not on PATH");
        assert_eq!(
            line_value(&otp_out, "load_report="),
            line_value(&dream_out, "load_report=")
        );
        return;
    };
    assert_eq!(
        line_value(&elixir_out, "sanity_check="),
        line_value(&dream_out, "sanity_check="),
        "system_information sanity_check divergence\nelixir={elixir_out}\ndream={dream_out}"
    );
    assert_eq!(
        line_value(&otp_out, "load_report="),
        line_value(&dream_out, "load_report="),
        "system_information load_report divergence\notp={otp_out}\ndream={dream_out}"
    );
}
