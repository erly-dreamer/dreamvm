%% R5a placement fixture: a trivial gen_server worker under r5_dist_app_sup.
%%
%% Registers as `r5_dist_app_server`; it does no work beyond existing, which is
%% enough for the probe to confirm the application tree booted on the primary
%% node.
-module(r5_dist_app_server).
-behaviour(gen_server).
-export([start_link/0]).
-export([init/1, handle_call/3, handle_cast/2]).

start_link() ->
    gen_server:start_link({local, ?MODULE}, ?MODULE, [], []).

init([]) ->
    {ok, []}.

handle_call(_Req, _From, S) ->
    {reply, ok, S}.

handle_cast(_Msg, S) ->
    {noreply, S}.
