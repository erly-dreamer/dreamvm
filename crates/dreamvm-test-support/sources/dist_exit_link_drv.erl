%% dist_exit_link_drv: the 2-daemon driver for the outbound cross-node
%% exit/2 / link/1 / unlink/1 differential (DREAM acceptance + C BEAM oracle).
%%
%% Both daemons (n1, n2) load this module on their code path. A test (or the
%% oracle escript) drives the live signals over `rpc:call`:
%%
%%   * A long-lived REGISTERED coordinator (`delx_coord`) on each node survives
%%     across rpc:call boundaries (each rpc:call runs in a throwaway worker, so
%%     the linker/observer state cannot live in the worker -- it lives in the
%%     coordinator). The coordinator traps exits, so a remote EXIT_LINKED `kill`
%%     walking back over the link is delivered to its mailbox as
%%     `{'EXIT', Pid, Reason}` rather than terminating it -- the OTP-faithful
%%     observable for a trap_exit linker.
%%
%%   * `spawn_target/0` (run on n2) spawns an idle child that blocks until told
%%     to exit, and returns its Pid so the actor node can act on it.
%%
%%   * `link_remote/1` / `unlink_remote/1` / `exit_remote/2` (run on n1, the
%%     ACTOR node) make the coordinator perform the outbound dist signal against
%%     the remote pid -- exercising DREAM's outbound DOP_LINK / DOP_UNLINK_ID /
%%     DOP_EXIT2 wiring (or C BEAM's, for the oracle).
%%
%%   * `collect_exit/2` (run on n1) drains the coordinator's mailbox for the
%%     EXIT signal about a given remote pid, with a bounded wait. Returns the
%%     exit Reason term, or `none` if no EXIT arrived in the window: the
%%     observable the differential asserts.
%%
%% The module is deliberately free of gen_server / OTP behaviours: it is a bare
%% process + a synchronous request/reply over a unique ref, so it behaves
%% identically on DREAM and C BEAM with no dependence on library code beyond the
%% link/unlink/exit BIFs under test.
-module(dist_exit_link_drv).
-export([start/0, spawn_target/0, kill_target/1, target_alive/1,
         link_remote/1, unlink_remote/1, exit_remote/2, collect_exit/2,
         clear/0]).

-define(COORD, delx_coord).
%% The coordinator owns each phase's receive window; the caller waits that
%% window plus a reply grace, so a phase timeout arrives as the phase's own
%% error (e.g. `link_barrier_timeout`) rather than `coord_timeout`.
-define(PHASE_TIMEOUT, 10000).
-define(REPLY_GRACE, 5000).

%% Ensure a coordinator is registered. Returns ok without spawning when one
%% already is. Two racing callers can both observe `undefined` and each spawn
%% a candidate; the register loser kills its own candidate and still returns
%% ok, leaving the winner as the registered coordinator.
start() ->
    case whereis(?COORD) of
        undefined ->
            Pid = spawn(fun() ->
                process_flag(trap_exit, true),
                coord_loop()
            end),
            try register(?COORD, Pid) of
                true -> ok
            catch
                %% Lost a register race; the winner is fine, drop ours.
                error:badarg ->
                    exit(Pid, kill),
                    ok
            end;
        _ ->
            ok
    end.

%% Spawn an idle target child. It blocks in a receive until the actor node makes
%% it exit (via exit_remote/2 from a peer, or kill_target/1 locally). Returns the
%% child Pid. The child is NOT linked to the coordinator -- the test installs the
%% cross-node link explicitly via link_remote/1.
spawn_target() ->
    spawn(fun target_loop/0).

target_loop() ->
    receive
        {link_barrier, From, Ref} ->
            From ! {link_barrier, self(), Ref},
            target_loop();
        {self_exit, Reason} ->
            exit(Reason)
    end.

%% Make a LOCAL target exit abnormally (run on the target's own node to drive the
%% "remote process dies" half without needing the actor to issue exit/2).
kill_target(Pid) ->
    Pid ! {self_exit, boom},
    ok.

%% Whether a (local) target pid is still alive. Run on the target's node after an
%% exit_remote to confirm the kill landed.
target_alive(Pid) ->
    is_process_alive(Pid).

%% --- actor-node operations (route through the coordinator) ------------------

%% Coordinator links the remote pid (outbound DOP_LINK + local link half).
link_remote(RemotePid) ->
    call({link, RemotePid}).

%% Coordinator unlinks the remote pid (outbound DOP_UNLINK_ID; link half held
%% until the peer's DOP_UNLINK_ID_ACK drains).
unlink_remote(RemotePid) ->
    call({unlink, RemotePid}).

%% Coordinator issues exit/2 against the remote pid (outbound DOP_EXIT2).
exit_remote(RemotePid, Reason) ->
    call({exit2, RemotePid, Reason}).

%% Drain the coordinator's mailbox for an `{'EXIT', RemotePid, Reason}` within
%% TimeoutMs. Returns the Reason term, or `none` on timeout.
collect_exit(RemotePid, TimeoutMs) ->
    call({collect, RemotePid, TimeoutMs}).

%% Drain the coordinator's currently queued EXIT messages between scenarios.
clear() ->
    call(clear).

%% --- request/reply plumbing ------------------------------------------------

call(Msg) ->
    %% A collect phase waits the caller-supplied window; every other phase
    %% waits the shared ?PHASE_TIMEOUT. The caller's budget is the phase
    %% window plus the reply grace, so the coordinator's own phase outcome
    %% always has time to arrive.
    PhaseBudget = case Msg of
        {collect, _, TimeoutMs} -> TimeoutMs;
        _ -> ?PHASE_TIMEOUT
    end,
    Ref = make_ref(),
    ?COORD ! {req, Ref, self(), Msg},
    receive
        {reply, Ref, R} -> R
    after PhaseBudget + ?REPLY_GRACE ->
        {error, coord_timeout}
    end.

coord_loop() ->
    receive
        {req, Ref, From, {link, Pid}} ->
            true = link(Pid),
            Barrier = make_ref(),
            Pid ! {link_barrier, self(), Barrier},
            Reply = receive
                {link_barrier, Pid, Barrier} -> ok
            after ?PHASE_TIMEOUT ->
                {error, link_barrier_timeout}
            end,
            From ! {reply, Ref, Reply},
            coord_loop();
        {req, Ref, From, {unlink, Pid}} ->
            true = unlink(Pid),
            From ! {reply, Ref, ok},
            coord_loop();
        {req, Ref, From, {exit2, Pid, Reason}} ->
            true = exit(Pid, Reason),
            From ! {reply, Ref, ok},
            coord_loop();
        {req, Ref, From, {collect, Pid, TimeoutMs}} ->
            Reason = wait_exit(Pid, TimeoutMs),
            From ! {reply, Ref, Reason},
            coord_loop();
        {req, Ref, From, clear} ->
            ok = drain_all(),
            From ! {reply, Ref, ok},
            coord_loop()
    end.

%% Selectively receive the EXIT signal for a specific pid within the window.
wait_exit(Pid, TimeoutMs) ->
    receive
        {'EXIT', Pid, Reason} -> Reason
    after TimeoutMs ->
        none
    end.

%% Discard any pending EXIT signals so a new scenario starts clean.
drain_all() ->
    receive
        {'EXIT', _, _} -> drain_all()
    after 0 ->
        ok
    end.
