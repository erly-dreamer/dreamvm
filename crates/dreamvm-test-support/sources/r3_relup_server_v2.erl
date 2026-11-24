-module(r3_relup_server).
-behaviour(gen_server).
-vsn("2").
-export([start_link/0, increment/1, get/1]).
-export([init/1, handle_call/3, handle_cast/2, handle_info/2, terminate/2, code_change/3]).
start_link() -> gen_server:start_link({local, ?MODULE}, ?MODULE, [], []).
increment(Pid) -> gen_server:call(Pid, increment).
get(Pid) -> gen_server:call(Pid, get).
init([]) -> {ok, {0, v2, fresh}}.
handle_call(increment, _From, {Count, Tag, CC}) -> {reply, ok, {Count + 1, Tag, CC}};
handle_call(get, _From, State) -> {reply, State, State}.
handle_cast(_Msg, State) -> {noreply, State}.
handle_info(_Info, State) -> {noreply, State}.
terminate(_Reason, _State) -> ok.
%% v2 code_change/3: the v1 state is {Count, v1}. Transform to the v2 shape
%% {Count, v2, {OldVsn, Extra}} so the upgrade is observable AND records the
%% (OldVsn, Extra) the upgrade machinery handed us.
code_change(OldVsn, {Count, v1}, Extra) -> {ok, {Count, v2, {OldVsn, Extra}}}.
