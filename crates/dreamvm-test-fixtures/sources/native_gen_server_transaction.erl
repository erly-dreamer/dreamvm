%% Complete request/reply boundary for scoped native term control.
%% gen_server callbacks and call/3 follow the pinned OTP stdlib implementation.
-module(native_gen_server_transaction).
-behaviour(gen_server).

-export([load_and_run/2, run/1, start_link/0]).
-export([init/1, handle_call/3, handle_cast/2, handle_info/2, terminate/2]).

load_and_run(Wrapper, Payload) ->
    {module, linked_rustler_probe} = code:load_binary(
        linked_rustler_probe, "linked_rustler_probe.beam", Wrapper),
    run(Payload).

run(Payload) ->
    Observer = self(),
    {ok, Server} = start_link(),
    Client = spawn(fun() ->
        Result = gen_server:call(Server, {transact, Observer, Payload}, infinity),
        Observer ! {transaction_result, self(), Result}
    end),
    receive {transaction_waiting, Server} -> ok end,
    wait_for_receive(Server, erlang:monotonic_time(millisecond) + 5000),
    Server ! {transaction_continue, Payload},
    receive
        {transaction_result, Client, {Server, 0, 1, Payload}} -> ok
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

handle_call({transact, Observer, Payload}, _From, Count) ->
    self() ! {transaction_probe, Payload},
    receive {transaction_probe, Payload} -> ok end,
    Observer ! {transaction_waiting, self()},
    receive {transaction_continue, Payload} -> ok end,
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
