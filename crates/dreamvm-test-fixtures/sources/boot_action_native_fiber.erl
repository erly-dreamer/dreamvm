-module(boot_action_native_fiber).
-export([run/0, run/1]).

run() ->
    wait_for_fiber().

run(_Args) ->
    wait_for_fiber().

wait_for_fiber() ->
    {ok, Pid} = dreamvm:spawn_native(
        boot_action_fiber,
        [],
        boot_action_fiber
    ),
    Ref = erlang:monitor(process, Pid),
    Pid ! finish,
    receive
        {'DOWN', Ref, process, Pid, normal} ->
            erlang:halt(0)
    after 1000 ->
        erlang:halt(17)
    end.
