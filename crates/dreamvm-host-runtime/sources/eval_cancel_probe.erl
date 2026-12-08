-module(eval_cancel_probe).
-export([wait_for_reply/1, target/0]).
-on_load(wait_for_load/0).

wait_for_load() ->
    case whereis(eval_cancel_watcher) of
        undefined -> ok;
        Watcher ->
            Watcher ! {autoload_entered, self()},
            receive continue_autoload -> ok end
    end.

wait_for_reply(Watcher) ->
    Watcher ! {runner_entered, self()},
    receive finish_eval -> 42 end.

target() ->
    case whereis(eval_cancel_watcher) of
        undefined -> ok;
        Watcher -> Watcher ! target_executed, ok
    end.
