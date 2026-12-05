//! VERIFY differential: Common Test's `event_handler` surface vs the pinned
//! OTP.
//!
//! `dream_common_test_suite_diff` proves
//! the core `ct:run_test/1` path, and the `ct_run_*_matches_c_beam_oracle`
//! acceptance tests in `dream_ct_run_oracle.rs` prove hooks, nested parallel groups,
//! `save_config`, and the user-skip/auto-skip split. None of them observes CT's
//! *event* surface: the `#event{}` stream `ct_event` publishes to user handlers
//! installed with `{event_handler, _}`.
//!
//! That stream is a documented public API (`ct:run_test/1`'s `event_handler`
//! option, `common_test/include/ct_event.hrl`) and it is what CI integrations
//! such as `cth_surefire` and external report generators consume, so its
//! breadth -- which events fire, how many of each, and the per-case result
//! payload -- has to match C BEAM, not just the final tally.
//!
//! ## Method
//!
//! `evh_SUITE` covers the shapes that produce distinct event payloads: a
//! passing case, a `ct:fail/1` case, an explicit `{skip, _}` return, and a
//! grouped case behind `groups/0` (so the `init_per_group`/`end_per_group`
//! configuration functions appear in the stream too). `ct_probe_evh` is a
//! `gen_event` handler installed through `{event_handler, {ct_probe_evh, [Out]}}`
//! that accumulates the stream and writes five comparable lines at
//! `terminate/2`:
//!
//! * `evh_names|`: every `#event.name` seen, as a sorted `{Name, Count}`
//!   list. This is the breadth assertion: `test_start`, `start_logging`,
//!   `start_info`, `tc_start`, `tc_logfile`, `tc_done`, `test_stats`,
//!   `start_write_file`/`finished_write_file`, `test_done`, `stop_logging`.
//! * `evh_tc_done|`: the sorted `tc_done` payloads as
//!   `{Suite, FuncOrGroup, ResultTag}`, so a wrong per-case verdict or a
//!   missing configuration-function event fails even when the tally agrees.
//! * `evh_skips|`: the sorted `tc_user_skip` / `tc_auto_skip` payloads as
//!   `{EventName, Suite, Case}`, which is where the user-skip/auto-skip split
//!   shows up on the event surface.
//! * `evh_test_stats|`: the last `test_stats` payload.
//! * `evh_unmatched|`: how many `tc_done` / `tc_user_skip` / `tc_auto_skip`
//!   events carried a payload shape the handler does not recognise, so the
//!   name counts cannot include events the payload lines silently dropped.
//!
//! The lines are a projection of the stream, not the raw stream: event order
//! is not kept (names are counted, payloads are sorted), result reasons are
//! normalised to their leading tag (`ok`, `failed`, `skipped`,
//! `auto_skipped`) because the untouched reasons carry pids and stack traces,
//! skip reasons are dropped, and only the last `test_stats` payload is kept.
//!
//! Each engine gets its own staged directory (own compiled suite, own handler,
//! own log tree), passed to the driver as paths, so the runs never collide.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempDir, result_lines, tempdir};

/// A suite whose cases produce every distinct `tc_done` payload shape and every
/// per-case event kind: a pass, a `ct:fail/1`, an explicit `{skip, _}` return,
/// and a grouped case (which also puts `init_per_group`/`end_per_group` into the
/// event stream).
///
/// Two further groups exist only to reach the two events an ordinary case never
/// produces. `g_userskip`'s `init_per_group` returns `{skip, _}`, which makes CT
/// publish `tc_user_skip` for its case; `g_autoskip`'s `init_per_group` crashes,
/// which makes CT publish `tc_auto_skip`. Without them the stream never carries
/// either name and the breadth assertion would silently be narrower than it
/// looks. This is the same user-skip/auto-skip split `skip_split_SUITE` pins at
/// the tally level, observed here on the event surface instead.
const SUITE_ERL: &str = r#"-module(evh_SUITE).
-export([all/0, groups/0, suite/0,
         init_per_suite/1, end_per_suite/1,
         init_per_group/2, end_per_group/2,
         init_per_testcase/2, end_per_testcase/2]).
-export([tc_pass/1, tc_fail/1, tc_skip/1, tc_grouped/1,
         tc_userskipped/1, tc_autoskipped/1]).

suite() -> [{timetrap, {seconds, 30}}].

all() ->
    [tc_pass, tc_fail, tc_skip,
     {group, g1}, {group, g_userskip}, {group, g_autoskip}].

groups() ->
    [{g1, [], [tc_grouped]},
     {g_userskip, [], [tc_userskipped]},
     {g_autoskip, [], [tc_autoskipped]}].

init_per_suite(Config) -> Config.
end_per_suite(_Config) -> ok.

init_per_group(g_userskip, _Config) -> {skip, "group skipped by the user"};
init_per_group(g_autoskip, _Config) -> erlang:error(deliberate_group_crash);
init_per_group(_Name, Config) -> Config.

end_per_group(_Name, _Config) -> ok.
init_per_testcase(_Name, Config) -> Config.
end_per_testcase(_Name, _Config) -> ok.

tc_pass(_Config) -> ok.
tc_fail(_Config) -> ct:fail(deliberate).
tc_skip(_Config) -> {skip, "deliberately skipped"}.
tc_grouped(_Config) -> ok.
tc_userskipped(_Config) -> ok.
tc_autoskipped(_Config) -> ok.
"#;

/// The `gen_event` handler installed via `{event_handler, {ct_probe_evh, [Out]}}`.
/// It accumulates the whole `#event{}` stream and writes the five comparable
/// `tag|value` lines at `terminate/2`. `~0p` keeps each on one line so the
/// `tag|value` line filter cannot silently drop a wrapped continuation.
const HANDLER_ERL: &str = r#"-module(ct_probe_evh).
-behaviour(gen_event).
-include_lib("common_test/include/ct_event.hrl").
-export([init/1, handle_event/2, handle_call/2, handle_info/2,
         terminate/2, code_change/3]).

-record(st, {out, names = [], tc_done = [], skips = [], stats = none,
             unmatched = 0}).

init([Out]) -> {ok, #st{out = Out}}.

handle_event(#event{name = Name, data = Data}, St) ->
    {ok, record(Name, Data, St#st{names = [Name | St#st.names]})}.

record(tc_done, {Suite, Func, Result}, St) ->
    Entry = {Suite, Func, norm_result(Result)},
    St#st{tc_done = [Entry | St#st.tc_done]};
record(Name, {Suite, Func, _Reason}, St)
  when Name =:= tc_user_skip; Name =:= tc_auto_skip ->
    St#st{skips = [{Name, Suite, Func} | St#st.skips]};
record(test_stats, Stats, St) ->
    St#st{stats = Stats};
record(Name, _Data, St)
  when Name =:= tc_done; Name =:= tc_user_skip; Name =:= tc_auto_skip ->
    St#st{unmatched = St#st.unmatched + 1};
record(_Name, _Data, St) ->
    St.

%% Result reasons carry pids and stack traces; keep only the leading tag.
norm_result(ok) -> ok;
norm_result({failed, _}) -> failed;
norm_result({skipped, _}) -> skipped;
norm_result({auto_skipped, _}) -> auto_skipped;
norm_result(Other) when is_atom(Other) -> Other;
norm_result(Other) -> element(1, Other).

handle_call(_Request, St) -> {ok, ok, St}.
handle_info(_Info, St) -> {ok, St}.
code_change(_Old, St, _Extra) -> {ok, St}.

terminate(_Reason, #st{out = Out} = St) ->
    Counts = count(lists:sort(St#st.names)),
    Done = lists:sort(St#st.tc_done),
    {ok, Fd} = file:open(Out, [write]),
    io:format(Fd, "evh_names|~0p~n", [Counts]),
    io:format(Fd, "evh_tc_done|~0p~n", [Done]),
    io:format(Fd, "evh_skips|~0p~n", [lists:sort(St#st.skips)]),
    io:format(Fd, "evh_test_stats|~0p~n", [St#st.stats]),
    io:format(Fd, "evh_unmatched|~0p~n", [St#st.unmatched]),
    ok = file:close(Fd),
    ok.

count([]) -> [];
count([H | T]) ->
    {Same, Rest} = lists:splitwith(fun(X) -> X =:= H end, T),
    [{H, 1 + length(Same)} | count(Rest)].
"#;

/// Compile the suite + handler, run `ct:run_test/1` with the handler installed,
/// and echo the handler's transcript after CT's own tally.
/// `main([Dir, LogDir, Out])`: `Dir` holds the sources and their `.beam`,
/// `LogDir` receives CT's HTML tree, `Out` is the handler's transcript file.
/// `Dir` is made absolute because CT changes the working directory before the
/// handler's `init/1` runs.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir0, LogDir, Out]) ->
    Dir = filename:absname(Dir0),
    {ok, _} = compile:file(filename:join(Dir, "evh_SUITE"),
                           [{outdir, Dir}, return_errors]),
    {ok, _} = compile:file(filename:join(Dir, "ct_probe_evh"),
                           [{outdir, Dir}, return_errors]),
    true = code:add_patha(Dir),
    ok = filelib:ensure_dir(filename:join(LogDir, "x")),
    R = ct:run_test([{suite, filename:join(Dir, "evh_SUITE")},
                     {logdir, LogDir}, {auto_compile, false},
                     {event_handler, {ct_probe_evh, [Out]}}]),
    io:format("ct_result|~0p~n", [R]),
    {ok, Bin} = file:read_file(Out),
    io:format("~s", [Bin]),
    halt(0).
"#;

/// Lay out a self-contained CT working directory (suite + handler sources,
/// driver escript, empty `logs/`). Each engine gets its own.
fn work_dir(label: &str) -> TempDir {
    let dir = tempdir(label);
    std::fs::write(dir.join("evh_SUITE.erl"), SUITE_ERL).expect("write suite");
    std::fs::write(dir.join("ct_probe_evh.erl"), HANDLER_ERL).expect("write handler");
    std::fs::write(dir.join("ct.escript"), DRIVER).expect("write ct driver");
    std::fs::create_dir_all(dir.join("logs")).expect("create logdir");
    dir
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand)
/// against `work`, returning its `tag|value` lines.
fn run_driver(bin: &Path, prefix_args: &[&str], work: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(work.join("ct.escript"))
        .arg(work)
        .arg(work.join("logs"))
        .arg(work.join("events.txt"))
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn common_test event-handler driver");
    result_lines(&String::from_utf8_lossy(&out.stdout))
}

/// A `ct:run_test/1` run with a user `event_handler` publishes the same
/// `#event{}` stream on DREAM (`dreamvm escript` -- real `common_test` `.beam`
/// over DREAM's native process model) and on the pinned OTP (`escript`): the same
/// event names with the same counts, the same per-case `tc_done` verdicts
/// including the configuration functions, and the same final `test_stats`.
/// OTP runs live as a sanity gate.
#[test]
#[ignore = "OTP-oracle subprocess; runs a full ct:run_test; run via `cargo test -p dreamvm-cli --test cli_erl_core_diff dream_ct_event_handler -- --ignored`"]
fn dream_ct_event_handler_stream_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_ct_event_handler_stream_matches_otp requires mise-pinned OTP");
        return;
    };
    let otp_work = work_dir("ctevh-otp");
    let dream_work = work_dir("ctevh-dream");

    let otp_lines = run_driver(
        &support::tool_bin(&otp_root, "escript"),
        &[],
        &otp_work,
        &otp_root,
    );
    // Sanity: OTP must complete the suite with the expected
    // 2-ok/1-failed/2-user-skip/1-auto-skip tally and must have kept the handler
    // installed for the whole run (a `gen_event` handler that returns a bad
    // value is silently removed, and would leave an empty transcript that
    // trivially "matches").
    assert_eq!(
        otp_lines.first().map(String::as_str),
        Some("ct_result|{2,1,{2,1}}"),
        "sanity: pinned OTP ct:run_test produced an unexpected tally:\n{}",
        otp_lines.join("\n")
    );
    assert_eq!(
        otp_lines.len(),
        6,
        "sanity: pinned OTP must emit the tally plus five handler lines:\n{}",
        otp_lines.join("\n")
    );
    assert!(
        otp_lines[1].contains("{tc_done,") && otp_lines[1].contains("{test_start,1}"),
        "sanity: pinned OTP event stream is missing its core events:\n{}",
        otp_lines[1]
    );
    assert!(
        otp_lines[2].contains("tc_fail,failed") && otp_lines[2].contains("tc_skip,skipped"),
        "sanity: pinned OTP tc_done payloads are missing the fail/skip verdicts:\n{}",
        otp_lines[2]
    );
    // The two events an ordinary case never produces have to be present, or the
    // breadth assertion above is quietly narrower than it reads.
    assert!(
        otp_lines[3].contains("tc_user_skip") && otp_lines[3].contains("tc_auto_skip"),
        "sanity: pinned OTP must publish both skip events:\n{}",
        otp_lines[3]
    );
    assert_eq!(
        otp_lines[4..],
        ["evh_test_stats|{2,1,{2,1}}", "evh_unmatched|0"],
        "sanity: pinned OTP final stats or payload shapes drifted"
    );

    let dream_lines = run_driver(&support::dream_bin(), &["escript"], &dream_work, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM's common_test event stream diverged from the pinned OTP"
    );
}
