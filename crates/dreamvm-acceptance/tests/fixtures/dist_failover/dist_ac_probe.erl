%% Test-local probe: traces the messages `dist_ac` receives so a test can wait
%% for the exact `{nodeup, Node}` it must have handled before sampling state.
-module(dist_ac_probe).
-export([arm/0, nodeup_seen/1]).

%% Trace `dist_ac`'s receives into a collector registered as `dist_ac_tracer`.
%% Idempotent.
arm() ->
    case whereis(dist_ac_tracer) of
        undefined ->
            Tracer = spawn(fun() -> loop([]) end),
            true = register(dist_ac_tracer, Tracer),
            1 = erlang:trace(whereis(dist_ac), true, ['receive', {tracer, Tracer}]),
            armed;
        _ ->
            armed
    end.

%% Whether `dist_ac` has received `{nodeup, Node}` since `arm/0`.
nodeup_seen(Node) ->
    Ref = make_ref(),
    dist_ac_tracer ! {query, self(), Ref, Node},
    receive
        {Ref, Seen} -> Seen
    after 5000 -> no_answer
    end.

loop(Up) ->
    receive
        {trace, _Pid, 'receive', Msg} when is_tuple(Msg), tuple_size(Msg) >= 2,
                                            element(1, Msg) =:= nodeup ->
            loop([element(2, Msg) | Up]);
        {trace, _, _, _} ->
            loop(Up);
        {query, From, Ref, Node} ->
            From ! {Ref, lists:member(Node, Up)},
            loop(Up)
    end.
