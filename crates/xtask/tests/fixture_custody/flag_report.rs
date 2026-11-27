//! Logger custody of the `max_heap_size_flag` fixture under the pinned OTP.
//!
//! A handler id another caller already owns must survive the fixture's failed
//! registration; an unrelated logger event must not stand in for the heap
//! report even when it carries the worker pid and eight matching-type
//! arguments under its own format string; and a report suppressed at the
//! primary level must fail the entry instead of passing as ordinary data.

use crate::{compile_probe, require_pinned_otp, run_probe, run_probe_with_args, stage_fixtures};

const PROBE_MODULE: &str = "max_heap_flag_logger_probe";
const FLAG_MODULE: &str = "max_heap_size_flag";

const PROBE_SRC: &str = r#"-module(max_heap_flag_logger_probe).
-export([custody/0, filtered/0, suppressed/0, system_flags_rollback/0,
         mute_rejected_restores_level/0, log/2, spoof/2, parked_worker/0,
         changing_config/3]).

%% A handler id the fixture wants is already installed and owned by this
%% caller. The fixture's report/0 must fail at registration without retiring
%% the pre-existing handler, and must restore the muted default level.
custody() ->
    ok = logger:add_handler(max_heap_probe, ?MODULE, #{config => self()}),
    Before = logger:get_handler_config(max_heap_probe),
    Outcome = try max_heap_size_flag:report() of
        _Report -> reported
    catch _Class:_Reason -> registration_failed
    end,
    After = logger:get_handler_config(max_heap_probe),
    {ok, #{level := DefaultLevel}} = logger:get_handler_config(default),
    {Outcome, Before =:= After, DefaultLevel, drain_logged()}.

%% A primary filter runs before any handler, so the spoof it injects is
%% guaranteed to reach the fixture's collector ahead of the real report.
%% The spoof carries the dead worker's pid and eight matching-type arguments
%% under an unrelated format string, so only the report's own format may be
%% selected.
filtered() ->
    ok = logger:add_primary_filter(max_heap_flag_spoof,
                                   {fun ?MODULE:spoof/2, self()}),
    Verdict = try judge(max_heap_size_flag:report())
              catch Class:Reason -> {unexpected, Class, Reason}
              end,
    ok = logger:remove_primary_filter(max_heap_flag_spoof),
    Verdict.

%% With the process table exhausted (+P 1024, parked workers everywhere),
%% the fixture's child spawns raise system_limit after the VM-wide default
%% has been raised: whatever the outcome, the fixture must restore the
%% prior default, not leave its raised value installed.
system_flags_rollback() ->
    %% The exhausted table makes every spawn report loudly; only the probe's
    %% verdict belongs on this leg's output.
    ok = logger:set_handler_config(default, level, none),
    Prior = erlang:system_info(max_heap_size),
    fill_to_limit(1100),
    Outcome = try max_heap_size_flag:system_flags() of
        _Rows -> {completed, rows}
    catch Class:Reason -> {raised, Class, Reason}
    end,
    Restored = erlang:system_info(max_heap_size) =:= Prior,
    {Outcome, Restored}.

parked_worker() ->
    receive
    after infinity -> ok
    end.

%% Park workers until the process table is full: the spawn that raises
%% system_limit marks the boundary, and system_flags' own child spawns
%% raise inside the fixture under test.
fill_to_limit(0) ->
    done;
fill_to_limit(N) ->
    try spawn(fun parked_worker/0) of
        _Pid -> fill_to_limit(N - 1)
    catch
        _:_ -> table_full
    end.

%% A custom default handler that refuses muting but normalizes every
%% accepted change to emergency: if the fixture's failed mute still runs
%% the level restoration, the restoration lands on emergency instead of
%% the handler's own level.
mute_rejected_restores_level() ->
    ok = logger:remove_handler(default),
    ok = logger:add_handler(default, ?MODULE, #{level => notice, config => self()}),
    Outcome = try max_heap_size_flag:report() of
        _Rows -> completed
    catch Class:Reason -> {raised, Class, Reason}
    end,
    {ok, #{level := Level}} = logger:get_handler_config(default),
    ok = logger:remove_handler(default),
    ok = logger:add_handler(default, logger_std_h, #{level => notice}),
    {Outcome, Level =:= notice}.

%% Reject muting outright (checked against the applied new config, which
%% is what the pinned logger passes last); normalize any accepted change
%% to emergency.
changing_config(_SetOrUpdate, _OldConfig, NewConfig) ->
    case NewConfig of
        #{level := none} -> {error, mute_rejected};
        _ -> {ok, NewConfig#{level => emergency}}
    end.

log(Event, #{config := Collector}) -> Collector ! {logged, Event}.

%% With the report suppressed at the primary level, no event reaches the
%% probe handler: the fixture must raise on the missing report instead of
%% returning it as ordinary data, which would let two identical
%% missing-report results pass.
suppressed() ->
    #{level := Default} = logger:get_primary_config(),
    ok = logger:set_primary_config(level, emergency),
    Outcome = try judge(max_heap_size_flag:report())
              catch Class:Reason -> {raised, Class, Reason}
              end,
    ok = logger:set_primary_config(level, Default),
    Outcome.

spoof(#{msg := {_, [Pid | _]}}, Collector) when is_pid(Pid) ->
    Collector ! {logged, #{level => notice,
                           msg => {"worker ~p finished ~p",
                                   [Pid, 100, 200, true, true, 0,
                                    [{words, 3}], [some_frame]]},
                           meta => #{}}},
    ignore;
spoof(_Event, _Config) ->
    ignore.

%% The shape row: [level, format, pid match, max, total>max, kill, log, mq,
%% gc keys, stack is a list, meta keys, error_logger]. The format must open
%% with the erl_gc.c process line.
judge([Reason, Row]) when is_list(Row) ->
    Format = lists:nth(2, Row),
    {Reason, true, length(Row), lists:nth(1, Row), lists:nth(3, Row),
     lists:prefix("     Process:            ~p ", Format)};
judge([Reason, Row]) ->
    {Reason, false, 0, row_kind(Row), false, false}.

row_kind(Row) when is_map(Row) -> spoof_map;
row_kind(_) -> other.

drain_logged() ->
    receive
        {logged, _} -> drain_logged()
    after 0 ->
        []
    end.
"#;

/// The fixture's failed handler registration must not retire a pre-existing
/// `max_heap_probe` handler owned by another caller.
#[test]
fn preinstalled_max_heap_probe_survives_a_failed_fixture_registration() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, PROBE_MODULE, PROBE_SRC);
    stage_fixtures(dir, &[FLAG_MODULE]);
    let stdout = run_probe(&otp, dir, PROBE_MODULE, "custody");
    // `all` is the default handler's level on this `-boot no_dot_erlang`
    // node; the fixture must restore whatever it muted.
    assert_eq!(
        stdout.trim_end(),
        "{registration_failed,true,all,[]}",
        "pre-existing max_heap_probe custody drifted\nstdout:\n{stdout}"
    );
}

/// An unrelated logger event carrying the worker pid and eight matching-type
/// arguments under its own format string must not stand in for the
/// maximum-heap report.
#[test]
fn unrelated_logger_event_cannot_stand_in_for_the_heap_report() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, PROBE_MODULE, PROBE_SRC);
    stage_fixtures(dir, &[FLAG_MODULE]);
    let stdout = run_probe(&otp, dir, PROBE_MODULE, "filtered");
    assert_eq!(
        stdout.trim_end(),
        "{killed,true,12,error,true,true}",
        "heap report selection drifted\nstdout:\n{stdout}"
    );
}

/// A report suppressed at the primary level must fail the fixture's entry
/// with `{error, missing_max_heap_report}` instead of passing as ordinary
/// data.
#[test]
fn a_suppressed_report_fails_the_entry_instead_of_passing_as_data() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, PROBE_MODULE, PROBE_SRC);
    stage_fixtures(dir, &[FLAG_MODULE]);
    let stdout = run_probe(&otp, dir, PROBE_MODULE, "suppressed");
    assert_eq!(
        stdout.trim_end(),
        "{raised,error,missing_max_heap_report}",
        "suppressed-report custody drifted\nstdout:\n{stdout}"
    );
}

/// With the process table exhausted, `system_flags/0` raises `system_limit`
/// after raising the VM-wide default -- and must still restore the prior
/// default. Run under `+P 1024` so 1100 parked workers exhaust the table.
#[test]
fn a_system_limit_failure_still_restores_the_vm_wide_default() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, PROBE_MODULE, PROBE_SRC);
    stage_fixtures(dir, &[FLAG_MODULE]);
    let stdout = run_probe_with_args(
        &otp,
        dir,
        PROBE_MODULE,
        "system_flags_rollback",
        &["+P", "1024"],
    );
    assert_eq!(
        stdout.trim_end(),
        "{{raised,error,system_limit},true}",
        "system_flags rollback drifted\nstdout:\n{stdout}"
    );
}

/// A custom `default` handler that refuses muting must leave the fixture's
/// entry failing at the mute itself, with the handler's level untouched --
/// not normalized by the level restoration running after a mute that never
/// succeeded.
#[test]
fn a_refused_mute_fails_the_entry_without_touching_the_default_level() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, PROBE_MODULE, PROBE_SRC);
    stage_fixtures(dir, &[FLAG_MODULE]);
    let stdout = run_probe(&otp, dir, PROBE_MODULE, "mute_rejected_restores_level");
    assert_eq!(
        stdout.trim_end(),
        "{{raised,error,{badmatch,{error,mute_rejected}}},true}",
        "refused-mute custody drifted\nstdout:\n{stdout}"
    );
}
