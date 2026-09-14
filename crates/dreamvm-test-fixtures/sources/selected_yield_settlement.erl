%% Real-bytecode oracle for selected erlang:yield/0.
%%
%% OTP source: erts/emulator/beam/emu/ops.tab and trace_instrs.tab (OTP 29.0.5).
-module(selected_yield_settlement).
-export([dynamic_non_tail/2, dynamic_tail/2, non_tail/0, peer/0, tail/0]).

dynamic_non_tail(Module, Function) ->
    true = apply(Module, Function, []),
    {dynamic_after, true}.

dynamic_tail(Module, Function) ->
    apply(Module, Function, []).

non_tail() ->
    true = erlang:yield(),
    {after_yield, true}.

tail() ->
    erlang:yield().

peer() ->
    peer_ran.
