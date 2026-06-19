%% G6 acceptance fixture: a gen_server that crashes ITSELF autonomously,
%% immediately after init, on every (re)start.
%%
%% `init/1` returns `{ok, State, {continue, crash}}`; `handle_continue/2` then
%% raises `error(deliberate)`. gen_server propagates the crash through
%% proc_lib's crash-report builder (`proc_lib:my_info_1/3`), which
%% self-introspects -- `process_info(self(), [registered_name, dictionary,
%% ...])` and `process_info(self(), messages)` -- WHILE the dying child runs
%% its own termination code. This is the path g4 (external `exit(Pid, kill)`)
%% never exercises.
%%
%% Crashing autonomously (rather than on an external cast/call) removes all
%% trigger-timing coupling from the driver: the supervisor restarts the child,
%% the fresh child re-crashes on its own, and the restart count climbs to the
%% intensity limit without the driver having to land a message on a specific
%% incarnation.
%%
%% OTP citation:
%%   lib/stdlib/src/gen_server.erl handle_continue/2 + the crash -> proc_lib
%%   crash report (my_info_1/3).
-module(g6_self_crasher).
-behaviour(gen_server).

-export([start_link/0]).
-export([init/1, handle_call/3, handle_cast/2, handle_continue/2, terminate/2]).

start_link() ->
    gen_server:start_link(?MODULE, [], []).

init([]) ->
    %% Seed a dictionary entry + a mailbox message so the crash-report
    %% self-introspection has live state to read, then crash via continue.
    put(g6_dict_key, g6_dict_val),
    self() ! g6_seed_msg,
    {ok, alive, {continue, crash}}.

handle_continue(crash, _State) ->
    %% Crash inside the callback: gen_server reports this via proc_lib,
    %% which self-introspects during termination.
    error(deliberate).

handle_call(_Request, _From, State) ->
    {reply, ok, State}.

handle_cast(_Msg, State) ->
    {noreply, State}.

terminate(_Reason, _State) ->
    ok.
