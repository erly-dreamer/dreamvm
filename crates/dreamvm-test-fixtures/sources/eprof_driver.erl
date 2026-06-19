-module(eprof_driver).
-export([run/0, go/1, helper/1]).

%% Self-contained eprof differential driver.
%% Uses the REAL OTP eprof module: start_profiling installs the
%% `[call_time]` breakpoint on the {'_','_','_'} pattern (eprof's substrate),
%% runs the workload, then we read each function's per-pid CALL COUNT back via
%% the same `erlang:trace_info(MFA, call_time)` eprof:collect_bpdf uses.
%%
%% The reads happen while profiling is still live (before stop_profiling,
%% which clears the accumulators). Returns the deterministic per-pid counts;
%% time is volatile and intentionally dropped.
run() ->
    eprof:start(),
    profiling = eprof:start_profiling([self()]),
    _ = go(20),
    GoCT = erlang:trace_info({?MODULE, go, 1}, call_time),
    HelpCT = erlang:trace_info({?MODULE, helper, 1}, call_time),
    eprof:stop_profiling(),
    eprof:stop(),
    Counts = fun({call_time, Data}) when is_list(Data) ->
                     [ N || {_Pid, N, _S, _Us} <- Data ];
                (_) -> []
             end,
    {go, lists:sum(Counts(GoCT)), helper, lists:sum(Counts(HelpCT))}.

go(0) -> 0;
go(N) -> helper(N) + go(N - 1).

helper(X) -> X * 2.
