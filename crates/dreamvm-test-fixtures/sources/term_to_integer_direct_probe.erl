%% A selected term CallExt hands its already-published continuation directly
%% to the generated integer entry in fib. The source list append keeps the
%% caller on the scoped term-control path before that cross-module handoff.
-module(term_to_integer_direct_probe).
-export([start/0, run/2]).

start() -> run([0], []).

run(Left, Right) ->
    case Left ++ Right of
        [0] ->
            case fib:fib(8) of
                21 -> 21;
                _ -> unexpected_fib
            end;
        _ -> unexpected_append
    end.
