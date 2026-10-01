%% Real-bytecode oracle for selected erlang:yield/0.
%%
%% OTP source: erts/emulator/beam/emu/ops.tab and trace_instrs.tab (OTP 29.0.5).
-module(selected_yield_settlement).
-export([async_cancel_no_info/0, dynamic_non_tail/2, dynamic_tail/2,
         non_tail/0, peer/0, tail/0]).

%% gen_server:cancel_timer/1 uses this exact selected async option pair.
async_cancel_no_info() ->
    Ref = erlang:start_timer(60000, self(), never),
    ok = erlang:cancel_timer(Ref, [{async, true}, {info, false}]),
    false = erlang:read_timer(Ref),
    receive
        {cancel_timer, Ref, _} -> unexpected_info
    after 0 ->
        ok
    end.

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
