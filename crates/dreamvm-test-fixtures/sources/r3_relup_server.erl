-module(r3_relup_server).
-behaviour(gen_server).
-vsn("1").
-export([start_link/0, increment/1, get/1]).
-export([init/1, handle_call/3, handle_cast/2, handle_info/2, terminate/2, code_change/3]).
start_link() -> gen_server:start_link({local, ?MODULE}, ?MODULE, [], []).
increment(Pid) -> gen_server:call(Pid, increment).
get(Pid) -> gen_server:call(Pid, get).
init([]) -> {ok, {0, v1}}.
handle_call(increment, _From, {Count, Tag}) -> {reply, ok, {Count + 1, Tag}};
handle_call(get, _From, State) -> {reply, State, State}.
handle_cast(_Msg, State) -> {noreply, State}.
handle_info(_Info, State) -> {noreply, State}.
terminate(_Reason, _State) -> ok.
code_change(_OldVsn, State, _Extra) -> {ok, State}.
