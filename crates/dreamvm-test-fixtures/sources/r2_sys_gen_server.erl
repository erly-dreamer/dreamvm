%% R2 sys-chain fidelity fixture: a minimal gen_server whose code_change/3
%% records the (OldVsn, Extra) it was invoked with into its own state, so a
%% driver can prove `sys:change_code/4` actually dispatched the callback with
%% the right arguments (gen_server routes to code_change/3, arity 3).
%%
%% State: {Count, LastCodeChange} where LastCodeChange is `none` until a
%% code_change fires, then `{OldVsn, Extra}` -- observable via sys:get_state/1.
%%
%% OTP source (pinned 29.0.1):
%%   gen_server:system_code_change/4 (lib/stdlib/src/gen_server.erl:2667) calls
%%   Mod:code_change(OldVsn, State, Extra) -- arity 3. sys:change_code/4 ->
%%   {change_code, Mod, Vsn, Extra} system msg -> sys:do_change_code/5 ->
%%   gen_server:system_code_change/4 -> this code_change/3.
-module(r2_sys_gen_server).
-behaviour(gen_server).

-export([start_link/0, increment/1, get/1]).
-export([init/1, handle_call/3, handle_cast/2, handle_info/2,
         terminate/2, code_change/3]).

start_link() ->
    gen_server:start_link(?MODULE, [], []).

increment(Pid) ->
    gen_server:call(Pid, increment).

get(Pid) ->
    gen_server:call(Pid, get).

init([]) ->
    {ok, {0, none}}.

handle_call(increment, _From, {Count, LCC}) ->
    {reply, ok, {Count + 1, LCC}};
handle_call(get, _From, State) ->
    {reply, State, State}.

handle_cast(_Msg, State) ->
    {noreply, State}.

handle_info(_Info, State) ->
    {noreply, State}.

terminate(_Reason, _State) ->
    ok.

%% code_change/3 (arity 3) -- the gen_server routing. Records the OldVsn + Extra
%% it received so the driver can assert the callback fired with the right args.
code_change(OldVsn, {Count, _LCC}, Extra) ->
    {ok, {Count, {OldVsn, Extra}}}.
