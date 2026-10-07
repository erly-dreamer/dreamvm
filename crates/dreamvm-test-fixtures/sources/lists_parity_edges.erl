%% Public-MFA differential oracle for lists parity edge semantics.
%%
%% The result deliberately retains exact term representations. In particular,
%% 1 and 1.0 encode differently in ETF, so the Rust differential catches a
%% min/max implementation that chooses the wrong representative on arithmetic
%% equality.
%%
%% OTP 29.0.5 sources:
%%   lib/stdlib/src/lists.erl (min/1, max/1, concat/1, flatten/2)
%%   erts/emulator/beam/erl_term.h (is_list/1 and 64-bit MAX_SMALL)
%%   erts/emulator/beam/erl_bif_lists.c (keyfind position guard)
-module(lists_parity_edges).
-export([run/0]).

run() ->
    {
        lists:min([1, 1.0]),
        lists:min([1.0, 1]),
        lists:max([1, 1.0]),
        lists:max([1.0, 1]),
        concat_error(not_a_list),
        concat_error([{}]),
        concat_error([[1 | 2]]),
        lists:flatten([1, [2]], [3]),
        lists:flatten([1, [2]], [3 | tail]),
        lists:flatten([], [3 | tail]),
        flatten_error([1, [2]], tail),
        [{Position, key_position(keyfind, Position),
          key_position(keysearch, Position), key_position(keymember, Position)}
         || Position <- [(1 bsl 59) - 1, 1 bsl 59, 1 bsl 60, 0, 1.0]]
    }.

concat_error(Input) ->
    try lists:concat(Input) of
        Value -> {value, Value}
    catch
        error:Reason -> {error, Reason}
    end.

flatten_error(List, Tail) ->
    try lists:flatten(List, Tail) of
        Value -> {value, Value}
    catch
        error:Reason -> {error, Reason}
    end.

key_position(Function, Position) ->
    try
        case Function of
            keyfind -> lists:keyfind(key, Position, [{key, value}]);
            keysearch -> lists:keysearch(key, Position, [{key, value}]);
            keymember -> lists:keymember(key, Position, [{key, value}])
        end
    of
        Value -> {value, Value}
    catch
        error:Reason -> {error, Reason}
    end.
