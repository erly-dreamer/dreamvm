%% gen_server_state_shape_v2.erl -- v2 of the gen-server-state-shape fixture.
%%
%% init/1 return spec changed (integer -> map); no code_change/3 provided.
%% Expected: GenServerStateShapeChange finding, Verdict::Unsafe.
-module(gen_server_state_shape_v1).

-behaviour(gen_server).

-export([start_link/0]).
-export([init/1, handle_call/3, handle_cast/2]).

-vsn(2).

start_link() ->
    gen_server:start_link(?MODULE, [], []).

-spec init(term()) -> {ok, map()}.
init(_Args) ->
    {ok, #{counter => 0, started_at => erlang:system_time()}}.

handle_call(_Req, _From, State) ->
    {reply, ok, State}.

handle_cast(_Msg, State) ->
    {noreply, State}.
