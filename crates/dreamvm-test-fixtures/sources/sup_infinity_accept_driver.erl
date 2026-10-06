%% Synchronize an infinity child parked in accept before stopping its supervisor.
%% The trapped shutdown remains queued and the supervisor remains alive.
%% Explicitly killing the child then allows supervisor shutdown to complete.
%% The queued EXIT and absence of a terminate report distinguish trapped
%% signal delivery from fatal cancellation. Pinned OTP 29.0.5 proves this law.
-module(sup_infinity_accept_driver).

-export([run/0]).

run() ->
    %% `supervisor:start_link` LINKS the supervisor to this driver, so the
    %% supervisor's own `shutdown` exit would otherwise propagate back and kill
    %% the driver before it can observe the teardown. Trap exits so that
    %% link-propagated `{'EXIT', SupPid, shutdown}` becomes an inert message
    %% (we drive termination observation via the explicit monitor below).
    process_flag(trap_exit, true),
    register(sup_infinity_collector, self()),
    {ok, SupPid} = sup_infinity_accept_sup:start_link(),
    [{acceptor, ChildPid, worker, _}] = supervisor:which_children(SupPid),
    true = is_pid(ChildPid),

    receive
        {accept_ready, ChildPid} -> ok
    after 5000 ->
        %% Observe the original worker only; never issue a new blocking call.
        error({child_not_ready, ChildPid,
               process_info(ChildPid, [status, current_function, messages]),
               process_info(SupPid, [status, current_function, messages])})
    end,
    wait_accept(ChildPid, 500),

    %% Infinity shutdown has no supervisor kill fallback.
    Ref = monitor(process, SupPid),
    exit(SupPid, shutdown),

    %% A trapped shutdown is queued while the real accept remains blocked.
    %% The infinity child prevents supervisor completion until a fatal kill.
    wait_shutdown(ChildPid, SupPid, 500),
    true = is_process_alive(SupPid),
    receive {terminated, ChildPid} -> error(unexpected_terminate) after 0 -> ok end,
    exit(ChildPid, kill),

    %% Fatal child termination lets the existing supervisor shutdown finish.
    receive
        {'DOWN', Ref, process, SupPid, _Reason} -> ok
    after 5000 ->
        throw(supervisor_never_terminated)
    end,
    pass.

wait_accept(_, 0) -> error(child_not_parked);
wait_accept(Pid, N) ->
    case process_info(Pid, status) of
        {status, waiting} -> ok;
        _ -> timer:sleep(10), wait_accept(Pid, N - 1)
    end.

wait_shutdown(_, _, 0) -> error(shutdown_not_queued);
wait_shutdown(Pid, SupPid, N) ->
    case process_info(Pid, [status, messages]) of
        [{status, waiting}, {messages, Messages}] ->
            case lists:member({'EXIT', SupPid, shutdown}, Messages) of
                true -> ok;
                false -> timer:sleep(10), wait_shutdown(Pid, SupPid, N - 1)
            end;
        _ -> timer:sleep(10), wait_shutdown(Pid, SupPid, N - 1)
    end.
