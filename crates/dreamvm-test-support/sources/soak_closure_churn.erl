%% soak_closure_churn.erl -- closure-env (Boxed::Fun) churn soak.
%%
%% PURPOSE
%%   Stress the boxed-Fun reference-counting path under sustained churn: build
%%   many closures that CAPTURE ENVIRONMENT, store them in cons cells (lists),
%%   pass them across spawn boundaries, invoke them, and discard them.  This is
%%   the exact term shape implicated in GAP-9 (a `Boxed::Fun` env Vec freed
%%   while a live cons cell still references it -> Arc UAF).  If an interp/BIF
%%   operation over-releases a boxed Fun, sustained closure churn maximises the
%%   chance of hitting the reused-memory window an abort needs.
%%
%%   Correctness invariant: each captured closure, when invoked, returns its
%%   captured value plus its argument; the run accumulates a deterministic
%%   checksum over all invocations.  A wrong checksum = corrupted env across
%%   the churn; an abort = the GAP-9 class UAF reproduced under pure churn.
%%
%% API (via `dream run`):
%%   soak_closure_churn:run(Rounds, FunsPerRound) -> {ok, Checksum}
-module(soak_closure_churn).
-export([run/2, worker/2]).

run(Rounds, FunsPerRound) when Rounds > 0, FunsPerRound > 0 ->
    Checksum = churn(Rounds, FunsPerRound, 0),
    {ok, Checksum}.

churn(0, _FunsPerRound, Acc) ->
    Acc;
churn(R, FunsPerRound, Acc) when R > 0 ->
    %% Build a list of env-capturing closures (each captures R and its index).
    Funs = build_funs(FunsPerRound, R, []),
    %% Invoke each closure locally and sum the results (env read on this proc).
    LocalSum = invoke_all(Funs, 0),
    %% Hand the SAME closure list to a freshly spawned monitored worker, which
    %% invokes them on a DIFFERENT process (env crosses the spawn boundary into
    %% the child's heap -- the cross-process boxed-Fun sharing GAP-9 implicates)
    %% and reports its own sum back.  We wait for both the reply and the DOWN.
    Self = self(),
    {Pid, Ref} = spawn_monitor(fun() -> worker(Self, Funs) end),
    RemoteSum = receive
                    {sum, Pid, S} ->
                        receive
                            {'DOWN', Ref, process, Pid, normal} -> S;
                            {'DOWN', Ref, process, Pid, Reason} ->
                                error({worker_abnormal_exit, Reason})
                        end;
                    {'DOWN', Ref, process, Pid, Reason} ->
                        error({worker_down_before_sum, Reason})
                end,
    %% Discard Funs (out of scope next recursion); carry only the scalar sum.
    churn(R - 1, FunsPerRound, Acc + LocalSum + RemoteSum).

%% Build N closures, each capturing the round number R and its own index I.
build_funs(0, _R, Acc) ->
    Acc;
build_funs(N, R, Acc) when N > 0 ->
    Captured = R * 100 + N,
    F = fun(X) -> Captured + X end,
    build_funs(N - 1, R, [F | Acc]).

invoke_all([], Acc) ->
    Acc;
invoke_all([F | Rest], Acc) ->
    invoke_all(Rest, Acc + F(7)).

%% Worker process: invoke every closure (reading captured env on a different
%% process heap) and report the sum to the parent.
worker(Parent, Funs) ->
    Sum = invoke_all(Funs, 0),
    Parent ! {sum, self(), Sum}.
