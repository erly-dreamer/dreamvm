%% Real call_ext erlang:++/2 shape and exception probe.
%%
%% Keeping both operands as function arguments prevents the compiler from
%% folding the operator. OTP 29.0.5 emits call_ext erlang:'++'/2 for append/2.
%% The result pins a proper append, the empty-left identity, an improper-right
%% result, and the exact BIF frame for an improper left operand.
-module(call_ext_append_probe).
-export([run/0, append/2]).

run() ->
    {
        append([1, 2], [3, 4]),
        append([], tail),
        append([1, 2], tail),
        append_error([1 | tail], [2])
    }.

append(Left, Right) ->
    Appended = Left ++ Right,
    identity(Appended).

identity(Value) ->
    Value.

append_error(Left, Right) ->
    try append(Left, Right) of
        Value -> {value, Value}
    catch
        error:Reason:Stack ->
            {error, Reason, normalize_frame(hd(Stack))}
    end.

normalize_frame({Module, Function, Args, _Info}) ->
    {Module, Function, Args};
normalize_frame({Module, Function, Arity}) ->
    {Module, Function, Arity}.
