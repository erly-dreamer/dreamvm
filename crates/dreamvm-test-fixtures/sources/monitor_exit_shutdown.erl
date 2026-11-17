%% A boot resident traps shutdown; the monitor and exit share one signal cohort.
-module(monitor_exit_shutdown).
-export([resident/0, stop/2, race/1]).

resident() ->
    process_flag(trap_exit, true),
    erlang:send_after(600000, self(), remove_invalid_tickets),
    receive {'EXIT', _, shutdown} -> ok end.

stop(Pid, Reason) ->
    Mon = monitor(process, Pid),
    true = exit(Pid, Reason),
    receive {'DOWN', Mon, process, Pid, Down} -> Down
    after 1000 -> error(missing_down)
    end.

%% The other scheduler can close the target at any point in monitor/exit.
race(Pid) ->
    Mon = monitor(process, Pid),
    true = exit(Pid, kill),
    true = exit(Pid, kill),
    receive {'DOWN', Mon, process, Pid, Down}
        when Down =:= killed; Down =:= noproc -> ok
    after 1000 -> error(missing_down)
    end.
