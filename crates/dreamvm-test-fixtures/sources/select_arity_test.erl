%% Exercises: is_tuple, select_tuple_arity.
%%
%% OTP source: erts/emulator/beam/emu/instrs.tab
%%   is_tuple(Fail, Src): branches to Fail if Src is not a tuple.
%%   i_select_tuple_arity: reads arity from tuple header, dispatches.
-module(select_arity_test).
-export([arity/1, call_arity/1, check_tuple/1]).

%% select_tuple_arity: dispatch on tuple arity
arity({_}) -> one;
arity({_, _}) -> two;
arity({_, _, _}) -> three;
arity(_) -> other.

%% Bytecode wrapper for generated-release AOT certification. The wrapper stays
%% interpreted and reaches the retained arity/1 entry through a local call.
call_arity(Tuple) ->
    arity(Tuple).

%% is_tuple type test
check_tuple(T) when is_tuple(T) -> yes;
check_tuple(_) -> no.
