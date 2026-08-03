%% spawn_idle - idle-process memory-footprint fixture.
%%
%% PURPOSE
%%   Spawns N processes each blocked in `receive after infinity -> ok end`
%%   (truly idle: holding only a register file + minimal heap floor, no
%%   mailbox contents, no pending timers). Each worker sends one immediate atom
%%   acknowledgement. The coordinator then proves that exact worker reports
%%   `{status,waiting}` before spawning the next worker. No worker retains an
%%   owning readiness tuple or coordinator pid after it parks.
%%
%%   `run_chunked/4` is the bounded measurement entry. It emits
%%   `{dreamvm_process_density_ready,Target,Spawned,ProcessCount,Schedulers,
%%   SchedulersOnline}` before and after opening the control FIFO, and after
%%   every authorized chunk. It then blocks on a fixed-width FIFO read before
%%   creating more workers. The second zero-worker marker gives the harness a
%%   baseline that already includes the fixed control resource.
%%
%%   BEAM compatibility: `receive after infinity` is the canonical deep-park
%%   primitive.  The `receive after HOLD_MS` on the coordinator is a finite
%%   wait (no message arrives so the timeout fires).
%%
%% USAGE (via `dream run` or `erl -noshell -eval`):
%%
%%   spawn_idle:run(N, HoldMs)
%%     Spawn N idle workers, announce readiness, hold for HoldMs ms, return N.
%%
%%   spawn_idle:run(N)
%%     Convenience: run(N, 3000).
%%
%%   spawn_idle:run_chunked(Target, ChunkSize, ControlPath, HoldMs)
%%     Emit bounded progress and read one 12-digit authorization count from the
%%     named FIFO before each chunk. ControlPath is a charlist.
%%
%% N >= 0; HoldMs >= 0.  N=0 provides the baseline (VM floor with no
%% idle workers).

-module(spawn_idle).
-export([run/1, run/2, run_chunked/4, idle_worker/1, idle_park/0]).

run(N) ->
    run(N, 3000).

run(N, HoldMs) when N >= 0, HoldMs >= 0 ->
    spawn_ready(N),
    ProcessCount = erlang:system_info(process_count),
    io:format("~p~n", [{dreamvm_process_density_ready, N, ProcessCount}]),
    receive after HoldMs -> ok end,
    N.

run_chunked(Target, ChunkSize, ControlPath, HoldMs)
  when Target >= 0, ChunkSize > 0, is_list(ControlPath), HoldMs >= 0 ->
    emit_progress(Target, 0),
    {ok, Control} = prim_file:open(ControlPath, [read, raw, binary]),
    emit_progress(Target, 0),
    Result = case Target of
        0 ->
            0 = read_authorization(Control, ChunkSize),
            emit_progress(Target, 0),
            hold(Target, HoldMs);
        _ ->
            chunk_loop(Target, ChunkSize, 0, Control, HoldMs)
    end,
    ok = prim_file:close(Control),
    Result.

chunk_loop(Target, ChunkSize, Spawned, Control, HoldMs) ->
    Authorized = read_authorization(Control, ChunkSize),
    Remaining = Target - Spawned,
    ThisChunk = erlang:min(Authorized, Remaining),
    spawn_ready(ThisChunk),
    Next = Spawned + ThisChunk,
    case Next of
        Target ->
            emit_progress(Target, Next),
            hold(Target, HoldMs);
        _ ->
            emit_progress(Target, Next),
            chunk_loop(Target, ChunkSize, Next, Control, HoldMs)
    end.

read_authorization(Control, ChunkSize) ->
    {ok, Encoded} = prim_file:read(Control, 12),
    Count = binary_to_integer(Encoded),
    true = Count >= 0 andalso Count =< ChunkSize,
    Count.

emit_progress(Target, Spawned) ->
    ProcessCount = erlang:system_info(process_count),
    Schedulers = erlang:system_info(schedulers),
    SchedulersOnline = erlang:system_info(schedulers_online),
    io:format("~p~n",
              [{dreamvm_process_density_ready, Target, Spawned, ProcessCount,
                Schedulers, SchedulersOnline}]).

hold(Target, HoldMs) ->
    receive after HoldMs -> ok end,
    Target.

%% Spawn workers sequentially. There is only one outstanding acknowledgement,
%% so an immediate atom is unambiguous. The status probe proves the worker has
%% reached its wait before it contributes to a progress marker. Tail recursion
%% keeps the coordinator's retained live state independent of the population.
spawn_ready(0) ->
    ok;
spawn_ready(N) when N > 0 ->
    Pid = spawn(spawn_idle, idle_worker, [self()]),
    receive dreamvm_process_density_worker_ready -> ok end,
    ok = wait_until_waiting(Pid, 2000),
    spawn_ready(N - 1).

wait_until_waiting(_Pid, 0) ->
    erlang:error(worker_did_not_park);
wait_until_waiting(Pid, Attempts) ->
    case erlang:process_info(Pid, status) of
        {status, waiting} -> ok;
        _ -> wait_until_waiting(Pid, Attempts - 1)
    end.

%% Worker body: block indefinitely with no pending message.
%% This is the canonical deep-park form.  The process holds:
%%   - one stack frame (the receive instruction)
%%   - an empty mailbox
%%   - a minimal heap (no live data beyond the frame itself)
%%   - a full register file at whatever the VM's floor is
idle_worker(Parent) ->
    Parent ! dreamvm_process_density_worker_ready,
    idle_park().

idle_park() ->
    receive after infinity -> ok end.
