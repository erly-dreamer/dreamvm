%% Ordinary OTP gen_server is the counterpart for native service sys controls.
-module(native_sys_service).
-behaviour(application).
-behaviour(supervisor).
-behaviour(gen_server).
-export([start/2, stop/1, start_worker/0, target/0,
         roundtrip/1, run/0, held_callback/1,
         callback_boundary/1, stop_suspended/1, kill_suspended/1, prepare_close/1,
         run_boundary/0, run_stop/0, run_kill/0, run_close/0,
         timeout_restart/1, run_timeout/0,
         deferred_boundary/1, run_deferred/0,
         init/1, handle_call/3, handle_cast/2, handle_info/2]).

start(_, _) -> supervisor:start_link({local, native_sys_supervisor}, ?MODULE, supervisor).
stop(_) -> ok.
init(supervisor) ->
    {ok, {{one_for_one, 3, 10},
          [{policy, {?MODULE, start_worker, []}, permanent, 5000, worker, [?MODULE]}]}};
init([]) ->
    process_flag(trap_exit, true),
    {ok, 0}.
start_worker() ->
    Kind = application:get_env(native_sys_probe, kind, typed),
    try dreamvm:spawn_native(native_sys_factory, [Kind], native_sys_policy)
    catch error:undef -> gen_server:start_link({local, native_sys_policy}, ?MODULE, [], [])
    end.
target() -> whereis(native_sys_policy).
handle_call({inspect}, _, State) -> {reply, {self(), State}, State};
handle_call({push_call}, _, State) ->
    Next = State * 10 + 1,
    {reply, {self(), Next}, Next};
handle_call({hold, Observer}, _, State) ->
    ok = held_callback(Observer),
    {reply, {self(), State}, State};
handle_call({arm_timeout}, _, State) -> {reply, armed, State, 100};
handle_call({defer}, From, State) ->
    undefined = put(deferred_reply, From),
    {noreply, State};
handle_call({release_deferred}, _, State) ->
    gen_server:reply(erase(deferred_reply), {self(), State}),
    {reply, {self(), State}, State}.
handle_cast(cast, State) -> {noreply, State * 10 + 2}.
handle_info(info, State) -> {noreply, State * 10 + 3};
handle_info(timeout, State) ->
    native_sys_timer ! {timer_fired, self()},
    {noreply, State * 10 + 4}.

held_callback(Observer) ->
    Observer ! {callback_entered, self()},
    receive callback_release -> ok end.

run() -> run_case(roundtrip).
run_boundary() -> run_case(callback_boundary).
run_stop() -> run_case(stop_suspended).
run_kill() -> run_case(kill_suspended).
run_close() -> run_case(prepare_close).
run_timeout() -> run_case(timeout_restart).
run_deferred() -> run_case(deferred_boundary).
run_case(Function) ->
    {ok, _} = application:ensure_all_started(native_sys_probe),
    Pid = target(),
    Result = ?MODULE:Function(Pid),
    case Function of stop_suspended -> ok; _ -> ok = application:stop(native_sys_probe) end,
    Result.

roundtrip(Pid) ->
    {Pid, 0} = gen_server:call(Pid, {inspect}),
    ok = sys:suspend(Pid, 2000),
    ok = sys:suspend(Pid, 2000),
    Request = gen_server:send_request(Pid, {push_call}),
    ok = gen_server:cast(Pid, cast),
    Pid ! info,
    {messages, Original = [{'$gen_call', _, {push_call}}, {'$gen_cast', cast}, info]} =
        process_info(Pid, messages),
    0 = sys:get_state(Pid, 2000),
    ok = status(Pid, suspended),
    %% System replies must not withdraw or relocate any ordinary message.
    {messages, Original} = process_info(Pid, messages),
    ok = sys:resume(Pid, 2000),
    {reply, {Pid, 1}} = gen_server:wait_response(Request, 2000),
    {Pid, 123} = gen_server:call(Pid, {inspect}),
    ok = status(Pid, running),
    ok = sys:resume(Pid, 2000),
    {message_queue_len, 0} = process_info(Pid, message_queue_len),
    {true, true, true}.

callback_boundary(Pid) ->
    Controller = self(),
    true = register(native_sys_controller, Controller),
    {Caller, CallMonitor} = spawn_monitor(fun() ->
        Controller ! {held_reply, self(), gen_server:call(Pid, {hold, native_sys_controller})}
    end),
    receive {callback_entered, Pid} -> ok
    after 2000 -> error(callback_never_entered) end,
    {Suspender, SuspendMonitor} = spawn_monitor(fun() ->
        Controller ! {suspend_ack, self(), sys:suspend(Pid, 2000)}
    end),
    ok = await_queued_suspend(Pid, Suspender, erlang:monotonic_time(millisecond) + 2000),
    receive {suspend_ack, Suspender, _} -> error(acknowledged_inside_callback)
    after 0 -> ok end,
    Pid ! callback_release,
    receive {held_reply, Caller, {Pid, 0}} -> ok
    after 2000 -> error(original_call_reply_lost) end,
    receive {suspend_ack, Suspender, ok} -> ok
    after 2000 -> error(suspend_not_acknowledged_at_callback_boundary) end,
    receive {'DOWN', CallMonitor, process, Caller, normal} -> ok
    after 2000 -> error(call_owner_not_retired) end,
    receive {'DOWN', SuspendMonitor, process, Suspender, normal} -> ok
    after 2000 -> error(suspend_owner_not_retired) end,
    ok = status(Pid, suspended),
    ok = sys:resume(Pid, 2000),
    {Pid, 0} = gen_server:call(Pid, {inspect}),
    true = unregister(native_sys_controller),
    {true, true, true}.

await_queued_suspend(Pid, Suspender, Deadline) ->
    {messages, Messages} = process_info(Pid, messages),
    case [ok || {system, _, suspend} <- Messages] of
        [_] -> ok;
        [] ->
            true = erlang:monotonic_time(millisecond) < Deadline,
            receive {suspend_ack, Suspender, _} -> error(acknowledged_inside_callback)
            after 1 -> await_queued_suspend(Pid, Suspender, Deadline) end
    end.

prepare_close(Pid) ->
    ok = sys:suspend(Pid, 2000),
    Pid ! info,
    {messages, [info]} = process_info(Pid, messages),
    {true, true, true}.

stop_suspended(Pid) ->
    Monitor = monitor(process, Pid),
    {trap_exit, true} = process_info(Pid, trap_exit),
    {true, true, true} = prepare_close(Pid),
    true = exit(Pid, unrelated_exit),
    {messages, [info, {'EXIT', Controller, unrelated_exit}]} =
        process_info(Pid, messages),
    Controller = self(),
    ok = application:stop(native_sys_probe),
    receive {'DOWN', Monitor, process, Pid, shutdown} -> ok
    after 2000 -> error(parent_shutdown_not_delivered) end,
    false = is_process_alive(Pid),
    undefined = whereis(native_sys_supervisor),
    {true, true, true}.

kill_suspended(Pid) ->
    Monitor = monitor(process, Pid),
    {true, true, true} = prepare_close(Pid),
    true = exit(Pid, kill),
    receive {'DOWN', Monitor, process, Pid, killed} -> ok
    after 2000 -> error(kill_not_delivered) end,
    New = await_replacement(Pid, erlang:monotonic_time(millisecond) + 2000),
    {New, 0} = gen_server:call(New, {inspect}),
    {true, true, true}.

await_replacement(Old, Deadline) ->
    case target() of
        New when is_pid(New), New =/= Old -> New;
        _ ->
            true = erlang:monotonic_time(millisecond) < Deadline,
            receive after 1 -> await_replacement(Old, Deadline) end
    end.

timeout_restart(Pid) ->
    true = register(native_sys_timer, self()),
    Arm = gen_server:send_request(Pid, {arm_timeout}),
    %% Both requests come from this sender; suspend is already queued when the
    %% ordinary callback arms its relative receive timeout.
    ok = sys:suspend(Pid, 2000),
    {reply, armed} = gen_server:wait_response(Arm, 2000),
    receive {timer_fired, Pid} -> error(timeout_while_suspended)
    after 150 -> ok end,
    0 = sys:get_state(Pid, 2000),
    Started = erlang:monotonic_time(millisecond),
    ok = sys:resume(Pid, 2000),
    receive {timer_fired, Pid} -> ok
    after 2000 -> error(timeout_not_restarted) end,
    true = erlang:monotonic_time(millisecond) - Started >= 100,
    {Pid, 4} = gen_server:call(Pid, {inspect}),
    true = unregister(native_sys_timer),
    {true, true, true}.

deferred_boundary(Pid) ->
    Deferred = gen_server:send_request(Pid, {defer}),
    ok = sys:suspend(Pid, 2000),
    timeout = gen_server:wait_response(Deferred, 0),
    ok = status(Pid, suspended),
    ok = sys:resume(Pid, 2000),
    {Pid, 0} = gen_server:call(Pid, {release_deferred}),
    {reply, {Pid, 0}} = gen_server:wait_response(Deferred, 2000),
    {true, true, true}.

status(Pid, Expected) ->
    Parent = whereis(native_sys_supervisor),
    true = is_pid(Parent),
    {dictionary, Dictionary = [_ | _]} = process_info(Pid, dictionary),
    {status, Pid, {module, Module}, [Dictionary, Expected, Parent, Debug, Formatted]} =
        sys:get_status(Pid, 2000),
    State = sys:get_state(Pid, 2000),
    case Module of
        gen_server ->
            [State] = [Value || {data, Data} <- Formatted, {"State", Value} <- Data];
        dreamvm_native_service ->
            case application:get_env(native_sys_probe, kind, typed) of
                typed -> State = Formatted;
                raw -> '$opaque' = Formatted
            end
    end,
    [] = Debug,
    ok.
