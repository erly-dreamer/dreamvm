%% Supervision-tree graceful-shutdown probe: an `:infinity`-shutdown child
%% that traps exits and is parked inside `gen_tcp:accept` (a never-resolving
%% async-I/O BIF trap) when the supervisor stops it.
%%
%% This is the minimal shrink of the ThousandIsland/Bandit
%% `application:stop/1` hang: a `proc_lib`-style worker that opens a listen
%% socket and loops on `gen_tcp:accept(Listen, infinity)`. No client ever
%% connects, so the accept future never resolves. On supervisor shutdown the
%% supervisor sends `exit(Pid, shutdown)`; because the child traps exits, this
%% becomes an `{'EXIT', _, shutdown}` message it must observe. The child is
%% trap-parked in `accept`, with no Erlang receive boundary to absorb the
%% signal, so on a VM that does not interrupt the blocking BIF the child never
%% terminates and the supervisor's `terminate_children` waits forever
%% (`shutdown => infinity` => no kill fallback).
%%
%% On termination (the trapped `{'EXIT', _, shutdown}`) the worker reports
%% `{terminated, self()}` to the registered `sup_infinity_collector` so the
%% driver can assert the shutdown actually ran the teardown, not just unblocked.
%%
%% OTP 29.0.1: an exit signal aborts a process blocked in a BIF, so this
%% terminates cleanly. DREAM models `accept` as a Rust-level trap, so the
%% scheduler must abandon the trap on an observable exit signal to match.
-module(sup_infinity_accept_child).

-export([start_link/0]).

%% supervisor child entry: spawn_link a worker and hand back {ok, Pid}.
start_link() ->
    Pid = spawn_link(fun init/0),
    {ok, Pid}.

init() ->
    process_flag(trap_exit, true),
    {ok, Listen} = gen_tcp:listen(0, [binary, {active, false}, {reuseaddr, true}]),
    loop(Listen).

loop(Listen) ->
    %% Drain any pending exit/EXIT signal FIRST: if the supervisor's
    %% exit(shutdown) already arrived, handle it before re-blocking in accept.
    receive
        {'EXIT', _From, Reason} ->
            terminate(Listen, Reason)
    after 0 ->
        %% Block in the async accept trap. With no incoming connection this
        %% future never resolves; only an exit signal (which on OTP aborts the
        %% BIF) can wake us. The interrupted accept returns `{error, closed}`,
        %% sending us back to the top of the loop where the trapped
        %% `{'EXIT', _, shutdown}` message is now waiting.
        case gen_tcp:accept(Listen, infinity) of
            {ok, Sock} ->
                gen_tcp:close(Sock),
                loop(Listen);
            {error, _} ->
                loop(Listen)
        end
    end.

terminate(Listen, Reason) ->
    _ = try gen_tcp:close(Listen) catch _:_ -> ok end,
    sup_infinity_collector ! {terminated, self()},
    %% Exit with the supervisor-supplied reason (`shutdown`) so the supervisor
    %% sees a clean shutdown rather than a `normal`-reason shutdown_error report.
    exit(Reason).
