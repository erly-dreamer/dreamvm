%% Pinned OTP small-integer parser protocol through ordinary call_ext.
%% The public erlang:list_to_integer/2 wrapper consumes these private replies.
-module(erts_internal_integer_oracle).
-export([run/1, identity/0, rebuild_integer/1]).

run({Nil, NotList, BadBase, Zeros, ZeroRest, DigitsRest,
     Negative, Large, ImproperDigits, ImproperZero, NoInteger}) ->
    {erts_internal:list_to_integer(Nil, 0),
     erts_internal:list_to_integer(NotList, 0),
     erts_internal:list_to_integer(BadBase, 1),
     erts_internal:list_to_integer(Zeros, 10),
     erts_internal:list_to_integer(ZeroRest, 10),
     erts_internal:list_to_integer(DigitsRest, 10),
     erts_internal:list_to_integer(Negative, 16),
     erts_internal:list_to_integer(Large, 10),
     erts_internal:list_to_integer(ImproperDigits, 10),
     erts_internal:list_to_integer(ImproperZero, 10),
     erts_internal:list_to_integer(NoInteger, 10)}.

%% Independent runtime conversions preserve boxed-object identity. Value
%% equality and self-identity control the raw-word same/2 observation.
identity() ->
    [identity_probe(Value) ||
        Value <- [(1 bsl 59) - 1, 1 bsl 59, (1 bsl 60) - 1,
                  1 bsl 60, 1 bsl 80,
                  -(1 bsl 59), -(1 bsl 59) - 1, -(1 bsl 60)]].

identity_probe(Value) ->
    Binary = integer_to_binary(Value),
    A = rebuild_integer(Binary),
    B = rebuild_integer(Binary),
    {Value, A =:= B, erts_debug:same(A, A), erts_debug:same(A, B)}.

rebuild_integer(Binary) -> binary_to_integer(Binary).
