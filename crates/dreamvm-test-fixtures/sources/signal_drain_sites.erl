%% Ordinary signal boundaries and a scoped native trap continuation.
-module(signal_drain_sites).
-export([receive_any/0, spin/0, request_system_task/3, trap_victim/1]).

receive_any() -> receive _ -> ok end.
spin() -> spin().
request_system_task(Target, Priority, Request) ->
    erts_internal:request_system_task(Target, Priority, Request),
    receive Reply -> Reply end.
trap_victim(Watcher) ->
    test_park:park(),
    Watcher ! done.
