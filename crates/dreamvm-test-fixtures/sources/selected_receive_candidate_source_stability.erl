%% OTP 29 request-system-task oracle with an argument-owned request identifier.
-module(selected_receive_candidate_source_stability).

-export([target/0, run/2]).

target() ->
    receive
        stop -> ok
    end.

run(Target, Id) ->
    ok = erts_internal:request_system_task(
        Target,
        normal,
        {garbage_collect, Id, major}
    ),
    receive
        {garbage_collect, Id, _} ->
            receive
                {garbage_collect, Id, true} -> {duplicate, Id}
            after 0 ->
                {ok, Id}
            end
    end.
