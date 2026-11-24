-module(nested).
-export([eval/2]).

eval(X, Y) ->
    case X of
        pos ->
            if
                Y > 0 -> Y andalso true;
                true -> false
            end;
        neg ->
            -Y;
        _ ->
            0
    end.
