%% G1 acceptance fixture: gen_server that crashes deliberately.
%%
%% Used to verify:
%%   - Criteria 2: supervisor restarts a crashing child per declared strategy.
%%
%% On receiving the 'crash' call message, the server exits abnormally
%% with reason `deliberate_crash`. The supervisor under one_for_one
%% must restart it and the counter must reset to the init value.
%%
%% OTP source citation:
%%   ~/github/erlang/otp/lib/stdlib/src/gen_server.erl (init/1, handle_call/3)
%%   ~/github/erlang/otp/lib/stdlib/src/supervisor.erl (restart_child/2)
-module(g1_crasher).
-behaviour(gen_server).

-export([start_link/0, ping/1, crash/1]).
-export([init/1, handle_call/3, handle_cast/2, terminate/2]).

%% Public API

start_link() ->
    gen_server:start_link(?MODULE, [], []).

ping(Pid) ->
    gen_server:call(Pid, ping).

crash(Pid) ->
    gen_server:call(Pid, crash).

%% Callbacks

init([]) ->
    {ok, alive}.

handle_call(ping, _From, State) ->
    {reply, pong, State};
handle_call(crash, _From, State) ->
    %% Crash deliberately: exit with abnormal reason.
    %% gen_server will propagate this exit to the supervisor.
    exit(deliberate_crash),
    {reply, never_reached, State};
handle_call(_Request, _From, State) ->
    {reply, {error, unknown}, State}.

handle_cast(_Msg, State) ->
    {noreply, State}.

terminate(_Reason, _State) ->
    ok.
