%% Internal BEAM grain actor runtime loop, schema upcast, branch fold, and passivation driver.
%%
%% Loaded lazily by `dreamvm_grain` so user-facing `dreamvm_grain` exports only its public API.
-module('__dreamvm_grain_host').

-export([
    '__actor_boot__'/1,
    execute_envelope/5,
    upcast_state_chain/4,
    upcast_entry_chain/4
]).

%% ============================================================================
%% Actor Boot, Schema Upcast, Branch Merge, Replay, & Turn Loop
%% ============================================================================

'__actor_boot__'(InitToken) ->
    case '__dreamvm_host':'__actor_claim_boot__'(InitToken) of
        {error, _Reason} ->
            ok;
        {ok,
            {Module, IdTerm, ReentrancyMode, TargetSchema, RestoredSpec, BranchesSpec,
                ReplayTurns}} ->
            ensure_module_load_attempted(Module),
            case
                boot_activate_and_replay(
                    InitToken,
                    Module,
                    IdTerm,
                    TargetSchema,
                    RestoredSpec,
                    BranchesSpec,
                    ReplayTurns
                )
            of
                ok ->
                    %% `stop`: the activation was aborted while it booted.
                    case '__dreamvm_host':'__actor_mark_ready__'(InitToken) of
                        ok -> actor_loop(InitToken, Module, ReentrancyMode);
                        stop -> ok
                    end;
                {error, FailReason} ->
                    _ = '__dreamvm_host':'__actor_fail_boot__'(InitToken, FailReason),
                    ok
            end
    end.

%% Best-effort code load: a failed load stays `ok` here. The boot callbacks
%% invoked next surface the real failure when the module is actually needed.
ensure_module_load_attempted(Module) ->
    case erlang:module_loaded(Module) of
        true ->
            ok;
        false ->
            case erlang:function_exported(code, ensure_loaded, 1) of
                true ->
                    _ = (catch code:ensure_loaded(Module)),
                    ok;
                false ->
                    ok
            end
    end.

await_io({wait_io, OpId}) ->
    receive
        {'$dreamvm_grain_io', OpId, Result} -> Result
    end;
await_io(Immediate) ->
    Immediate.

boot_activate_and_replay(
    InitToken, Module, IdTerm, TargetSchema, RestoredSpec, BranchesSpec, ReplayTurns
) ->
    case restore_and_activate_one(Module, IdTerm, TargetSchema, RestoredSpec) of
        {error, _} = Err ->
            Err;
        {ok, BaseState} ->
            ok = '__dreamvm_host':'__actor_init_state__'(InitToken, BaseState),
            case replay_committed_turns(InitToken, Module, TargetSchema, ReplayTurns) of
                ok when BranchesSpec =:= [] ->
                    ok;
                ok ->
                    %% Branches merge into the fully recovered main copy, so the merged
                    %% snapshot covers every journal turn it prunes.
                    Folded = fold_branches(
                        InitToken,
                        Module,
                        IdTerm,
                        TargetSchema,
                        dreamvm_grain:state(),
                        BranchesSpec,
                        []
                    ),
                    await_io('__dreamvm_host':'__actor_finish_merge__'(InitToken, Folded));
                {error, _} = RErr ->
                    RErr
            end
    end.

restore_and_activate_one(Module, IdTerm, _TargetSchema, fresh) ->
    invoke_activate(Module, IdTerm, fresh);
restore_and_activate_one(Module, IdTerm, TargetSchema, {raw_snapshot, SnapSchema, SnapTerm}) ->
    case upcast_state_chain(Module, SnapSchema, TargetSchema, SnapTerm) of
        {ok, UpcastedState} ->
            invoke_activate(Module, IdTerm, {snapshot, UpcastedState});
        {error, _} = Err ->
            Err
    end.

invoke_activate(Module, IdTerm, RestoredArg) ->
    try Module:activate(IdTerm, RestoredArg) of
        {ok, State} -> {ok, State};
        {error, Reason} -> {error, Reason};
        Other -> {error, {bad_activate_return, Other}}
    catch
        Class:Reason:_Stack ->
            {error, {activate_exception, Class, Reason}}
    end.

upcast_state_chain(_Module, Schema, TargetSchema, State) when Schema =:= TargetSchema ->
    {ok, State};
upcast_state_chain(_Module, Schema, TargetSchema, _State) when Schema > TargetSchema ->
    {error, {newer_schema, Schema, TargetSchema}};
upcast_state_chain(Module, Schema, TargetSchema, State) ->
    case erlang:function_exported(Module, upcast, 2) of
        false ->
            {error, {missing_upcast, Schema, TargetSchema}};
        true ->
            try Module:upcast(Schema, State) of
                {ok, NextState} ->
                    upcast_state_chain(Module, Schema + 1, TargetSchema, NextState);
                {error, Reason} ->
                    {error, Reason};
                Other ->
                    {error, {bad_upcast_return, Other}}
            catch
                Class:Reason:_Stack ->
                    {error, {upcast_exception, Class, Reason}}
            end
    end.

upcast_entry_chain(_Module, Schema, TargetSchema, Entry) when Schema =:= TargetSchema ->
    {ok, Entry};
upcast_entry_chain(_Module, Schema, TargetSchema, _Entry) when Schema > TargetSchema ->
    {error, {newer_schema, Schema, TargetSchema}};
upcast_entry_chain(Module, Schema, TargetSchema, Entry) ->
    case erlang:function_exported(Module, upcast_entry, 2) of
        false ->
            {error, {missing_journal_upcast, Schema, TargetSchema}};
        true ->
            try Module:upcast_entry(Schema, Entry) of
                {ok, NextEntry} ->
                    upcast_entry_chain(Module, Schema + 1, TargetSchema, NextEntry);
                {error, Reason} ->
                    {error, Reason};
                Other ->
                    {error, {bad_upcast_entry_return, Other}}
            catch
                Class:Reason:_Stack ->
                    {error, {upcast_entry_exception, Class, Reason}}
            end
    end.

%% Fold each stored branch into the main copy's state with `merge/3`: `{ok, Winner, BranchIds}`
%% with the IDs of the folded branches, or the first error.
fold_branches(
    _InitToken, _Module, _IdTerm, _TargetSchema, WinnerState, [], MergedIdsAcc
) ->
    {ok, WinnerState, lists:reverse(MergedIdsAcc)};
fold_branches(
    InitToken,
    Module,
    IdTerm,
    TargetSchema,
    WinnerState,
    [{BranchIdBin, BranchRestored, BranchTurns, BranchMeta} | Rest],
    MergedIdsAcc
) ->
    case erlang:function_exported(Module, merge, 3) of
        false ->
            {error, missing_merge_handler};
        true ->
            case
                restore_branch(InitToken, Module, IdTerm, TargetSchema, BranchRestored, BranchTurns)
            of
                {error, _} = FErr ->
                    FErr;
                {ok, FoldedBranchState} ->
                    try Module:merge(WinnerState, FoldedBranchState, BranchMeta) of
                        {ok, NextWinner} ->
                            fold_branches(
                                InitToken,
                                Module,
                                IdTerm,
                                TargetSchema,
                                NextWinner,
                                Rest,
                                [BranchIdBin | MergedIdsAcc]
                            );
                        {error, Reason} ->
                            {error, Reason};
                        Other ->
                            {error, {bad_merge_return, Other}}
                    catch
                        Class:Reason:_Stack ->
                            {error, {merge_exception, Class, Reason}}
                    end
            end
    end.

restore_branch(InitToken, Module, IdTerm, TargetSchema, BranchRestored, BranchTurns) ->
    case restore_and_activate_one(Module, IdTerm, TargetSchema, BranchRestored) of
        {ok, BranchBase} ->
            fold_branch_turns(InitToken, Module, TargetSchema, BranchBase, BranchTurns);
        {error, _} = Err ->
            Err
    end.

fold_branch_turns(_InitToken, _Module, _TargetSchema, CurState, []) ->
    {ok, CurState};
fold_branch_turns(
    InitToken,
    Module,
    TargetSchema,
    CurState,
    [{TurnSeq, EntrySchema, KindAtom, RawPayload, Effects} | Rest]
) ->
    case upcast_turn_payload(Module, KindAtom, EntrySchema, TargetSchema, RawPayload) of
        {error, _} = Err ->
            Err;
        {ok, Payload} ->
            ok = '__dreamvm_host':'__actor_init_state__'(InitToken, CurState),
            ok = '__dreamvm_host':'__actor_set_branch_replay__'(InitToken, TurnSeq, Effects),
            case replay_turn_callback(Module, KindAtom, Payload, CurState) of
                {reply_with_state, _Rep, S1} ->
                    fold_branch_turns(InitToken, Module, TargetSchema, S1, Rest);
                {noreply_with_state, S1} ->
                    fold_branch_turns(InitToken, Module, TargetSchema, S1, Rest);
                {reply_keep_state, _Rep} ->
                    S1 = dreamvm_grain:state(),
                    fold_branch_turns(InitToken, Module, TargetSchema, S1, Rest);
                noreply_keep_state ->
                    S1 = dreamvm_grain:state(),
                    fold_branch_turns(InitToken, Module, TargetSchema, S1, Rest);
                {turn_error, Reason} ->
                    {error, Reason}
            end
    end.

replay_committed_turns(_InitToken, _Module, _TargetSchema, []) ->
    ok;
replay_committed_turns(
    InitToken,
    Module,
    TargetSchema,
    [{TurnSeq, EntrySchema, KindAtom, RawPayload} | Rest]
) ->
    case upcast_turn_payload(Module, KindAtom, EntrySchema, TargetSchema, RawPayload) of
        {error, _} = Err ->
            Err;
        {ok, Payload} ->
            {ok, CurState} = '__dreamvm_host':'__actor_begin_replay_turn__'(InitToken, TurnSeq),
            Finished =
                case replay_turn_callback(Module, KindAtom, Payload, CurState) of
                    {reply_with_state, Rep, NewState} ->
                        '__dreamvm_host':'__actor_finish_replay_turn__'(
                            InitToken, with_state, NewState, {reply, Rep}
                        );
                    {noreply_with_state, NewState} ->
                        '__dreamvm_host':'__actor_finish_replay_turn__'(
                            InitToken, with_state, NewState, noreply
                        );
                    {reply_keep_state, Rep} ->
                        '__dreamvm_host':'__actor_finish_replay_turn__'(
                            InitToken, keep_state, none, {reply, Rep}
                        );
                    noreply_keep_state ->
                        '__dreamvm_host':'__actor_finish_replay_turn__'(
                            InitToken, keep_state, none, noreply
                        );
                    {turn_error, Reason} ->
                        %% An interrupted turn that fails now aborts; a committed one cannot.
                        case
                            '__dreamvm_host':'__actor_finish_replay_turn__'(
                                InitToken, turn_error, none, Reason
                            )
                        of
                            failed -> {error, Reason};
                            Aborted -> Aborted
                        end
                end,
            case Finished of
                ok -> replay_committed_turns(InitToken, Module, TargetSchema, Rest);
                {error, _} = E -> E
            end
    end.

%% A reminder turn's schema covers its payload, not the reminder map around it.
upcast_turn_payload(Module, reminder, Schema, TargetSchema, #{payload := Payload} = Reminder) ->
    case upcast_entry_chain(Module, Schema, TargetSchema, Payload) of
        {ok, UpPayload} -> {ok, Reminder#{payload := UpPayload}};
        {error, _} = Err -> Err
    end;
upcast_turn_payload(Module, _KindAtom, Schema, TargetSchema, Payload) ->
    upcast_entry_chain(Module, Schema, TargetSchema, Payload).

%% A replayed callback that raises fails its turn with the exception.
replay_turn_callback(Module, KindAtom, Payload, State) ->
    try
        invoke_turn_callback(Module, KindAtom, Payload, replay, State)
    catch
        Class:Reason:_Stack ->
            {turn_error, {callback_exception, Class, Reason}}
    end.

actor_loop(InitToken, Module, ReentrancyMode) ->
    receive
        {'$dreamvm_grain_env', ChainId, EnvId} ->
            case execute_envelope(InitToken, Module, ReentrancyMode, ChainId, EnvId) of
                continue ->
                    actor_loop(InitToken, Module, ReentrancyMode);
                passivate_now ->
                    case try_run_passivate(InitToken, Module, true, 0, 0) of
                        continue -> actor_loop(InitToken, Module, ReentrancyMode);
                        stop -> ok
                    end;
                stop ->
                    ok;
                stop_zombie ->
                    ok
            end;
        %% Only this top-level receive takes a merge, so it runs between turns.
        {'$dreamvm_grain_merge', EnvId} ->
            case run_live_merge(InitToken, Module, EnvId) of
                continue -> actor_loop(InitToken, Module, ReentrancyMode);
                stop -> ok
            end;
        {'$dreamvm_grain_ctrl', evict_zombie} ->
            ok;
        {'$dreamvm_grain_ctrl', {passivate, Force, NowMonoMs, DoneToken}} ->
            case try_run_passivate(InitToken, Module, Force, NowMonoMs, DoneToken) of
                continue -> actor_loop(InitToken, Module, ReentrancyMode);
                stop -> ok
            end;
        {'$dreamvm_grain_ctrl', {freeze_handoff, HandoffToken}} ->
            DrainedEnvIds = drain_mailbox_envs([]),
            case
                '__dreamvm_host':'__actor_complete_handoff_freeze__'(
                    InitToken, HandoffToken, DrainedEnvIds
                )
            of
                %% No move waits on this freeze, or the state could not be prepared for
                %% it: the grain keeps serving.
                keep_running -> actor_loop(InitToken, Module, ReentrancyMode);
                _ -> ok
            end
    end.

%% Merge the stored branches into the running main copy. A failed merge leaves its state and
%% the stored branches as they were; one whose branch changed while it folded starts over.
run_live_merge(InitToken, Module, EnvId) ->
    case '__dreamvm_host':'__actor_begin_merge__'(InitToken, EnvId) of
        {merge, IdTerm, TargetSchema, BranchesSpec, MainState} ->
            Folded = fold_branches(
                InitToken, Module, IdTerm, TargetSchema, MainState, BranchesSpec, []
            ),
            case await_io('__dreamvm_host':'__actor_finish_merge__'(InitToken, Folded)) of
                retry -> run_live_merge(InitToken, Module, EnvId);
                stop_zombie -> stop;
                _ -> continue
            end;
        skip ->
            continue;
        stop_zombie ->
            stop
    end.

execute_envelope(InitToken, Module, ReentrancyMode, ChainId, EnvId) ->
    case await_io('__dreamvm_host':'__actor_begin_turn__'(InitToken, EnvId)) of
        skip ->
            continue;
        stop_zombie ->
            stop;
        {enter_branch, IdTerm, TargetSchema, BranchRestored, BranchTurns} ->
            %% The main copy's node is in the minority: its branch turns run on the branch.
            Entered = restore_branch(
                InitToken, Module, IdTerm, TargetSchema, BranchRestored, BranchTurns
            ),
            case '__dreamvm_host':'__actor_enter_branch__'(InitToken, EnvId, Entered) of
                retry -> execute_envelope(InitToken, Module, ReentrancyMode, ChainId, EnvId);
                skip -> continue
            end;
        {run, KindAtom, PayloadTerm, FromTerm, CurStateTerm, _ActiveChains} ->
            try invoke_turn_callback(Module, KindAtom, PayloadTerm, FromTerm, CurStateTerm) of
                {reply_with_state, Reply, NewState} ->
                    await_io(
                        '__dreamvm_host':'__actor_commit_turn__'(
                            InitToken, EnvId, reply_with_state, Reply, NewState
                        )
                    );
                {reply_keep_state, Reply} ->
                    await_io(
                        '__dreamvm_host':'__actor_commit_turn__'(
                            InitToken, EnvId, reply_keep_state, Reply, none
                        )
                    );
                {noreply_with_state, NewState} ->
                    await_io(
                        '__dreamvm_host':'__actor_commit_turn__'(
                            InitToken, EnvId, noreply_with_state, ok, NewState
                        )
                    );
                noreply_keep_state ->
                    await_io(
                        '__dreamvm_host':'__actor_commit_turn__'(
                            InitToken, EnvId, noreply_keep_state, ok, none
                        )
                    );
                {turn_error, Reason} ->
                    await_io(
                        '__dreamvm_host':'__actor_commit_turn__'(
                            InitToken, EnvId, turn_error, Reason, none
                        )
                    )
            catch
                exit:{grain_zombie_killed, _} ->
                    stop;
                Class:Reason:_Stack ->
                    await_io(
                        '__dreamvm_host':'__actor_commit_turn__'(
                            InitToken, EnvId, turn_error, {callback_exception, Class, Reason}, none
                        )
                    )
            end
    end.

invoke_turn_callback(Module, call, Req, From, State) ->
    normalize_callback_result(Module, Module:handle_call(Req, From, State));
invoke_turn_callback(Module, cast, Msg, _From, State) ->
    case erlang:function_exported(Module, handle_cast, 2) of
        true -> normalize_callback_result(Module, Module:handle_cast(Msg, State));
        false -> noreply_keep_state
    end;
invoke_turn_callback(Module, reminder, RemMap, _From, State) ->
    case erlang:function_exported(Module, handle_reminder, 2) of
        true -> normalize_callback_result(Module, Module:handle_reminder(RemMap, State));
        false -> noreply_keep_state
    end.

%% Without a continuation handler the turn fails before the outbound call is made.
normalize_callback_result(Module, {call_and_continue, Target, OutReq, Timeout, Tag}) ->
    case erlang:function_exported(Module, handle_continue, 2) of
        true ->
            OutRes = dreamvm_grain:call(Target, OutReq, Timeout),
            LatestState = dreamvm_grain:state(),
            normalize_callback_result(Module, Module:handle_continue({Tag, OutRes}, LatestState));
        false ->
            {turn_error, missing_handle_continue}
    end;
normalize_callback_result(_Module, {reply, Reply, NewState}) ->
    {reply_with_state, Reply, NewState};
normalize_callback_result(_Module, {reply, Reply}) ->
    {reply_keep_state, Reply};
normalize_callback_result(_Module, {noreply, NewState}) ->
    {noreply_with_state, NewState};
normalize_callback_result(_Module, {ok, NewState}) ->
    {noreply_with_state, NewState};
normalize_callback_result(_Module, noreply) ->
    noreply_keep_state;
normalize_callback_result(_Module, ok) ->
    noreply_keep_state;
normalize_callback_result(_Module, {error, Reason}) ->
    {turn_error, Reason};
normalize_callback_result(_Module, Other) ->
    {turn_error, {bad_return_value, Other}}.

try_run_passivate(InitToken, Module, Force, NowMonoMs, DoneToken) ->
    case
        '__dreamvm_host':'__actor_check_idle_passivate__'(
            InitToken, Force, NowMonoMs, DoneToken
        )
    of
        not_idle ->
            continue;
        {freeze_ok, CurState} ->
            Outcome =
                case erlang:function_exported(Module, passivate, 1) of
                    true ->
                        try Module:passivate(CurState) of
                            ok -> {ok, CurState};
                            {ok, S1} -> {ok, S1};
                            {error, Reason} -> {error, Reason};
                            Other -> {error, {bad_return_value, Other}}
                        catch
                            Class:Reason:_Stack -> {error, {callback_exception, Class, Reason}}
                        end;
                    false ->
                        {ok, CurState}
                end,
            DrainedEnvIds = drain_mailbox_envs([]),
            case
                await_io(
                    '__dreamvm_host':'__actor_finalize_passivate__'(
                        InitToken, Outcome, DrainedEnvIds, DoneToken
                    )
                )
            of
                %% passivate/1 failed or the snapshot write did: the grain keeps serving its
                %% unsaved state.
                keep_running -> continue;
                _ -> stop
            end
    end.

drain_mailbox_envs(Acc) ->
    receive
        {'$dreamvm_grain_env', _ChainId, EnvId} ->
            drain_mailbox_envs([EnvId | Acc])
    after 0 ->
        lists:reverse(Acc)
    end.
