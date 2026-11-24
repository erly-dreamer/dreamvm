%% Stock OTP counterpart for the Rust-authored gen_event example.
-module(native_event_handler).
-behaviour(gen_event).
-export([run/0, init/1, handle_event/2, handle_call/2, handle_info/2,
         terminate/2, code_change/3]).

init(Count) when is_integer(Count), Count >= 0 -> {ok, Count}.
handle_event(increment, Count) -> {ok, Count + 1};
handle_event(_, _) -> error(badarg).
handle_call(inspect, Count) -> {ok, {self(), Count}, Count}.
handle_info(_, Count) -> {ok, Count}.
terminate(normal, Count) -> {self(), Count};
terminate({error, {'EXIT', {badarg, Stack}}}, 0) when is_list(Stack), Stack =/= [] ->
    put(native_event_error, badarg),
    {self(), 0}.
code_change(_, Count, _) -> {ok, Count}.

run() ->
    {ok, Manager} = gen_event:start(),
    ok = gen_event:add_handler(Manager, ?MODULE, 0),
    true = erlang:function_exported(?MODULE, terminate, 2),
    ok = gen_event:sync_notify(Manager, increment),
    {Manager, 1} = gen_event:call(Manager, ?MODULE, inspect),
    io:format("event state: same_pid=true count=1~n"),
    {Manager, 1} = gen_event:delete_handler(Manager, ?MODULE, normal),
    [] = gen_event:which_handlers(Manager),
    io:format("normal removal: true~n"),
    ok = gen_event:add_handler(Manager, ?MODULE, 0),
    ok = gen_event:sync_notify(Manager, fail),
    [] = gen_event:which_handlers(Manager),
    true = is_process_alive(Manager),
    {dictionary, Dictionary} = process_info(Manager, dictionary),
    {native_event_error, badarg} = lists:keyfind(native_event_error, 1, Dictionary),
    io:format("callback error: handler_removed=true manager_alive=true~n"),
    ok = gen_event:stop(Manager),
    ok.
