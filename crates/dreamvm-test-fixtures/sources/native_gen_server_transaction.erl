%% Complete request/reply boundary for scoped native term control.
%% gen_server callbacks and call/3 follow the pinned OTP stdlib implementation.
-module(native_gen_server_transaction).
-behaviour(gen_server).

-export([load_and_run/2, load_and_run_traced/2, load_and_run_resource/2,
         load_and_run_killed/2, load_and_run_limited/2, load_and_run_reloaded/3,
         load_and_run_trace_takeover/2, load_and_run_reentry/2,
         owned_reentry/0, reentry_child/0, prepare_reentry/2,
         reentry_dictionary/0,
         run/1, start_link/0, repeat/2, load_and_repeat/3,
         load_and_repeat_reentry/3]).
-export([init/1, handle_call/3, handle_cast/2, handle_info/2, terminate/2]).

load_and_run(Wrapper, Payload) ->
    load_wrapper(Wrapper),
    run(Payload, normal).

load_and_run_traced(Wrapper, Payload) ->
    load_wrapper(Wrapper),
    run(Payload, traced).

load_and_run_reentry(Wrapper, Payload) ->
    load_wrapper(Wrapper),
    run(Payload, reentry).

load_and_run_trace_takeover(Wrapper, Payload) ->
    load_wrapper(Wrapper),
    run(Payload, trace_takeover).

load_and_run_reloaded(Wrapper, OwnBytes, Payload) ->
    load_wrapper(Wrapper),
    run(Payload, {reload, OwnBytes}).

load_and_run_resource(Wrapper, Payload) ->
    load_wrapper(Wrapper),
    Parent = self(),
    {Worker, Ref} = spawn_monitor(fun() ->
        Resource = linked_rustler_probe:new_watcher(Parent, 91),
        {0, 1, {Resource, Payload}} = run({Resource, Payload}, normal),
        {0, 0} = linked_rustler_probe:watcher_state(Resource),
        Parent ! {resource_transaction_complete, self()}
    end),
    receive {resource_transaction_complete, Worker} -> ok end,
    receive {'DOWN', Ref, process, Worker, normal} -> ok end,
    receive {linked_resource_closed, 91, 0, true} -> ok end,
    receive
        {linked_resource_closed, 91, _, _} -> error(duplicate_resource_close)
    after 0 -> ok
    end,
    {0, 1, Payload}.

load_and_run_killed(Wrapper, Payload) ->
    load_wrapper(Wrapper),
    run_killed(Payload, false).

load_and_run_limited(Wrapper, Payload) ->
    load_wrapper(Wrapper),
    run_killed(Payload, true).

run_killed(Payload, HeapLimit) ->
    OldTrap = process_flag(trap_exit, true),
    Observer = self(),
    {ok, Server} = gen_server:start_link(?MODULE, [], []),
    Request = {transact, Observer, Payload},
    {Client, Ref} = spawn_monitor(fun() ->
        Result = catch gen_server:call(Server, Request, infinity),
        Observer ! {transaction_cancelled, self(), Result}
    end),
    receive
        {transaction_waiting, Server} -> ok;
        {'EXIT', Server, EarlyReason} -> error({exited_before_receive, EarlyReason})
    end,
    wait_for_receive(Server, erlang:monotonic_time(millisecond) + 5000),
    case HeapLimit of
        false -> true = exit(Server, kill);
        true -> Server ! {transaction_continue, Payload,
            #{size => 4000, kill => true, error_logger => false,
              include_shared_binaries => true}}
    end,
    receive {'EXIT', Server, killed} -> ok end,
    receive
        {transaction_cancelled, Client,
            {'EXIT', {killed, {gen_server, call, [Server, Request, infinity]}}}} -> ok;
        {transaction_cancelled, Client, Unexpected} -> error({unexpected_call_exit, Unexpected})
    end,
    receive {'DOWN', Ref, process, Client, normal} -> ok end,
    true = process_flag(trap_exit, OldTrap),
    {killed, Payload}.

load_and_repeat(Wrapper, Payload, Count) ->
    load_wrapper(Wrapper),
    repeat(Payload, Count).

load_and_repeat_reentry(Wrapper, Payload, Count) ->
    load_wrapper(Wrapper),
    repeat_reentry(Payload, 0, Count).

repeat_reentry(_Payload, Count, Count) -> Count;
repeat_reentry(Payload, Previous, Count) ->
    %% Each original process keeps its child-once marker. Reuse the module,
    %% not a process whose reentry has already completed.
    {0, 1, Payload} = run(Payload, reentry),
    repeat_reentry(Payload, Previous + 1, Count).

repeat(Payload, Count) ->
    {ok, Server} = start_link(),
    repeat_on(Server, Payload, 0, Count),
    {messages, []} = process_info(Server, messages),
    ok = gen_server:stop(Server),
    Count.

repeat_on(_Server, _Payload, Count, Count) -> ok;
repeat_on(Server, Payload, Previous, Count) ->
    Observer = self(),
    Client = spawn(fun() ->
        Result = gen_server:call(Server, {transact, Observer, Payload}, infinity),
        Observer ! {transaction_result, self(), Result}
    end),
    receive {transaction_waiting, Server} -> ok end,
    wait_for_receive(Server, erlang:monotonic_time(millisecond) + 5000),
    Server ! {transaction_continue, Payload, 0},
    Next = Previous + 1,
    receive
        {transaction_result, Client, {Server, Previous, Next, Payload}} -> ok
    end,
    repeat_on(Server, Payload, Next, Count).

load_wrapper(Wrapper) ->
    {module, linked_rustler_probe} = code:load_binary(
        linked_rustler_probe, "linked_rustler_probe.beam", Wrapper).

run(Payload) ->
    run(Payload, normal).

run(Payload, Mode) ->
    Observer = self(),
    {ok, Server} = start_link(),
    case Mode of
        traced ->
            1 = erlang:trace_pattern(
                {?MODULE, handle_call, 3},
                [{'_', [], [{return_trace}]}],
                [local]),
            1 = erlang:trace(Server, true, [call, {tracer, Observer}]);
        _ -> ok
    end,
    Client = spawn(fun() ->
        Request = case Mode of reentry -> reenter; _ -> transact end,
        Result = gen_server:call(Server, {Request, Observer, Payload}, infinity),
        Observer ! {transaction_result, self(), Result}
    end),
    receive {transaction_waiting, Server} -> ok end,
    wait_for_receive(Server, erlang:monotonic_time(millisecond) + 5000),
    case Mode of
        trace_takeover ->
            1 = erlang:trace_pattern({linked_rustler_probe, increment, 1},
                [{'_', [], [{return_trace}]}], []),
            1 = erlang:trace(Server, true, [call, {tracer, Observer}]);
        {reload, OwnBytes} ->
            {module, ?MODULE} = code:load_binary(?MODULE,
                "native_gen_server_transaction.beam", OwnBytes);
        _ -> ok
    end,
    Server ! {transaction_continue, Payload, 0},
    receive
        {transaction_result, Client, {Server, 0, 1, Payload}} -> ok
    end,
    {messages, []} = process_info(Server, messages),
    case Mode of
        trace_takeover ->
            Ref = erlang:trace_delivered(Server),
            receive {trace_delivered, Server, Ref} -> ok end,
            receive
                {trace, Server, call, {linked_rustler_probe, increment, [0]}} -> ok
            end,
            receive
                {trace, Server, return_from, {linked_rustler_probe, increment, 1}, 1} -> ok
            end,
            1 = erlang:trace(Server, false, [all]),
            1 = erlang:trace_pattern({linked_rustler_probe, increment, 1}, false, []);
        traced ->
            Ref = erlang:trace_delivered(Server),
            receive {trace_delivered, Server, Ref} -> ok end,
            receive
                {trace, Server, call, {?MODULE, handle_call,
                    [{transact, Observer, Payload}, {Client, _}, 0]}} -> ok
            end,
            receive
                {trace, Server, return_from, {?MODULE, handle_call, 3},
                    {reply, {Server, 0, 1, Payload}, 1}} -> ok
            end,
            1 = erlang:trace(Server, false, [all]),
            1 = erlang:trace_pattern({?MODULE, handle_call, 3}, false, [local]);
        _ -> ok
    end,
    ok = gen_server:stop(Server),
    {0, 1, Payload}.

%% The notification is sent before the receive. Observe the real stopped
%% process before releasing it, so a queued message cannot bypass suspension.
wait_for_receive(Server, Deadline) ->
    case process_info(Server, status) of
        {status, waiting} -> ok;
        {status, _} ->
            case erlang:monotonic_time(millisecond) < Deadline of
                true -> erlang:yield(), wait_for_receive(Server, Deadline);
                false -> error(transaction_did_not_wait)
            end
    end.

start_link() ->
    gen_server:start_link(?MODULE, [], []).

init([]) ->
    put(native_transaction_count, 0),
    {ok, 0}.

handle_call({reenter, Observer, Payload}, _From, Count) ->
    {Original, Marker} = ?MODULE:prepare_reentry(Observer, Payload),
    {Original, Marker, Payload} = ?MODULE:owned_reentry(),
    Original = self(),
    {Marker, Previous} = ?MODULE:reentry_dictionary(),
    receive {reentry_unread, Marker} -> ok end,
    Next = linked_rustler_probe:increment(Count),
    {reply, {self(), Previous, Next, Payload}, Next};
handle_call({transact, Observer, Payload}, _From, Count) ->
    self() ! {transaction_probe, Payload},
    receive {transaction_probe, Payload} -> ok end,
    Observer ! {transaction_waiting, self()},
    receive {transaction_continue, Payload, HeapLimit} -> ok end,
    process_flag(max_heap_size, HeapLimit),
    true = erlang:garbage_collect(),
    Next = linked_rustler_probe:increment(Count),
    Previous = put(native_transaction_count, Next),
    {reply, {self(), Previous, Next, Payload}, Next}.

handle_cast(_Message, State) ->
    {noreply, State}.

handle_info(_Message, State) ->
    {noreply, State}.

terminate(_Reason, _State) ->
    ok.

%% Stock OTP uses this bytecode counterpart. The linked DREAM process callback
%% selects the same owned child through ProcessBifContext::apply.
owned_reentry() -> reentry_child().

reentry_child() ->
    {Observer, Payload, Marker, Original} = get(native_reentry_input),
    Original = self(),
    Observer ! {transaction_waiting, self()},
    receive {transaction_continue, Payload, 0} -> ok end,
    true = erlang:garbage_collect(),
    undefined = put(native_reentry_child, Marker),
    {self(), Marker, Payload}.

%% Keep reference-marker setup and dictionary inspection in ordinary helpers.
%% The generated callback uses its existing opaque CallExt boundary for them.
prepare_reentry(Observer, Payload) ->
    Original = self(),
    Marker = make_ref(),
    put(native_reentry_input, {Observer, Payload, Marker, Original}),
    self() ! {reentry_unread, Marker},
    {Original, Marker}.

reentry_dictionary() ->
    {get(native_reentry_child), get(native_transaction_count)}.
