%% Ordinary signal boundaries and a scoped native trap continuation.
-module(signal_drain_sites).
-export([receive_any/0, spin/0, request_system_task/3, request_then_exit/4, submit_system_task/4, exit_then_request/4, exit_port/2, trap_victim/1]).

receive_any() -> receive _ -> ok end.
spin() -> spin().
request_system_task(Target, Priority, Request) ->
    erts_internal:request_system_task(Target, Priority, Request),
    receive Reply -> Reply end.
submit_system_task(Requester, Target, Priority, Request) ->
    erts_internal:request_system_task(Requester, Target, Priority, Request).
exit_then_request(Requester, Target, Priority, Request) ->
    exit(Target, shutdown),
    erts_internal:request_system_task(Requester, Target, Priority, Request).
request_then_exit(Target, Priority, Request, Reason) ->
    erts_internal:request_system_task(Target, Priority, Request),
    exit(Target, Reason),
    receive Reply -> Reply end.
exit_port(Port, Reason) -> exit(Port, Reason).
trap_victim(Watcher) ->
    test_park:park(),
    Watcher ! done.
