-module(fiber_send_reset).
-export([seed/1, reset/0, receive_message/0]).

seed(Target) ->
    erlang:seq_trace(label, {compound, [7, 8, 9]}),
    Target ! 7,
    42.

reset() ->
    erlang:system_flag(reset_seq_trace, true).

receive_message() ->
    receive Message -> {Message, erlang:seq_trace_info(label)} end.
