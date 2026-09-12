%% Real-bytecode oracle for selected erts_internal:garbage_collect/1.
%%
%% OTP source: erts/preloaded/src/erts_internal.erl (OTP 29.0.5).
-module(selected_self_gc_settlement).
-export([invalid_atom/0, invalid_nonatom/0, run/0, tail_gc/0]).

invalid_atom() ->
    invalid(full).

invalid_nonatom() ->
    invalid(42).

invalid(Mode) ->
    try erts_internal:garbage_collect(Mode) of
        _ -> unexpected_success
    catch
        error:badarg -> badarg
    end.

run() ->
    Marker = {badarg, badarg, [11, 13]},
    true = erts_internal:garbage_collect(major),
    {Marker, true}.

tail_gc() ->
    erts_internal:garbage_collect(minor).
