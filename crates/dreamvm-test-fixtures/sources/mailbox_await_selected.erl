-module(mailbox_await_selected).
-export([run/2, cross_module/2, worker/0]).

run(Target, Deadline) ->
    test_await:await(Target, Deadline).

cross_module(Target, Deadline) ->
    dreamvm_native_get_state_mailbox:tail2(Target, Deadline).

worker() ->
    receive
        boom -> exit(boom);
        stop -> ok
    end.
