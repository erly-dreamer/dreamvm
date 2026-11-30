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
%%   spawn_idle:run_chunked(Target, ChunkSize, ControlPath, HoldMs, Mode)
%%     The same protocol with Mode=floats (256 floats) or mixed (64 tuples
%%     holding floats, bignums, references and lists). Each worker constructs
%%     its own payload from its population ordinal, performs a full GC and
%%     answers a payload hash probe before its final waiting-status check.
%%     Mode=map_work runs Flat and HAMT updates and queries, then drops the
%%     maps, collects and parks with only a verified scalar digest.
%%
%% N >= 0; HoldMs >= 0.  N=0 provides the baseline (VM floor with no
%% idle workers).

-module(spawn_idle).
-export([run/1, run/2, run_chunked/4, run_chunked/5,
         idle_worker/1, idle_park/0, payload_worker/3]).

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

run_chunked(Target, ChunkSize, ControlPath, HoldMs, Mode)
  when Target >= 0, ChunkSize > 0, is_list(ControlPath), HoldMs >= 0,
       (Mode =:= floats orelse Mode =:= mixed orelse Mode =:= map_work) ->
    emit_progress(Target, 0),
    {ok, Control} = prim_file:open(ControlPath, [read, raw, binary]),
    emit_progress(Target, 0),
    Result = case Target of
        0 ->
            0 = read_authorization(Control, ChunkSize),
            emit_progress(Target, 0),
            hold(Target, HoldMs);
        _ ->
            payload_chunk_loop(Target, ChunkSize, 0, Control, HoldMs, Mode)
    end,
    ok = prim_file:close(Control),
    Result.

chunk_loop(Target, ChunkSize, Spawned, Control, HoldMs) ->
    Authorized = read_authorization(Control, ChunkSize),
    true = Authorized > 0,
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

payload_chunk_loop(Target, ChunkSize, Spawned, Control, HoldMs, Mode) ->
    Authorized = read_authorization(Control, ChunkSize),
    true = Authorized > 0,
    Remaining = Target - Spawned,
    ThisChunk = erlang:min(Authorized, Remaining),
    spawn_payload_ready(ThisChunk, Mode, Spawned + 1),
    Next = Spawned + ThisChunk,
    case Next of
        Target ->
            emit_progress(Target, Next),
            hold(Target, HoldMs);
        _ ->
            emit_progress(Target, Next),
            payload_chunk_loop(Target, ChunkSize, Next, Control, HoldMs, Mode)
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
%% so an immediate atom is unambiguous. The readiness acknowledgement carries
%% its own deadline with a distinct terminal reason, so a missing worker reply
%% is diagnosed before the parking-status phase begins. The status probe proves
%% the worker has reached its wait before it contributes to a progress marker.
%% Tail recursion keeps the coordinator's retained live state independent of
%% the population.
spawn_ready(0) ->
    ok;
spawn_ready(N) when N > 0 ->
    Pid = spawn(spawn_idle, idle_worker, [self()]),
    receive dreamvm_process_density_worker_ready -> ok
            after 2000 -> erlang:error(worker_ready_timeout) end,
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

%% Payloads are built inside each worker, never sent from a parent or loaded
%% as literals. The probe traverses the retained value after a receive, and
%% the worker keeps that same value across subsequent receives. OTP's
%% erlang:garbage_collect/0 requests a major collection before readiness.
spawn_payload_ready(0, _Mode, _Seed) ->
    ok;
spawn_payload_ready(N, Mode, Seed) when N > 0 ->
    Pid = spawn(spawn_idle, payload_worker, [self(), Mode, Seed]),
    receive dreamvm_process_density_worker_ready -> ok
            after 2000 -> erlang:error(worker_ready_timeout) end,
    ok = wait_until_waiting(Pid, 2000),
    Pid ! {probe, self()},
    case Mode of
        map_work ->
            ExpectedDigest = 4 * Seed + 484,
            receive
                {dreamvm_process_density_payload, Pid, 0, ExpectedDigest} -> ok;
                {dreamvm_process_density_payload, Pid, Length, Digest} ->
                    erlang:error({payload_probe_mismatch, Length, Digest})
            after 2000 -> erlang:error(payload_probe_timeout)
            end;
        _ ->
            %% Neither non-map payload pins an exact digest ahead of time:
            %% `float_payload/3` holds 256 boxed floats, while
            %% `mixed_payload/3` embeds fresh references, so payload contents
            %% vary per run. The reply pins the retained length and, via
            %% phash2/1 in the worker, proves the payload was fully
            %% traversed; element values are not compared here.
            ExpectedLength = case Mode of floats -> 256; mixed -> 64 end,
            receive
                {dreamvm_process_density_payload, Pid, ExpectedLength, Digest}
                  when is_integer(Digest), Digest >= 0 -> ok;
                {dreamvm_process_density_payload, Pid, Length, Digest} ->
                    erlang:error({payload_probe_mismatch, Length, Digest})
            after 2000 -> erlang:error(payload_probe_timeout)
            end
    end,
    ok = wait_until_waiting(Pid, 2000),
    spawn_payload_ready(N - 1, Mode, Seed + 1).

payload_worker(Parent, map_work, Seed) ->
    Digest = map_work(Seed),
    map_work_park_start(Parent, Digest);
payload_worker(Parent, Mode, Seed) ->
    Payload = case Mode of
        floats -> float_payload(256, Seed, []);
        mixed -> mixed_payload(64, Seed, [])
    end,
    true = erlang:garbage_collect(),
    Parent ! dreamvm_process_density_worker_ready,
    payload_park(Payload).

float_payload(0, _Seed, Acc) ->
    Acc;
float_payload(N, Seed, Acc) ->
    Value = (Seed * 257 + N) / 3,
    float_payload(N - 1, Seed, [Value | Acc]).

mixed_payload(0, _Seed, Acc) ->
    Acc;
mixed_payload(N, Seed, Acc) ->
    Value = {Seed + N, (Seed * 65 + N) / 3,
             (Seed bsl 64) + N, make_ref(), [Seed, N]},
    mixed_payload(N - 1, Seed, [Value | Acc]).

payload_park(Payload) ->
    receive
        {probe, From} ->
            From ! {dreamvm_process_density_payload, self(),
                    length(Payload), erlang:phash2(Payload)},
            true = erlang:garbage_collect(),
            payload_park(Payload)
    end.

%% Runtime tuple keys force the ordinary map operation path. Each shape
%% performs update, query and take before returning only a scalar.
map_work(Seed) ->
    map_work_shape(Seed, 3) + map_work_shape(Seed, 40).

map_work_shape(Seed, Size) ->
    Map = map_work_build(Seed, Size, #{}),
    Key = {Seed, 2},
    LastKey = {Seed, Size},
    UpdatedValue = Seed + 200,
    Updated = maps:put(Key, UpdatedValue, Map),
    {ok, UpdatedValue} = maps:find(Key, Updated),
    {ok, LastValue} = maps:find(LastKey, Updated),
    {UpdatedValue, Remaining} = maps:take(Key, Updated),
    error = maps:find(Key, Remaining),
    RemainingSize = map_size(Remaining),
    true = RemainingSize =:= Size - 1,
    true = LastValue =:= Seed + Size,
    UpdatedValue + LastValue + RemainingSize.

map_work_build(_Seed, 0, Map) ->
    Map;
map_work_build(Seed, N, Map) ->
    map_work_build(Seed, N - 1, maps:put({Seed, N}, Seed + N, Map)).

%% This call receives no map roots. Full collection happens before readiness
%% and again after the scalar probe, before the final waiting-status check.
map_work_park_start(Parent, Digest) ->
    true = erlang:garbage_collect(),
    Parent ! dreamvm_process_density_worker_ready,
    map_work_park(Digest).

map_work_park(Digest) ->
    receive
        {probe, From} ->
            From ! {dreamvm_process_density_payload, self(), 0, Digest},
            true = erlang:garbage_collect(),
            map_work_park(Digest)
    end.
