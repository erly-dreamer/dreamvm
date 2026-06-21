%% Driver for the supervision-tree graceful-shutdown probe (the minimal shrink
%% of the ThousandIsland/Bandit `application:stop/1` hang).
%%
%% Starts the supervisor (whose single `:infinity`-shutdown child traps exits
%% and parks in `gen_tcp:accept`), waits for the child to be parked, then stops
%% the supervisor with `exit(SupPid, shutdown)` and blocks on the supervisor's
%% own DOWN. On OTP this completes: the supervisor sends `exit(Child, shutdown)`,
%% the child's blocked accept is aborted, the trapped `{'EXIT', _, shutdown}`
%% runs `terminate/2` (reporting `{terminated, Child}` here), and the supervisor
%% exits. On a VM that does not interrupt the trap-parked child, the supervisor
%% hangs in `terminate_children` forever and this driver never returns.
%%
%% Returns `pass` once BOTH the child's terminate report arrives AND the
%% supervisor's DOWN is observed -- proving the graceful teardown actually ran,
%% not merely that the call unblocked. A timeout returns the failure atom so the
%% Rust harness fails with a clear cause rather than wedging the test process.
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

    %% The child opens its listen socket and blocks in `gen_tcp:accept` in
    %% `init/0` synchronously before `start_link` returns, so by the time
    %% `which_children` answers the child is already trap-parked in accept --
    %% no explicit "wait until accepting" poll is needed.

    %% Monitor the supervisor and stop it. `exit(SupPid, shutdown)` drives the
    %% same OTP teardown path `application:stop` uses for a `start_permanent`
    %% app: the supervisor traps it, runs `terminate_children`, sends
    %% `exit(ChildPid, shutdown)`, and waits for the child to terminate.
    Ref = monitor(process, SupPid),
    exit(SupPid, shutdown),

    %% The child's terminate/2 must run (proves graceful teardown, not a kill):
    %% on a VM that does not interrupt the trap-parked accept, this report never
    %% arrives and the test times out.
    receive
        {terminated, ChildPid} -> ok
    after 5000 ->
        throw(child_terminate_never_ran)
    end,

    %% The supervisor must actually exit (proves the stop returned).
    receive
        {'DOWN', Ref, process, SupPid, _Reason} -> ok
    after 5000 ->
        throw(supervisor_never_terminated)
    end,
    pass.
