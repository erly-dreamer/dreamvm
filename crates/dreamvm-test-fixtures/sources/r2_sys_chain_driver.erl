%% R2 sys-chain fidelity driver: drives the relup suspend -> change_code ->
%% resume cycle over a real OTP gen_server, gen_statem, and supervisor running
%% on DREAM's interpreter, asserting every step matches C BEAM semantics.
%%
%% This is the empirical proof for R2 (release-handling design doc, §4 R2):
%% release_handler_1:eval/2 issues, per supervised process,
%%   sys:suspend(Pid) -> sys:change_code(Pid, Mod, OldVsn, Extra) -> sys:resume(Pid)
%% and release_handler_1:get_proc_state/1 pattern-matches sys:get_status(Pid)
%% as exactly `{status, _, {module, _}, [_, State, _, _, _]}` with
%% `State :: running | suspended` (lib/sasl/src/release_handler_1.erl:661-671).
%%
%% A one-element-off list or a wrong SysState atom fails the relup past
%% point_of_no_return, leaving a node half-upgraded (design §5.1, highest risk).
%% So this driver asserts the EXACT shape, the running->suspended->running
%% transition, and that the right-arity code_change callback fired with the
%% (OldVsn, Extra) it was handed.
%%
%% run/0 returns:
%%   {pass, [{gen_server, GS_Status}, {gen_statem, ST_Status}, {supervisor, SV_Status}]}
%% where each *_Status is the raw sys:get_status/1 reply captured while RUNNING,
%% so the Rust harness can additionally differential the literal term shape.
%% Any assertion failure crashes with a badmatch naming the failed step.
-module(r2_sys_chain_driver).
-export([run/0]).

%% Each leg leaves its behaviour process linked + parked in receive; the
%% driver's normal exit at run/0's end propagates a `normal` exit that reaps
%% them (this is the clean OTP teardown -- a parked, linked child dies with its
%% parent). We deliberately do NOT `exit(Pid, kill)` per leg: on DREAM that
%% currently mis-routes a `killed` signal onto the NEXT spawned process (it dies
%% with reason `killed` on its first gen call), a real exit-signal / async-unlink
%% substrate divergence from C BEAM. It is orthogonal to R2's sys-chain fidelity
%% (which this driver proves end-to-end) and is filed separately for follow-up,
%% not gold-plated into this chunk. See the R2 status note in
%% docs/design/distribution/release-handling-and-dist-applications.md.
run() ->
    GSStatus = drive_gen_server(),
    STStatus = drive_gen_statem(),
    SVStatus = drive_supervisor(),
    {pass, [{gen_server, GSStatus},
            {gen_statem, STStatus},
            {supervisor, SVStatus}]}.

%% -------------------------------------------------------------------------
%% gen_server leg -- code_change/3 (arity 3)
%% -------------------------------------------------------------------------
drive_gen_server() ->
    {ok, Pid} = r2_sys_gen_server:start_link(),
    ok = r2_sys_gen_server:increment(Pid),
    ok = r2_sys_gen_server:increment(Pid),
    {2, none} = r2_sys_gen_server:get(Pid),

    %% get_status while RUNNING: exact 5-element shape, SysState = running.
    RunStatus = sys:get_status(Pid),
    {status, P0, {module, _Mod}, [_PD0, running, _Par0, _Dbg0, _Misc0]} = RunStatus,
    true = (P0 =:= Pid),

    %% suspend -> get_status shows suspended (same 5-element shape).
    ok = sys:suspend(Pid),
    {status, _, {module, _}, [_, suspended, _, _, _]} = sys:get_status(Pid),

    %% change_code while suspended -> gen_server routes to code_change/3.
    %% Extra is the relup `Extra` term; OldVsn is the prior module version.
    ok = sys:change_code(Pid, r2_sys_gen_server, "0.1.0", {extra, gs}),

    %% resume -> get_status shows running again.
    ok = sys:resume(Pid),
    {status, _, {module, _}, [_, running, _, _, _]} = sys:get_status(Pid),

    %% The code_change/3 callback recorded {OldVsn, Extra} into its state.
    %% sys:get_state/1 strips the {ok, _} -> the callback module state.
    {2, {"0.1.0", {extra, gs}}} = sys:get_state(Pid),

    RunStatus.

%% -------------------------------------------------------------------------
%% gen_statem leg -- code_change/4 (arity 4)
%% -------------------------------------------------------------------------
drive_gen_statem() ->
    {ok, Pid} = r2_sys_gen_statem:start_link(),
    ok = r2_sys_gen_statem:increment(Pid),
    ok = r2_sys_gen_statem:increment(Pid),
    {2, none} = r2_sys_gen_statem:get(Pid),

    RunStatus = sys:get_status(Pid),
    {status, P0, {module, _Mod}, [_PD0, running, _Par0, _Dbg0, _Misc0]} = RunStatus,
    true = (P0 =:= Pid),

    ok = sys:suspend(Pid),
    {status, _, {module, _}, [_, suspended, _, _, _]} = sys:get_status(Pid),

    %% change_code while suspended -> gen_statem routes to code_change/4.
    ok = sys:change_code(Pid, r2_sys_gen_statem, "0.1.0", {extra, st}),

    ok = sys:resume(Pid),
    {status, _, {module, _}, [_, running, _, _, _]} = sys:get_status(Pid),

    %% gen_statem state is {State, Data}; code_change/4 recorded into Data.
    {running, {2, {"0.1.0", {extra, st}}}} = sys:get_state(Pid),

    RunStatus.

%% -------------------------------------------------------------------------
%% supervisor leg -- supervisor:code_change/3 (re-runs init/1, diffs specs)
%% -------------------------------------------------------------------------
drive_supervisor() ->
    {ok, Pid} = r2_sys_supervisor:start_link(),
    [{child, ChildPid, worker, _Mods}] = supervisor:which_children(Pid),
    true = is_pid(ChildPid),

    RunStatus = sys:get_status(Pid),
    {status, P0, {module, _Mod}, [_PD0, running, _Par0, _Dbg0, _Misc0]} = RunStatus,
    true = (P0 =:= Pid),

    ok = sys:suspend(Pid),
    {status, _, {module, _}, [_, suspended, _, _, _]} = sys:get_status(Pid),

    %% change_code on a supervisor -> supervisor:code_change/3 re-invokes the
    %% callback module init/1 and diffs child specs. Unchanged spec -> ok.
    ok = sys:change_code(Pid, r2_sys_supervisor, "0.1.0", []),

    ok = sys:resume(Pid),
    {status, _, {module, _}, [_, running, _, _, _]} = sys:get_status(Pid),

    %% After code_change the supervisor still supervises the same child id.
    [{child, _, worker, _}] = supervisor:which_children(Pid),

    RunStatus.
