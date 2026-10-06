-module(fprof_driver).
-export([run/1, go/1, helper/1]).

%% Self-contained fprof differential driver, using the REAL OTP fprof module
%% via its LIVE TRACER-PROCESS path (fprof.erl docs: "fprof can also skip the
%% file step and trace to a tracer process that does the profiling in runtime").
%%
%% Why the tracer-process path (not fprof:apply's default file path):
%% fprof:apply/3 forces `{file, "fprof.trace"}` -> a `dbg:trace_port(file, _)`
%% linked-in `trace_file_drv` PORT that writes the raw binary trace to disk.
%% DREAM has the in-VM `trace_ip_drv` (IP tracer) but not the `trace_file_drv`
%% file-trace driver; that native-driver subsystem is scoped out of the trace
%% layer (docs/crates/dreamvm-trace.md). The tracer-process path needs only what
%% DREAM already supports: `erlang:trace(P, true, [{tracer, Pid}, call,
%% return_to, ...])` delivery to a designated tracer process + the
%% `{message,{{cp,{caller}}}}` local match-spec, both of which are differentially
%% pinned against OTP 29.0.1 by dreamvm-sched/tests/trace_matchspec_oracle.rs.
%%
%% Sequence (OTP fprof.erl, tools-4.2):
%%   1. fprof:profile([start])        -> spawns the in-VM tracer client process
%%                                       (spawn_link_trace_client + an ETS table)
%%                                       and returns {ok, ProfilerPid}.
%%   2. fprof:trace([start, {tracer, ProfilerPid}, {procs, [self()]}])
%%                                    -> trace_on/3 sets the [call, return_to,
%%                                       arity, timestamp, set_on_spawn, ...]
%%                                       flags + the {{cp,{caller}}} match-spec,
%%                                       routing trace messages to ProfilerPid.
%%   3. run the workload (go/1).
%%   4. fprof:trace([stop])           -> the tracer client receives end_of_trace
%%                                       and finalises the profile ITSELF, so no
%%                                       separate fprof:profile(stop) is issued
%%                                       (that races to {error, not_profiling}).
%%   5. fprof:analyse([{dest, File}]) -> writes the call-graph report to a plain
%%                                       file (file:open + io:format -- NOT the
%%                                       trace port), then file:consult/1 reads
%%                                       the deterministic per-MFA CALL COUNTS
%%                                       back (the CNT column). Time (ACC/OWN) is
%%                                       wall-volatile and dropped.
%%
%% Group-leader redirect (headless harness):
%% fprof's tracer client and analyser write progress chatter
%% ("Reading trace data...~n", "End of trace!~n", the per-1000-events dots --
%% `fprof.erl::info/4`, `info_dots/3`) to GROUP_LEADER, captured at
%% `fprof:profile([start])` time as `group_leader()` of THIS process. Under the
%% bare test scheduler the inherited `user` io-server has no terminal sink, so
%% those `io:format(user, _, _)` requests never get an `{io_reply,...}` and the
%% tracer client wedges in `TrapWaiting` on the io round-trip. We point this
%% process's group leader at a plain FILE io device first (DREAM's
%% `file_io_server` answers the io_server protocol), so the chatter lands in a
%% file -- exactly OTP's `fprof:profile([start])` semantics, just with a file
%% group leader instead of the shell. The leader is restored on the way out.
%%
%% `Dir` is a hermetic tempdir supplied by the caller for fprof's files.
run(Dir) ->
    LogFile = filename:join(Dir, "fprof_progress.log"),
    {ok, LogDev} = file:open(LogFile, [write]),
    OldGL = group_leader(),
    true = group_leader(LogDev, self()),
    try
        %% The stop path uses this same bulk operation. Its result counts all
        %% current processes and ports, including untraced members, rather
        %% than only the associations removed from the session.
        Members = length(processes()) + length(erlang:ports()),
        Members = erlang:trace(all, false, [all]),
        {flags, []} = erlang:trace_info(self(), flags),
        {ok, ProfilerPid} = fprof:profile([start]),
        ok = fprof:trace([start, {tracer, ProfilerPid}, {procs, [self()]}]),
        _ = go(5),
        ok = fprof:trace([stop]),
        Dest = filename:join(Dir, "fprof_driver.analysis"),
        ok = fprof:analyse([{dest, Dest}, {cols, 80}]),
        {ok, Terms} = file:consult(Dest),
        Go = total_cnt(Terms, {?MODULE, go, 1}),
        Help = total_cnt(Terms, {?MODULE, helper, 1}),
        {go, Go, helper, Help}
    after
        group_leader(OldGL, self()),
        file:close(LogDev)
    end.

%% Each analysed function block is {Callers, {MFA, Cnt, Acc, Own}, Callees};
%% find ours and return its CNT (deterministic call count).
total_cnt(Terms, MFA) ->
    Rows = [ element(2, T)
             || T <- Terms,
                is_tuple(T), tuple_size(T) =:= 3,
                is_tuple(element(2, T)),
                tuple_size(element(2, T)) =:= 4,
                element(1, element(2, T)) =:= MFA ],
    case Rows of
        [{_, Cnt, _, _} | _] -> Cnt;
        [] -> 0
    end.

go(0) -> 0;
go(N) -> helper(N) + go(N - 1).

helper(X) -> X * 2.
