%% R2 sys-chain fidelity fixture: a minimal gen_statem whose code_change/4
%% records the (OldVsn, Extra) it was invoked with into its Data, proving
%% `sys:change_code/4` dispatches the ARITY-4 callback for gen_statem (the
%% behaviour-by-behaviour routing the R2 chunk must verify -- gen_statem uses
%% code_change/4, gen_server/gen_event use code_change/3).
%%
%% Single state `running`; Data = {Count, LastCodeChange} where LastCodeChange
%% is `none` until a code_change fires, then `{OldVsn, Extra}` -- observable via
%% sys:get_state/1 (gen_statem returns {State, Data}).
%%
%% OTP source (pinned 29.0.1):
%%   gen_statem:system_code_change/4 (lib/stdlib/src/gen_statem.erl:3398) calls
%%   Module:code_change(OldVsn, State, Data, Extra) -- arity 4, and expects
%%   {ok, NewState, NewData} back.
-module(r2_sys_gen_statem).
-behaviour(gen_statem).

-export([start_link/0, increment/1, get/1]).
-export([init/1, callback_mode/0, running/3, terminate/3, code_change/4]).

start_link() ->
    gen_statem:start_link(?MODULE, [], []).

increment(Pid) ->
    gen_statem:call(Pid, increment).

get(Pid) ->
    gen_statem:call(Pid, get).

callback_mode() ->
    state_functions.

init([]) ->
    {ok, running, {0, none}}.

%% state `running` -- handle_event-style via the state function (arity 3).
running({call, From}, increment, {Count, LCC}) ->
    {keep_state, {Count + 1, LCC}, [{reply, From, ok}]};
running({call, From}, get, Data) ->
    {keep_state, Data, [{reply, From, Data}]};
running(_EventType, _Event, Data) ->
    {keep_state, Data}.

terminate(_Reason, _State, _Data) ->
    ok.

%% code_change/4 (arity 4) -- the gen_statem routing. Records OldVsn + Extra so
%% the driver can assert the arity-4 callback fired with the right args.
code_change(OldVsn, State, {Count, _LCC}, Extra) ->
    {ok, State, {Count, {OldVsn, Extra}}}.
