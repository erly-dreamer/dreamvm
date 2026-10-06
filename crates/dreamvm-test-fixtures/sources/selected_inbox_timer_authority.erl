-module(selected_inbox_timer_authority).
-export([inbox_gc/0, message/0, reason/0, arm/1, read_timer/1,
         cancel_timer/1, async_cancel/1, target/0, shared_binary/0]).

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
