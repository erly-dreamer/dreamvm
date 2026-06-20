%% G7 driver: verify child shutdown semantics against OTP 29.0.1.
%%
%% Two assertions, each driven by a real supervisor + the shared
%% g7_order_worker (which reports its id from terminate/2):
%%
%%   1. Graceful shutdown (shutdown => Timeout): on supervisor shutdown,
%%      children terminate in REVERSE start order and each runs
%%      terminate/2. With children a, b, c the reports arrive [c, b, a].
%%
%%   2. brutal_kill (shutdown => brutal_kill): the supervisor kills each
%%      child with an untrappable exit(Pid, kill); terminate/2 does NOT
%%      run, so NO reports arrive.
%%
%% The driver registers itself as g7_collector, starts a supervisor,
%% terminates it via exit(Sup, shutdown), and collects the termination
%% reports. It links to nothing it cannot trap; it traps exits so the
%% exit(Sup, shutdown) it issues does not take the driver down with it.
%%
%% OTP 29.0.1 oracle (verified live, erl -eval):
%%   graceful order -> [c, b, a]; brutal_kill -> no reports.
%%
%% Returns `pass` only if both match; otherwise crashes with a tagged
%% error.
%%
%% OTP citations:
%%   lib/stdlib/src/supervisor.erl terminate_children/3, shutdown/3
-module(g7_shutdown_order_driver).
-export([run/0]).

run() ->
    process_flag(trap_exit, true),
    register(g7_collector, self()),

    %% Part 1: graceful shutdown -> reverse-order terminate/2 reports.
    {ok, Sup1} = g7_order_sup:start_link(),
    exit(Sup1, shutdown),
    [c, b, a] = collect(3, []),

    %% Part 2: brutal_kill -> terminate/2 does not run, no reports.
    {ok, Sup2} = g7_brutal_sup:start_link(),
    exit(Sup2, shutdown),
    no_reports = expect_silence(),
    pass.

%% Collect N {terminated, Id} reports in arrival order.
collect(0, Acc) ->
    lists:reverse(Acc);
collect(N, Acc) ->
    receive
        {terminated, Id} -> collect(N - 1, [Id | Acc])
    after 5000 ->
        error({shutdown_order_timeout, lists:reverse(Acc)})
    end.

%% Assert no {terminated, _} report arrives within a short window.
expect_silence() ->
    receive
        {terminated, Id} -> error({brutal_kill_ran_terminate, Id})
    after 300 ->
        no_reports
    end.
