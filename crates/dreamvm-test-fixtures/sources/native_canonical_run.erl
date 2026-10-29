%% Keep a locally constructed heap value in the callback frame while a linked
%% child operates on scalar input. The request and server state do not hold it.
-module(native_canonical_run).
-behaviour(gen_server).
-export([run/2, child/1]).
-export([init/1, handle_call/3, handle_cast/2, handle_info/2, terminate/2]).

run(Seed, Steps) ->
    {ok, Server} = gen_server:start_link(?MODULE, [], []),
    Result = gen_server:call(Server, {run, Seed, Steps}, infinity),
    ok = gen_server:stop(Server),
    {{First, [Second, Third]}, Steps} = Result,
    First = Seed + 1,
    Second = Seed + 2,
    Third = Seed + 3,
    Result.

%% Prime the server heap before the callback creates its fresh Young value.
init([]) ->
    true = erts_internal:garbage_collect(major),
    {ok, idle}.

handle_call({run, Seed, Steps}, _From, idle) ->
    Held = {Seed + 1, [Seed + 2, Seed + 3]},
    Child = ?MODULE:child(Steps),
    {reply, {Held, Child}, idle}.

%% The locally allocated tuple and list exercise fitting heap work; the
%% recursive descent can also cross a real scheduler slot for larger Steps.
child(N) when is_integer(N), N >= 0 ->
    child_loop({N, [N - 1]}, 0).

child_loop({0, _}, Acc) -> Acc;
child_loop({N, [Next]}, Acc) ->
    child_loop({Next, [Next - 1]}, Acc + N - Next).

handle_cast(_Message, State) -> {noreply, State}.
handle_info(_Message, State) -> {noreply, State}.
terminate(_Reason, _State) -> ok.
