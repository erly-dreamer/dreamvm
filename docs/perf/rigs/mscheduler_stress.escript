#!/usr/bin/env escript
%%! -noshell
%% Many processes on many schedulers exchanging BOXED terms (tuples/pids/refs/
%% binaries) -- stresses the cross-scheduler handoff of Rc<Boxed> terms.
main(_) ->
    N = 64, Msgs = 20000,
    Parent = self(),
    Pids = [spawn(fun() -> worker(Parent) end) || _ <- lists:seq(1, N)],
    %% each worker pings every other worker with a boxed payload
    [P ! {peers, Pids} || P <- Pids],
    [P ! {go, Msgs} || P <- Pids],
    Sum = collect(N, 0),
    io:format("~p~n", [Sum]).

worker(Parent) ->
    receive {peers, Pids} -> ok end,
    receive {go, Msgs} -> ok end,
    Self = self(),
    Ref = make_ref(),
    Payload = {Self, Ref, <<"boxed payload with some bytes 0123456789">>, [1,2,3,{nested,tuple}]},
    Others = [P || P <- Pids, P =/= Self],
    lists:foreach(fun(_) ->
        lists:foreach(fun(P) -> P ! {ping, Payload} end, Others)
    end, lists:seq(1, Msgs div max(1,length(Others)))),
    Got = drain(0),
    Parent ! {done, Got}.

drain(Acc) ->
    receive {ping, {_Pid, _Ref, Bin, L}} -> drain(Acc + byte_size(Bin) + length(L))
    after 2000 -> Acc end.

collect(0, Acc) -> Acc;
collect(N, Acc) -> receive {done, G} -> collect(N-1, Acc+G) end.
