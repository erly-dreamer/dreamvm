%% gen_server:call hop WITH a scaled body -- the M1-with-body crossover fixture.
%% run(N, M): N round-trips of gen_server:call(Pid, {work, M}); each handle_call
%% runs the M-iteration kernel (same kernel as bodykernel/m5floor) and replies.
%% M=0 reproduces the pure ping_pong_bench hop (body ~= 0).
-module(bodygs).
-behaviour(gen_server).
-export([run/2, start_link/0]).
-export([init/1, handle_call/3, handle_cast/2, terminate/2]).

run(N, M) ->
    {ok, Pid} = start_link(),
    R = loop(Pid, N, M, 0),
    ok = gen_server:stop(Pid),
    R.

loop(_Pid, 0, _M, Acc) -> Acc;
loop(Pid, N, M, _Acc) when N > 0 ->
    R = gen_server:call(Pid, {work, M}),
    loop(Pid, N - 1, M, R).

start_link() -> gen_server:start_link(?MODULE, [], []).

init([]) -> {ok, 0}.

handle_call({work, M}, _From, State) ->
    R = kernel(0, M),
    {reply, R, State};
handle_call(_Request, _From, State) ->
    {reply, ok, State}.

handle_cast(_Msg, State) -> {noreply, State}.

terminate(_Reason, _State) -> ok.

kernel(Acc, 0) -> Acc;
kernel(Acc, K) when K > 0 ->
    kernel((Acc * 1000003 + K) band 16#FFFFFFFF, K - 1).
