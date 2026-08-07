%% ADR 0015 C12 convergence proof: an OTP supervisor supervises a child
%% gen_server end-to-end on DREAM -- start, CALL the child, kill it, the
%% supervisor RESTARTS it, then CALL the restarted child -- matching C BEAM.
%%
%% This is the C12 differential anchor. C12's scope determination (recorded in
%% docs/design/distribution/node-substrate-over-process-table.md) is that `supervisor` and
%% `gen_server` are pure-Erlang OTP *behaviours* that run as loaded `.beam` on
%% DREAM's interpreter (via the spawn_link / monitor / link / trap_exit BIFs),
%% NOT erly `NodeSubstrate` service hosts. The `NodeSubstrate` seam serves the
%% Rust-native SERVICE hosts (file / code / io / global / net_kernel / erpc);
%% the convergence payoff is that DREAM runs the OTP behaviours faithfully. This
%% driver is the real-`.beam` proof of that faithfulness.
%%
%% Distinct from g1d_sup_driver (which proves restart via which_children pid
%% inequality only): this driver additionally exercises a `gen_server:call` to
%% the supervised child BOTH before the kill AND after the restart, proving the
%% restarted child is a working gen_server with fresh init state -- the full
%% start / call / kill / restart / call lifecycle, not just a pid swap.
%%
%% Reuses the committed callback fixtures rather than minting duplicates:
%%   - g1_supervisor_drv : one_for_one supervisor, child `counter` ->
%%                         {g1_counter, start_link, []} (intensity 5, period 5).
%%   - g1_counter        : the child gen_server (init -> 0; increment; get_count).
%%
%% Steps (each asserted; any mismatch crashes with a `badmatch` naming the step):
%%   1. g1_supervisor_drv:start_link/0          -> {ok, SupPid}
%%   2. supervisor:which_children/1             -> [{counter, Pid1, worker, _}]
%%   3. g1_counter:increment(Pid1) x2 ; get_count(Pid1) -> 2
%%   4. exit(Pid1, kill)                        (one_for_one => restart)
%%   5. poll which_children until Pid2 =/= Pid1 (the restarted child)
%%   6. g1_counter:get_count(Pid2)              -> 0   (fresh init state)
%%   7. g1_counter:increment(Pid2) ; get_count(Pid2) -> 1
%%   Returns `pass`.
%%
%% Verified against OTP 29.0.1: the identical scenario returns `pass` (a real
%% `erl` run emits the expected child_terminated/killed SUPERVISOR REPORT, then
%% pass). See the C12 test in crates/dreamvm/src/lib.rs for the differential
%% assertion.
%%
%% OTP source citations:
%%   supervisor:start_link/2, supervisor:which_children/1
%%     ~/github/erlang/otp/lib/stdlib/src/supervisor.erl
%%   one_for_one restart strategy: a child crash restarts only that child.
%%   gen_server:start_link/3, gen_server:call/2
%%     ~/github/erlang/otp/lib/stdlib/src/gen_server.erl
-module(c12_sup_gen_server_driver).
-export([run/0]).

run() ->
    {ok, SupPid} = g1_supervisor_drv:start_link(),
    [{counter, Pid1, worker, _Mods}] = supervisor:which_children(SupPid),
    true = is_pid(Pid1),

    %% Call the supervised child before the kill: it accumulates state.
    ok = g1_counter:increment(Pid1),
    ok = g1_counter:increment(Pid1),
    2 = g1_counter:get_count(Pid1),

    %% Kill the child. one_for_one => the supervisor restarts it.
    exit(Pid1, kill),
    Pid2 = wait_for_restart(SupPid, Pid1, 50),
    true = is_pid(Pid2),
    true = (Pid1 =/= Pid2),

    %% Call the RESTARTED child: it is a working gen_server with fresh init
    %% state (the old accumulated 2 is gone; a new process started at 0).
    0 = g1_counter:get_count(Pid2),
    ok = g1_counter:increment(Pid2),
    1 = g1_counter:get_count(Pid2),
    pass.

wait_for_restart(_SupPid, _OldPid, 0) ->
    error(restart_timeout);
wait_for_restart(SupPid, OldPid, N) ->
    case supervisor:which_children(SupPid) of
        [{counter, NewPid, worker, _}] when is_pid(NewPid), NewPid =/= OldPid ->
            NewPid;
        _ ->
            erlang:yield(),
            wait_for_restart(SupPid, OldPid, N - 1)
    end.
