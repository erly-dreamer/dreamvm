%% process_info_taskless: cross-process `process_info/2` over a TASK-LESS
%% target (observability O4 / runtime_tools + observer backend sweep).
%%
%% Real introspection tools -- `etop`, `observer_backend:procs_info`,
%% `observer_backend:get_port_list`, `recon` -- iterate `erlang:processes()`
%% and call `process_info(P, Keys)` on EVERY process, including system
%% processes that have no user-visible BEAM body. DREAM seeds an
%% `application_controller` placeholder process (the `<0.1.0>` ghost) that is
%% alive + runnable but has NO interpreter `Task`: it never runs a dispatch
%% slot, so it can never serve a parked `pending_introspect` snapshot request.
%%
%% Before the fix, `process_info(Placeholder, current_function)` (a layer-7
%% snapshot key) parked a request onto the placeholder and TRAPPED the caller
%% forever -- a hard hang that froze `etop:start/0` and any tool sweeping the
%% process list. The reaper only delivered `check_process_code` fallbacks; the
%% `process_info` snapshot keys were left parked-and-inert on a process that
%% never serves them.
%%
%% This fixture reproduces that sweep: it folds `process_info(P, current_function)`
%% and the LIST form `process_info(P, [current_function, current_location,
%% current_stacktrace, dictionary, status])` over the WHOLE process list (which
%% includes the task-less placeholder). If any call hangs, the harness wedges
%% (the failing-first signal). With the reaper serving the snapshot keys with
%% the OTP frame-less fallback, every call returns and `run/0` answers
%% `{ok, NProcs, NCurrentFunction, NList}`.
%%
%% OTP 29.0.1 reference: a task-less process does not exist in C BEAM (every
%% process runs real code), so there is no byte-oracle for the placeholder's
%% value. The OTP-faithful contract this pins is the ABSENCE OF A HANG plus the
%% well-formed `{Key, Value}` shape for every process -- the frame-less fallback
%% (`{current_function, undefined}`, `{current_stacktrace, []}`, ...) DREAM's
%% own layer-6 cross-process BIF already returns for a non-frame-bearing target.
%% No stdlib (`lists`) dependency: the bare scheduler test harness does not
%% autoload `lists`, so the fold + length are hand-rolled (matching the
%% self-contained `process_info_cross_*` sibling fixtures).
-module(process_info_taskless).
-export([run/0, worker/1]).

worker(Parent) ->
    Parent ! {ready, self()},
    receive
        stop -> done
    end.

run() ->
    Parent = self(),
    B = spawn(?MODULE, worker, [Parent]),
    receive
        {ready, B} -> ok
    end,
    Procs = erlang:processes(),
    NProcs = count(Procs, 0),
    %% Single-key snapshot form over every process (includes the task-less
    %% placeholder). Each must return a well-formed `{current_function, _}`.
    NCf = fold_cf(Procs, 0),
    %% List form over every process: the shape `etop`/`procs_info` actually use.
    Keys = [current_function, current_location, current_stacktrace,
            dictionary, status],
    NList = fold_list(Procs, Keys, 0),
    B ! stop,
    {ok, NProcs, NCf, NList}.

count([], Acc) -> Acc;
count([_ | T], Acc) -> count(T, Acc + 1).

fold_cf([], Acc) ->
    Acc;
fold_cf([P | T], Acc) ->
    case process_info(P, current_function) of
        {current_function, _} -> fold_cf(T, Acc + 1);
        undefined -> fold_cf(T, Acc + 1);  %% raced-dead between processes/0 and here
        _ -> fold_cf(T, Acc)
    end.

fold_list([], _Keys, Acc) ->
    Acc;
fold_list([P | T], Keys, Acc) ->
    case process_info(P, Keys) of
        L when is_list(L) -> fold_list(T, Keys, Acc + 1);
        undefined -> fold_list(T, Keys, Acc + 1);
        _ -> fold_list(T, Keys, Acc)
    end.
