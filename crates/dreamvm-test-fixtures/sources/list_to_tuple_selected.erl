%% Real-bytecode oracle for selected erlang:list_to_tuple/1.
%%
%% OTP source: erts/emulator/beam/bif.c list_to_tuple_1 (OTP 29.0.5).
-module(list_to_tuple_selected).
-export([empty/0, mixed/0, improper/0, non_list/0, convert/1]).

convert(Value) ->
    {value, erlang:list_to_tuple(Value)}.

empty() ->
    erlang:list_to_tuple([]).

mixed() ->
    erlang:list_to_tuple([ok, 42, {nested, 9}]).

improper() ->
    catch_convert([1 | 2]).

non_list() ->
    catch_convert(7).

catch_convert(Value) ->
    try erlang:list_to_tuple(Value) of
        Tuple -> {value, Tuple}
    catch
        error:Reason -> {error, Reason}
    end.
