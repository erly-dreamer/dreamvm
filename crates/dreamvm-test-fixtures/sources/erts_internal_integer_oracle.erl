%% Pinned OTP small-integer parser protocol through ordinary call_ext.
%% The public erlang:list_to_integer/2 wrapper consumes these private replies.
-module(erts_internal_integer_oracle).
-export([run/1]).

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
