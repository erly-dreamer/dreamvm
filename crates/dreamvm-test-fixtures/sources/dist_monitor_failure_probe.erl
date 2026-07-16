-module(dist_monitor_failure_probe).
-export([run/4]).

run(Parent, Name, Node, AliasMode) ->
    Ref = erlang:monitor(
        process,
        {Name, Node},
        [{tag, monitor_failed}, {alias, AliasMode}]
    ),
    Parent ! {ready, self(), Ref},
    receive
        Down ->
            Ref ! late,
            AliasResult = receive
                late -> survived
            after 0 ->
                rejected
            end,
            Parent ! {done, Ref, Down, AliasResult},
            receive stop -> ok end
    end.
