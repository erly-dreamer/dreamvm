-module(selected_inbox_timer_authority).
-export([inbox_gc/0, message/0, reason/0, arm/1, read_timer/1,
         cancel_timer/1, async_cancel/1, target/0, shared_binary/0, nested_graph/0, inbox_shrink/0,
         shrink_signal/0, release_signal/0]).

inbox_gc() ->
    erlang:garbage_collect(),
    receive Message ->
        receive {'DOWN', Ref, process, Object, Reason} ->
            {Message, {'DOWN', Ref, process, Object, Reason}, drain_shared(16)}
        end
    end.
message() -> {msg_tag, [10,20,30]}.
reason() -> {down_reason, [10,20,30]}.
arm(Delay) -> erlang:start_timer(Delay, selected_timer_unused_destination, 0).
read_timer(Ref) -> erlang:read_timer(Ref).
cancel_timer(Ref) -> erlang:cancel_timer(Ref).
async_cancel(Ref) ->
    ok = erlang:cancel_timer(Ref, [{async,true}]),
    receive {cancel_timer, Ref, _} = Reply -> Reply end.

target() -> receive stop -> ok end.

shared_binary() -> binary:copy(<<42>>, 65536).
drain_shared(0) -> [];
drain_shared(N) -> receive Binary when is_binary(Binary) -> [Binary | drain_shared(N-1)] end.

%% Keep the transient graph live through the first major collection. The tail
%% call removes its frame before the second collection; the nested map and its
%% external binary stay live through both collections and the final receive.
nested_graph() -> nested_graph(16, shared_binary()).
nested_graph(0, Binary) -> #{payload => Binary};
nested_graph(N, Value) -> #{depth => N, child => nested_graph(N-1, Value)}.
inbox_shrink() ->
    receive Keep -> peak_phase(Keep, transient_graph(1024, [])) end.
transient_graph(0, Acc) -> Acc;
transient_graph(N, Acc) -> transient_graph(N-1, [#{index => N, pair => {N,N}} | Acc]).
peak_phase(Keep, Peak) ->
    erlang:garbage_collect(),
    [#{index := 1} | _] = Peak,
    receive shrink -> shrink_phase(Keep) end.
shrink_phase(Keep) ->
    erlang:garbage_collect(),
    receive release -> Keep end.
shrink_signal() -> shrink.
release_signal() -> release.
