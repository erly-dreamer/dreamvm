%% eval-floor proxy: the BEAM-side equivalent of the interop `eval` primitive.
%%
%% Per iteration: spawn a fresh, monitored, ephemeral helper process that
%% applies a trivial MFA and exits carrying the outcome; the caller awaits the
%% monitored exit (DOWN) and the monitor auto-tears-down. This is the shape
%% HostOp::ApplyMfa uses (spawn transient process, run MFA, route its captured
%% exit outcome). Measures spawn + apply + monitored-reply + teardown per call.
-module(eval_hop_bench).
-export([run/1, helper/0, noop/0]).

run(N) when N >= 0 ->
    loop(N),
    N.

loop(0) -> ok;
loop(N) when N > 0 ->
    {Pid, Ref} = spawn_monitor(eval_hop_bench, helper, []),
    receive
        {'DOWN', Ref, process, Pid, _Result} -> ok
    end,
    loop(N - 1).

%% The transient helper: apply a trivial MFA, exit carrying the outcome.
helper() ->
    exit({ok, apply(eval_hop_bench, noop, [])}).

noop() -> ok.
