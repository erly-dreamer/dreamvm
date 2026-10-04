%% Real distribution monitor owner for the mutual-TLS acceptance tests.
%% DOWN remains in the BEAM mailbox until an explicit take command. This
%% exposes demonitor(..., [flush]) after delivery without inspecting raw queues.
-module(selected_mesh_monitor).
-export([run/1]).

run(Observer) ->
    Observer ! {ready, self()},
    loop(Observer).

loop(Observer) ->
    receive
        {monitor, Target} ->
            Ref = erlang:monitor(process, Target),
            Observer ! {monitored, self(), Ref},
            loop(Observer);
        {cancel, Ref, Flush} ->
            Options = case Flush of true -> [flush, info]; false -> [info] end,
            Active = erlang:demonitor(Ref, Options),
            Observer ! {cancelled, self(), Ref, Active},
            loop(Observer);
        take_down ->
            Down = receive
                {'DOWN', _, process, _, _} = Message -> Message
            after 0 -> none
            end,
            Observer ! {taken, self(), Down},
            loop(Observer);
        stop ->
            ok
    end.
