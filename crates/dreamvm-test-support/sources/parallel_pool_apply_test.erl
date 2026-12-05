%% Regression fixture for the `rebar_parallel:pool` worker shape.
%%
%% `rebar_compiler_dag:populate_sources/5` builds a pool with
%% `rebar_parallel:pool(fun erlang:apply/2, [], ...)`: WorkF is the
%% external fun `fun erlang:apply/2`, WArgs is `[]`. Each task is a
%% 0-arity closure capturing an app-dir STRING. A worker process holds
%% WorkF + WArgs in its (spawned-closure) environment and runs
%% `F(Task, Args)` = `erlang:apply(Task, [])`, which must invoke the
%% closure and return its body. On DREAM this raised
%% `{badfun, "<appdir>"}` -- the captured string leaked into the fun
%% slot of the apply.
%%
%% Exports mirror the real shape at several fidelities:
%%   run/0        -- the full coordinator/worker pool shape (WorkF held
%%                   in the worker's env, applied to a closure delivered
%%                   over a message). Runtime apply witness: the task
%%                   closure arrives in a message, so the compiler cannot
%%                   fold the apply.
%%   run_catch/0  -- run/0 but the worker catches + reports class/reason;
%%                   the other runtime apply witness.
%%   apply2/0     -- folded result control (its spawned body sends a
%%                   compile-time literal; see the comment at apply2/0).
%%   direct/0     -- folded result control with the call spelled out as
%%                   erlang:apply/2; compiles to the same literal send.
-module(parallel_pool_apply_test).
-export([run/0, run_catch/0, apply2/0, direct/0]).

run() ->
    AppDir = "/tmp/cmp-dream2",
    Parent = self(),
    WorkF = fun erlang:apply/2,
    WArgs = [],
    Worker = spawn(fun() -> worker(Parent, WorkF, WArgs) end),
    Task = fun() -> {new, prepop(AppDir)} end,
    Worker ! {task, Task},
    receive {result, R} -> R after 5000 -> timeout end.

worker(Parent, F, Args) ->
    receive
        {task, Task} ->
            Parent ! {result, F(Task, Args)}
    end.

prepop(AppDir) ->
    {deps, AppDir, [a, b]}.

run_catch() ->
    AppDir = "/tmp/cmp-dream2",
    Parent = self(),
    WorkF = fun erlang:apply/2,
    WArgs = [],
    Worker = spawn(fun() -> worker_catch(Parent, WorkF, WArgs) end),
    Task = fun() -> {new, prepop(AppDir)} end,
    Worker ! {task, Task},
    receive {result, R} -> R after 5000 -> timeout end.

worker_catch(Parent, F, Args) ->
    receive
        {task, Task} ->
            R = try F(Task, Args) of
                    V -> {ok, V}
                catch
                    C:Rsn -> {caught, C, Rsn}
                end,
            Parent ! {result, R}
    end.

%% Folded result control: pinned OTP 29.1.2 compiles this spawned body to a
%% send of the literal {res,{ok,"/tmp/cmp-dream2"}}, so it checks the result
%% shape only, with no runtime apply. The runtime apply witnesses are
%% run/0 and run_catch/0, where the task closure arrives in a message.
apply2() ->
    AppDir = "/tmp/cmp-dream2",
    Parent = self(),
    F = fun erlang:apply/2,
    spawn(fun() ->
        Task = fun() -> {ok, AppDir} end,
        Parent ! {res, F(Task, [])}
    end),
    receive {res, R} -> R after 5000 -> timeout end.

%% Control: the same result through an explicit erlang:apply/2 call, which
%% the compiler folds to the identical literal send as apply2/0.
direct() ->
    AppDir = "/tmp/cmp-dream2",
    Parent = self(),
    spawn(fun() ->
        Task = fun() -> {ok, AppDir} end,
        Parent ! {res, erlang:apply(Task, [])}
    end),
    receive {res, R} -> R after 5000 -> timeout end.
