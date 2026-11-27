//! The exit-link driver's stalled-coordinator contract, driven over the
//! oracle generator's own standard-I/O `peer` transport and its own
//! `drv_call` helper.
//!
//! The helper is not copied here: the production
//! `dist_exit_link_make_oracle.escript` is read, its escript header is
//! stripped, and the real source is compiled into the scratch directory so
//! the probe calls the generator's `drv_call` itself. A deadline regression
//! in the generator fails this test.
//!
//! The peer boots with `connection => standard_io` -- the generator's
//! transport, with no TCP sockets. A coordinator that never answers is
//! registered on the peer, so the driver must answer from its own budget:
//! `{error, coord_timeout}` after the collect window plus the 5000 ms reply
//! grace, no earlier and well below the legacy fixed ten-second wait.

use crate::{compile_probe, require_pinned_otp, run_probe, stage_fixtures};

const PROBE_MODULE: &str = "dist_exit_link_coord_probe";
const DRV_MODULE: &str = "dist_exit_link_drv";

/// The production generator whose `drv_call` the probe must exercise.
const ORACLE_ESCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../dreamvm-test-support/sources/dist_exit_link_make_oracle.escript"
);

/// The module name the generator source is compiled under.
const ORACLE_MODULE: &str = "dist_exit_link_make_oracle";

/// The production generator source with its escript header stripped,
/// compiled as a module under its own name.
fn oracle_module_source() -> String {
    let script =
        std::fs::read_to_string(ORACLE_ESCRIPT).expect("read the oracle generator escript");
    let body = script
        .lines()
        .skip_while(|line| line.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    format!("-module({ORACLE_MODULE}).\n-compile(export_all).\n\n{body}")
}

fn probe_source() -> String {
    format!(
        r#"-module({PROBE_MODULE}).
-export([peer_headroom/0, unlink_alive_guard/0, window_mismatch_headroom/0,
         publication_guard/0, await_propagates/0, install_stall/0, stall/0,
         install_target_suspender/0, target_suspender/0]).

%% A real standard-I/O peer (the oracle generator's transport: no TCP
%% sockets, the caller stays non-distributed) runs the committed driver
%% with a coordinator that never answers. The generator's own drv_call --
%% compiled from the production escript source in this directory -- bounds
%% the peer call above the driver's worst-case wait, so the driver's own
%% phase outcome, {{error, coord_timeout}} after the collect window plus
%% the 5000 ms reply grace, is what arrives: no earlier than that budget
%% and well below the legacy fixed ten-second wait.
peer_headroom() ->
    Dir = filename:dirname(code:which(?MODULE)),
    {{ok, Peer, _PeerNode}} =
        peer:start(#{{connection => standard_io,
                     wait_boot => 30000,
                     args => ["-pa", Dir]}}),
    ok = peer:call(Peer, ?MODULE, install_stall, []),
    Started = erlang:monotonic_time(millisecond),
    Result = {ORACLE_MODULE}:drv_call(Peer, collect_exit, [self(), 100], 100),
    Elapsed = erlang:monotonic_time(millisecond) - Started,
    ok = peer:stop(Peer),
    {{Result, Elapsed >= 5100 andalso Elapsed < 10000}}.

%% A window the caller misdeclares is exactly what the helper's headroom
%% must absorb: the driver here owns a 350 ms collect window -- a 5350 ms
%% deadline once the reply grace is added -- while the caller passes only
%% 100 ms as Window. The production headroom bounds the peer call at
%% 10100 ms, so the driver's own {{error, coord_timeout}} still arrives
%% cleanly at ~5.35 s; a helper without the headroom would set a 5100 ms
%% peer deadline and time out first, 250 ms before the driver answers.
window_mismatch_headroom() ->
    Dir = filename:dirname(code:which(?MODULE)),
    {{ok, Peer, _PeerNode}} =
        peer:start(#{{connection => standard_io,
                     wait_boot => 30000,
                     args => ["-pa", Dir]}}),
    try
        ok = peer:call(Peer, ?MODULE, install_stall, []),
        Started = erlang:monotonic_time(millisecond),
        Result = {ORACLE_MODULE}:drv_call(Peer, collect_exit, [self(), 350], 100),
        Elapsed = erlang:monotonic_time(millisecond) - Started,
        {{Result, Elapsed >= 5350 andalso Elapsed < 10000}}
    after
        _ = (catch peer:stop(Peer))
    end.

%% The publication guard must refuse an incomplete capture: this one
%% observed the target surviving the exit, so the entry must raise without
%% writing an oracle file into the output directory.
publication_guard() ->
    Dir = filename:dirname(code:which(?MODULE)),
    Out = filename:join(Dir, "out"),
    ok = filelib:ensure_dir(filename:join(Out, "x")),
    Outcome = try {ORACLE_MODULE}:publish_oracle(
                     Out,
                     [{{exit2, target_survived}},
                      {{link_die, boom}},
                      {{unlink, none}},
                      {{nodedown, noconnection}}]) of
        ok -> published
    catch _Class:{{invalid_oracle_capture, _Steps}} -> raised_invalid_capture
    end,
    NotWritten = not filelib:is_regular(filename:join(Out, "exit_link.oracle")),
    {{Outcome, NotWritten}}.

%% The death-confirmation await must let a failed target_alive RPC surface
%% immediately -- a dead peer is an error to report, not an alive target to
%% retry for the whole bound. The peer server here is already stopped, so
%% the awaited peer:call fails at once.
await_propagates() ->
    Dir = filename:dirname(code:which(?MODULE)),
    {{ok, Peer, _PeerNode}} =
        peer:start(#{{connection => standard_io,
                     wait_boot => 30000,
                     args => ["-pa", Dir]}}),
    ok = peer:stop(Peer),
    Started = erlang:monotonic_time(millisecond),
    Outcome = try {ORACLE_MODULE}:await(
                    fun() ->
                        peer:call(Peer, dist_exit_link_drv, target_alive,
                                  [self()]) =:= false
                    end, 40) of
        ok -> {{returned, ok}};
        {{error, timeout}} -> {{returned, timeout}}
    catch Class:Reason ->
        {{raised, Class, reason_kind(Reason)}}
    end,
    Elapsed = erlang:monotonic_time(millisecond) - Started,
    {{Outcome, Elapsed < 10000}}.

reason_kind({{noproc, {{gen_server, call, _}}}}) ->
    noproc;
reason_kind({{unlink_target_still_alive, _Target}}) ->
    unlink_target_still_alive;
reason_kind(noproc) ->
    noproc;
reason_kind(Other) ->
    Other.

%% The unlink step's `none` is trustworthy only when the target really died:
%% kill_target/1 merely queues the exit, so a target alive past the death
%% confirmation must make the generator reject its capture. One standard-I/O
%% peer hosts both the coordinator and the target -- every unlink-phase
%% signal stays local, so no distribution is needed -- and a watcher
%% suspends the parked target inside the unlink's 500 ms drain window, so
%% the exit is never processed. The generator's own step_unlink must then
%% error instead of publishing `none` for a target that is still alive.
unlink_alive_guard() ->
    Dir = filename:dirname(code:which(?MODULE)),
    {{ok, Peer, _PeerNode}} =
        peer:start(#{{connection => standard_io,
                     wait_boot => 30000,
                     args => ["-pa", Dir]}}),
    try
        ok = peer:call(Peer, dist_exit_link_drv, start, []),
        ok = peer:call(Peer, ?MODULE, install_target_suspender, []),
        try {ORACLE_MODULE}:step_unlink(Peer, Peer) of
            none -> {{published, none}};
            Other -> {{unexpected, Other}}
        catch Class:Reason ->
            {{raised, Class, reason_kind(Reason)}}
        end
    after
        _ = (catch peer:stop(Peer))
    end.

%% Run on the peer: a coordinator that never answers, so the driver's
%% call/1 must answer from its own budget.
install_stall() ->
    true = register(delx_coord, spawn(fun stall/0)),
    ok.

stall() ->
    receive
    after infinity -> ok
    end.

%% Run on the peer hosting the target: suspend the parked target loop once
%% it shows up. The link barrier is answered within milliseconds of the
%% spawn and the kill is queued only after the unlink's own 500 ms drain
%% sleep, so a suspension at 250 ms lands inside that window: the queued
%% exit is never processed and the target stays alive through the
%% generator's death confirmation.
install_target_suspender() ->
    spawn(fun target_suspender/0),
    ok.

target_suspender() ->
    timer:sleep(250),
    Matches = [P || P <- erlang:processes(),
               erlang:process_info(P, current_function) =:=
                   {{current_function, {{dist_exit_link_drv, target_loop, 0}}}}],
    case Matches of
        [Target] ->
            true = erlang:suspend_process(Target),
            %% Hold the suspension: a suspender's death lifts it, and the
            %% target must still be suspended when the queued kill lands.
            receive
            after infinity -> ok
            end;
        _ ->
            timer:sleep(20),
            target_suspender()
    end.
"#
    )
}

/// A stalled coordinator must be answered by the driver's own
/// `coord_timeout` over the generator's own `drv_call` with its headroom
/// above the driver's deadline.
#[test]
fn stalled_coordinator_is_answered_over_the_generator_peer_call() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, ORACLE_MODULE, &oracle_module_source());
    compile_probe(&otp, dir, PROBE_MODULE, &probe_source());
    stage_fixtures(dir, &[DRV_MODULE]);
    let stdout = run_probe(&otp, dir, PROBE_MODULE, "peer_headroom");
    assert_eq!(
        stdout.trim_end(),
        "{{error,coord_timeout},true}",
        "stalled coordinator contract drifted\nstdout:\n{stdout}"
    );
}

/// The unlink step must reject its capture when the target survives its
/// kill: a live target could turn the recorded `none` into a lie once the
/// queued exit finally lands.
#[test]
fn the_unlink_step_rejects_a_capture_while_the_target_remains_alive() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, ORACLE_MODULE, &oracle_module_source());
    compile_probe(&otp, dir, PROBE_MODULE, &probe_source());
    stage_fixtures(dir, &[DRV_MODULE]);
    let stdout = run_probe(&otp, dir, PROBE_MODULE, "unlink_alive_guard");
    assert_eq!(
        stdout.trim_end(),
        "{raised,error,unlink_target_still_alive}",
        "unlink alive-target guard drifted\nstdout:\n{stdout}"
    );
}

/// A misdeclared window must not defeat the helper's headroom: with the
/// driver owning a 350 ms collect window (5350 ms deadline) and only 100 ms
/// declared, the production `drv_call` still bounds the peer call above the
/// real driver deadline and receives `{error, coord_timeout}` cleanly.
#[test]
fn a_misdeclared_window_is_absorbed_by_the_helper_headroom() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, ORACLE_MODULE, &oracle_module_source());
    compile_probe(&otp, dir, PROBE_MODULE, &probe_source());
    stage_fixtures(dir, &[DRV_MODULE]);
    let stdout = run_probe(&otp, dir, PROBE_MODULE, "window_mismatch_headroom");
    assert_eq!(
        stdout.trim_end(),
        "{{error,coord_timeout},true}",
        "window-mismatch headroom drifted\nstdout:\n{stdout}"
    );
}

/// The oracle publication guard must reject an incomplete capture without
/// writing the reference file.
#[test]
fn the_publication_guard_rejects_an_incomplete_capture() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, ORACLE_MODULE, &oracle_module_source());
    compile_probe(&otp, dir, PROBE_MODULE, &probe_source());
    stage_fixtures(dir, &[DRV_MODULE]);
    let stdout = run_probe(&otp, dir, PROBE_MODULE, "publication_guard");
    assert_eq!(
        stdout.trim_end(),
        "{raised_invalid_capture,true}",
        "publication guard drifted\nstdout:\n{stdout}"
    );
}

/// A failed `target_alive` RPC must surface immediately from the
/// death-confirmation await instead of retrying the whole bound and
/// misreporting a dead peer as an alive target.
#[test]
fn a_failed_target_alive_rpc_surfaces_without_retrying_the_bound() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, ORACLE_MODULE, &oracle_module_source());
    compile_probe(&otp, dir, PROBE_MODULE, &probe_source());
    stage_fixtures(dir, &[DRV_MODULE]);
    let stdout = run_probe(&otp, dir, PROBE_MODULE, "await_propagates");
    assert_eq!(
        stdout.trim_end(),
        "{{raised,exit,noproc},true}",
        "await propagation drifted\nstdout:\n{stdout}"
    );
}
