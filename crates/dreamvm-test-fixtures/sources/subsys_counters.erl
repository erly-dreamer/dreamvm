%% subsys_counters: N-scheduler counters:add contention storm for the rig.
%%
%% `Workers` processes each perform `PerWorker` counters:add/3 against the
%% SAME index of one write_concurrency counter array -- the LiveView-diff
%% shape section A flags (all ops SeqCst, no distinct write_concurrency
%% backend). At +S1 the adds serialise on one scheduler; at +S4 the four
%% schedulers genuinely contend on the atomic, which is the point of running
%% this row at both scheduler counts.
%%
%% Sum = Workers * PerWorker exactly, so the answer {Workers, PerWorker, Sum}
%% is a deterministic differential and a lost-update check in one.
-module(subsys_counters).
-export([run/2]).

run(Workers, PerWorker) ->
    Ref = counters:new(1, [write_concurrency]),
    Self = self(),
    _ = [spawn_link(fun() ->
                        add_loop(Ref, PerWorker),
                        Self ! {done, Ix}
                    end) || Ix <- lists:seq(1, Workers)],
    _ = [receive {done, _} -> ok end || _ <- lists:seq(1, Workers)],
    Sum = counters:get(Ref, 1),
    {Workers, PerWorker, Sum}.

add_loop(_Ref, 0) ->
    ok;
add_loop(Ref, K) ->
    counters:add(Ref, 1, 1),
    add_loop(Ref, K - 1).
