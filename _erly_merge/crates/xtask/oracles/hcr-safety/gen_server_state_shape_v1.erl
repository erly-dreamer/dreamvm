%% gen_server_state_shape_v1.erl -- v1 of the gen-server-state-shape fixture.
%%
%% A gen_server whose init/1 returns {ok, State} with an integer counter state.
%% v2 changes init/1 without providing code_change/3.
%% Expected v1->v2: GenServerStateShapeChange finding, Verdict::Unsafe.
-module(gen_server_state_shape_v1).

-behaviour(gen_server).

-export([start_link/0]).
-export([init/1, handle_call/3, handle_cast/2]).

-vsn(1).

start_link() ->
    gen_server:start_link(?MODULE, [], []).

-spec init(term()) -> {ok, integer()}.
init(_Args) ->
    {ok, 0}.

handle_call(_Req, _From, State) ->
    {reply, ok, State}.

handle_cast(_Msg, State) ->
    {noreply, State}.
