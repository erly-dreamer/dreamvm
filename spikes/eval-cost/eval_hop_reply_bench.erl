%% eval-floor proxy, SEND-REPLY variant: helper sends the result as a message
%% then exits normally; caller monitors to catch a crash, receives the reply,
%% then demonitors(flush). This is the heavier "monitored reply" shape a real
%% R4 alias-reply helper is closer to (mint monitor + send reply + demonitor).
-module(eval_hop_reply_bench).
-export([run/1, helper/1, noop/0]).

run(N) when N >= 0 ->
    loop(N),
    N.

loop(0) -> ok;
loop(N) when N > 0 ->
    Parent = self(),
    {Pid, Ref} = spawn_monitor(eval_hop_reply_bench, helper, [Parent]),
    receive
        {reply, Pid, _Result} ->
            erlang:demonitor(Ref, [flush]),
            ok;
        {'DOWN', Ref, process, Pid, _Reason} ->
            ok
    end,
    loop(N - 1).

helper(Parent) ->
    Parent ! {reply, self(), apply(eval_hop_reply_bench, noop, [])}.

noop() -> ok.
