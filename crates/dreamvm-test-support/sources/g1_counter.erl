%% Minimal gen_server callback module: a simple integer counter.
%%
%% Drives the gen_server contract and the ping_pong benchmark workload
%% (see ping_pong_bench.erl): gen_server starts, handles calls, and
%% terminates cleanly.
%%
%% OTP source citation:
%%   lib/stdlib/src/gen_server.erl
%%   Interface: init/1, handle_call/3, handle_cast/2, terminate/2.
%%
%% The callback module is intentionally minimal: no handle_info, no code_change.
%% The callbacks must match the shapes gen_server.erl expects:
%%   init([]) -> {ok, State}
%%   handle_call(Msg, From, State) -> {reply, Reply, NewState}
%%   handle_cast(Msg, State) -> {noreply, NewState}
%%   terminate(Reason, State) -> ok
-module(g1_counter).
-behaviour(gen_server).

-export([start_link/0, increment/1, get_count/1, stop/1]).
-export([init/1, handle_call/3, handle_cast/2, terminate/2]).

%% Public API

start_link() ->
    gen_server:start_link(?MODULE, [], []).

increment(Pid) ->
    gen_server:call(Pid, increment).

get_count(Pid) ->
    gen_server:call(Pid, get_count).

stop(Pid) ->
    gen_server:stop(Pid).

%% Callbacks

init([]) ->
    {ok, 0}.

handle_call(increment, _From, State) ->
    {reply, ok, State + 1};
handle_call(get_count, _From, State) ->
    {reply, State, State};
handle_call(_Request, _From, State) ->
    {reply, {error, unknown}, State}.

handle_cast(_Msg, State) ->
    {noreply, State}.

terminate(_Reason, _State) ->
    ok.
