%% purge_live_frame: soft_purge / check_process_code live-frame correctness
%% oracle (ADR 0016 and
%% docs/design/observability/observability-o4-introspection.md).
%%
%% This covers the live-frame rule used by rolling code reload. After a hot
%% reload demotes the current generation to `old`, a process still parked with a
%% live frame in the old instance must keep `code:soft_purge/1` from succeeding:
%% OTP's contract (verified on the pinned OTP 29.0.5) is
%%
%%   code:soft_purge(Mod) -> false   while any process holds a live old frame
%%   code:soft_purge(Mod) -> true    once no process does (old generation dropped)
%%
%% A `spawn_intent` proxy can return `true` while a long-running process still
%% holds old-code frames, dropping the old generation under live code. DREAM
%% instead uses a
%% per-process `is_CP` frame scan, the analogue of OTP's
%% `check_process_code`, so soft_purge refuses while a frame is live.
%%
%% The scenario is staged by the Rust oracle
%% (`crates/dreamvm-sched/tests/purge_live_frame_oracle.rs`), which has the
%% scheduler + code-server handles to load the two generations deterministically.
%% This module supplies:
%%
%%   - `bootstrap/0`: spawns `worker/0` via the BEAM `spawn/3` so the worker
%%     resolves THIS module from the scheduler's dispatch table (the same `Arc`
%%     the code server holds as `curr`, demoted to `old` on the later reload);
%%     a worker spawned this way holds frames into that exact generation, which
%%     is what makes the `Arc::ptr_eq` "into the OLD instance" scan meaningful.
%%     `bootstrap/0` then exits normally (its own frames go away), leaving the
%%     worker as the sole holder of old-instance frames after the reload. The
%%     worker registers itself as `purge_live_frame_worker` so the Rust harness
%%     can find + release it.
%%   - `bootstrap_many/0`: starts twelve holders so hard-purge coverage crosses
%%     OTP's ten-outstanding-kill bound and proves a second batch is reaped
%%     before the purge returns.
%%   - `worker/0` -> `park/0`: the parked process; while suspended it holds two
%%     live continuation pointers into this module (`worker/0` + `park/0`).
%%   - `check/1`: calls `code:soft_purge(Mod)` and exits with the boolean
%%     verdict, exercising the real BIF dispatch and purge orchestrator.
%%   - `check_trap_exit/1`: enables `trap_exit`, calls the same soft purge, and
%%     proves a direct abnormal exit queued behind its barrier becomes an
%%     `{'EXIT', ...}` mailbox message before the post-purge code runs.
%%   - `check_cpc/2`: calls `erlang:check_process_code(Pid, Mod)` against a
%%     target pid and exits with the boolean verdict, proving the BIF detects a
%%     process holding a live frame in the old instance.
%%   - `stop/1`: releases one holder through an ordinary BEAM send so the
%%     selected CPC oracle can prove `true` converges to `false` after the exact
%%     old-frame owner retires without publishing a synthetic test signal.
%%   - `do_purge/1`: calls `code:purge(Mod)` and exits with the boolean verdict
%%     (`true` iff a process holding old code was killed).
%%   - `bootstrap_self_purger/0`: starts `self_purger/0` through the module
%%     registry before reload. After its generation becomes old, the harness
%%     tells it to purge its own module and verifies that hard purge kills the
%%     caller too.
-module(purge_live_frame).
-export([bootstrap/0, bootstrap_many/0, anonymous_worker/0,
         bootstrap_self_purger/0, self_purger/0, worker/0, park/0,
         check/1, check_trap_exit/1, check_cpc/2, stop/1, do_purge/1, internal_purge_rejections/0]).

%% Spawn the parked worker through the BEAM spawn path, then exit normally.
bootstrap() ->
    _Worker = spawn(?MODULE, worker, []),
    ok.

%% Twelve old-code holders cross OTP's ten-outstanding-kill boundary. One is
%% registered for the ordinary holder lookup; the others are discovered by pid
%% in the scheduler harness.
bootstrap_many() ->
    _Worker = spawn(?MODULE, worker, []),
    spawn_anonymous(11).

spawn_anonymous(0) ->
    ok;
spawn_anonymous(N) ->
    _Worker = spawn(?MODULE, anonymous_worker, []),
    spawn_anonymous(N - 1).

anonymous_worker() ->
    park().

bootstrap_self_purger() ->
    _Purger = spawn(?MODULE, self_purger, []),
    ok.

self_purger() ->
    register(purge_live_frame_self_purger, self()),
    receive
        purge ->
            Result = code:purge(?MODULE),
            %% Staying alive after the call gives the queued untrappable kill a
            %% scheduling boundary to drain. A broken purge waits here forever.
            receive
                stop -> Result
            end
    end.

%% Register so the harness can find + release us, then descend a (non-tail)
%% frame and park. The live `worker/0` continuation plus the parked `park/0`
%% frame are both into this module's instance.
worker() ->
    register(purge_live_frame_worker, self()),
    _ = park(),
    ok.

park() ->
    receive
        stop -> stopped
    end.

%% Run `code:soft_purge/1` and exit with its boolean verdict.
check(Mod) ->
    code:soft_purge(Mod).

%% Keep the EXIT conversion observable in the return value. The zero-timeout
%% receive runs after the purge barrier; `trapped_false` therefore proves both
%% that the old-frame scan completed false and that the queued direct exit was
%% converted into its ordinary trap_exit mailbox form first.
check_trap_exit(Mod) ->
    process_flag(trap_exit, true),
    case code:soft_purge(Mod) of
        false ->
            receive
                {'EXIT', _From, boom} -> trapped_false
            after 0 ->
                missing_exit
            end;
        true ->
            unexpected_true
    end.

%% Run `erlang:check_process_code(Pid, Mod)` and exit with its boolean verdict.
%% Wrapped in a local `id/1` so the BIF call is a NON-TAIL call (an argument to
%% `id`), forcing the intercept to resume into a real caller frame rather than
%% the top-level tail-return sentinel. (`R = Call, R.` is folded back to a tail
%% call by the compiler; an argument position is not.)
check_cpc(Pid, Mod) ->
    id(erlang:check_process_code(Pid, Mod)).

%% Release a parked holder through the real send BIF.
stop(Pid) ->
    Pid ! stop.

%% Run `code:purge/1` and exit with its boolean verdict (`true` iff a process
%% holding old code was killed). Non-tail for the same reason as `check_cpc/2`.
do_purge(Mod) ->
    id(code:purge(Mod)).

%% Identity wrapper -- forces the wrapped call out of tail position.
id(X) ->
    X.

%% The emulator admits this primitive only for its privileged code purger.
%% Ordinary callers receive notsup before module or operation validation.
internal_purge_rejections() ->
    Valid = try erts_internal:purge_module(?MODULE, prepare) of
        _ -> false
    catch error:notsup -> true
    end,
    Invalid = try erts_internal:purge_module(42, invalid_operation) of
        _ -> false
    catch error:notsup -> true
    end,
    {Valid, Invalid}.
