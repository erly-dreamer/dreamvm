%% `-behaviour(dreamvm_grain)`: VM-native durable virtual actors for Erlang and Elixir.
%%
%% Each active grain executes inside a real BEAM actor (`self()`, links, monitors,
%% `process_info`, reductions, and `OriginAlloc` accounting) coordinated by the host
%% `GrainHost` directory, epoch-fenced storage, consistent-hash arbiter, and
%% `DREAM_GRAIN_SNAP_V1` dual-lane snapshot packer.
-module(dreamvm_grain).

-export([
    register_type/1,
    register_type/2,
    call/2,
    call/3,
    cast/2,
    state/0,
    put_state/1,
    persist/0,
    persist/1,
    effect/2,
    schedule_reminder/3,
    cancel_reminder/1,
    passivate/0,
    drain/1,
    rewrite/1,
    info/0,
    info/1
]).

%% Internal runtime entrypoints and BIF stubs replaced by `CoreBifRegistry`.
-export([
    '__actor_boot__'/1,
    '__bif_register_type__'/3,
    '__bif_pre_outbound_call__'/0,
    '__bif_dispatch_call__'/4,
    '__bif_dispatch_cast__'/2,
    '__bif_state__'/0,
    '__bif_put_state__'/1,
    '__bif_persist__'/1,
    '__bif_try_replay_effect__'/1,
    '__bif_record_effect__'/1,
    '__bif_leave_effect__'/0,
    '__bif_schedule_reminder__'/3,
    '__bif_cancel_reminder__'/1,
    '__bif_request_passivate__'/0,
    '__bif_drain__'/2,
    '__bif_rewrite_page__'/2,
    '__bif_rewrite_commit_item__'/5,
    '__bif_rewrite_release__'/2,
    '__bif_info_0__'/0,
    '__bif_info_1__'/1,
    '__actor_claim_boot__'/1,
    '__actor_fail_boot__'/2,
    '__actor_set_branch_replay__'/3,
    '__actor_begin_merge__'/2,
    '__actor_finish_merge__'/2,
    '__actor_init_state__'/2,
    '__actor_enter_branch__'/3,
    '__actor_begin_replay_turn__'/2,
    '__actor_finish_replay_turn__'/4,
    '__actor_mark_ready__'/1,
    '__actor_begin_turn__'/2,
    '__actor_commit_turn__'/5,
    '__actor_check_idle_passivate__'/4,
    '__actor_finalize_passivate__'/4,
    '__actor_complete_handoff_freeze__'/3
]).

-type grain_key() :: {atom(), term()}.
-type restored_state() :: fresh | {snapshot, term()}.
-type call_reply() ::
    {reply, term()}
    | {reply, term(), term()}
    | noreply
    | {noreply, term()}
    | {call_and_continue, grain_key(), term(), timeout(), term()}
    | {error, term()}.

-callback activate(Id :: term(), Restored :: restored_state()) ->
    {ok, State :: term()} | {error, Reason :: term()}.

-callback handle_call(Req :: term(), From :: term(), State :: term()) ->
    call_reply().

-callback handle_cast(Msg :: term(), State :: term()) ->
    noreply
    | {noreply, NewState :: term()}
    | ok
    | {ok, NewState :: term()}
    | {call_and_continue, grain_key(), term(), timeout(), term()}.

-callback handle_reminder(Reminder :: map(), State :: term()) ->
    noreply
    | {noreply, NewState :: term()}
    | ok
    | {ok, NewState :: term()}
    | {error, Reason :: term()}.

-callback handle_continue(ContinueArg :: {term(), term()}, LatestState :: term()) ->
    call_reply().

%% `{error, Reason}` or a raise cancels the passivation: the grain keeps running.
-callback passivate(State :: term()) ->
    ok | {ok, FinalState :: term()} | {error, Reason :: term()}.

-callback upcast(FromSchema :: pos_integer(), OldState :: term()) ->
    {ok, NextState :: term()} | {error, Reason :: term()}.

-callback upcast_entry(FromSchema :: pos_integer(), OldEntry :: term()) ->
    {ok, NextEntry :: term()} | {error, Reason :: term()}.

-callback merge(WinnerState :: term(), BranchState :: term(), BranchMeta :: map()) ->
    {ok, MergedState :: term()} | {error, Reason :: term()}.

-optional_callbacks([
    handle_cast/2,
    handle_reminder/2,
    handle_continue/2,
    passivate/1,
    upcast/2,
    upcast_entry/2,
    merge/3
]).

%% ============================================================================
%% Public Client & Handler Context API
%% ============================================================================

register_type(GrainType) when is_atom(GrainType) ->
    register_type(GrainType, #{});
register_type(_Other) ->
    erlang:error(badarg).

register_type(GrainType, Opts0) when is_atom(GrainType), is_map(Opts0) ->
    Mod0 = maps:get(module, Opts0, GrainType),
    case is_atom(Mod0) of
        false ->
            erlang:error(badarg);
        true ->
            ensure_module_available(Mod0),
            BaseOpts =
                case erlang:function_exported(Mod0, '__grain_options__', 0) of
                    true ->
                        case Mod0:'__grain_options__'() of
                            M when is_map(M) -> M;
                            _ -> #{}
                        end;
                    false ->
                        #{}
                end,
            Opts = maps:merge(BaseOpts, Opts0),
            Module = maps:get(module, Opts, Mod0),
            ensure_module_available(Module),
            case maps:get(partition, Opts, consistency) of
                availability ->
                    case erlang:function_exported(Module, merge, 3) of
                        true -> '__bif_register_type__'(GrainType, Module, Opts);
                        false -> {error, missing_merge_handler}
                    end;
                _ ->
                    '__bif_register_type__'(GrainType, Module, Opts)
            end
    end;
register_type(_GrainType, _Opts) ->
    erlang:error(badarg).

ensure_module_available(Module) ->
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

call(Target, Req) ->
    call(Target, Req, #{}).

call({GrainType, _Id} = Target, Req, TimeoutOrOpts) when is_atom(GrainType) ->
    case '__bif_pre_outbound_call__'() of
        {replayed, ReplayedOutcome} ->
            ReplayedOutcome;
        not_replaying ->
            ReplyRef = erlang:make_ref(),
            case '__bif_dispatch_call__'(Target, Req, TimeoutOrOpts, ReplyRef) of
                {immediate, RecordEffect, Outcome} ->
                    maybe_record_outbound_effect(RecordEffect, Outcome);
                {wait, ReplyRef, TimeoutMs, RecordEffect, WaitCtx} ->
                    Outcome = await_outbound_reply(ReplyRef, TimeoutMs, WaitCtx),
                    maybe_record_outbound_effect(RecordEffect, Outcome)
            end
    end;
call(_Target, _Req, _TimeoutOrOpts) ->
    erlang:error(badarg).

maybe_record_outbound_effect(false, Outcome) ->
    Outcome;
maybe_record_outbound_effect(true, Outcome) ->
    case '__bif_record_effect__'(Outcome) of
        ok ->
            Outcome;
        {zombie_killed, ErrTuple} ->
            erlang:exit({grain_zombie_killed, ErrTuple});
        bad_context ->
            Outcome
    end.

await_outbound_reply(ReplyRef, TimeoutMs, none) ->
    receive
        {'$dreamvm_grain_reply', ReplyRef, Outcome} ->
            Outcome
    after TimeoutMs ->
        {error, timeout}
    end;
await_outbound_reply(ReplyRef, TimeoutMs, {InitToken, Module, ReentrancyMode, ActiveChains}) ->
    StartMs = erlang:monotonic_time(millisecond),
    await_reentrant_loop(
        ReplyRef, TimeoutMs, StartMs, InitToken, Module, ReentrancyMode, ActiveChains
    ).

await_reentrant_loop(
    ReplyRef, TimeoutMs, StartMs, InitToken, Module, ReentrancyMode, ActiveChains
) ->
    RemMs = remaining_timeout(TimeoutMs, StartMs),
    case ReentrancyMode of
        none ->
            receive
                {'$dreamvm_grain_reply', ReplyRef, Outcome} ->
                    Outcome;
                {'$dreamvm_grain_ctrl', evict_zombie} ->
                    erlang:exit(normal)
            after RemMs ->
                {error, timeout}
            end;
        call_chain ->
            receive
                {'$dreamvm_grain_reply', ReplyRef, Outcome} ->
                    Outcome;
                {'$dreamvm_grain_ctrl', evict_zombie} ->
                    erlang:exit(normal);
                {'$dreamvm_grain_env', ChainId, EnvId} when is_map_key(ChainId, ActiveChains) ->
                    case execute_envelope(InitToken, Module, ReentrancyMode, ChainId, EnvId) of
                        stop ->
                            erlang:exit(normal);
                        _ ->
                            await_reentrant_loop(
                                ReplyRef,
                                TimeoutMs,
                                StartMs,
                                InitToken,
                                Module,
                                ReentrancyMode,
                                ActiveChains
                            )
                    end
            after RemMs ->
                {error, timeout}
            end;
        interleave ->
            receive
                {'$dreamvm_grain_reply', ReplyRef, Outcome} ->
                    Outcome;
                {'$dreamvm_grain_ctrl', evict_zombie} ->
                    erlang:exit(normal);
                {'$dreamvm_grain_env', ChainId, EnvId} ->
                    case execute_envelope(InitToken, Module, ReentrancyMode, ChainId, EnvId) of
                        stop ->
                            erlang:exit(normal);
                        _ ->
                            await_reentrant_loop(
                                ReplyRef,
                                TimeoutMs,
                                StartMs,
                                InitToken,
                                Module,
                                ReentrancyMode,
                                ActiveChains
                            )
                    end
            after RemMs ->
                {error, timeout}
            end
    end.

remaining_timeout(infinity, _StartMs) ->
    infinity;
remaining_timeout(TimeoutMs, StartMs) when is_integer(TimeoutMs) ->
    Elapsed = erlang:monotonic_time(millisecond) - StartMs,
    case TimeoutMs - Elapsed of
        Rem when Rem > 0 -> Rem;
        _ -> 0
    end.

cast({GrainType, _Id} = Target, Msg) when is_atom(GrainType) ->
    case '__bif_dispatch_cast__'(Target, Msg) of
        {zombie_killed, ErrTuple} ->
            erlang:exit({grain_zombie_killed, ErrTuple});
        Outcome ->
            Outcome
    end;
cast(_Target, _Msg) ->
    erlang:error(badarg).

state() ->
    case '__bif_state__'() of
        {ok, S} -> S;
        bad_context -> erlang:error({bad_grain_context, state})
    end.

put_state(NewState) ->
    case '__bif_put_state__'(NewState) of
        ok -> ok;
        bad_context -> erlang:error({bad_grain_context, put_state})
    end.

persist() ->
    do_persist(none).

persist(NewState) ->
    do_persist({some, NewState}).

do_persist(Arg) ->
    case '__bif_persist__'(Arg) of
        ok ->
            ok;
        {error, _} = Err ->
            Err;
        {zombie_killed, ErrTuple} ->
            erlang:exit({grain_zombie_killed, ErrTuple});
        bad_context ->
            erlang:error({bad_grain_context, persist})
    end.

effect(Label, Fun) when is_function(Fun, 0) ->
    case '__bif_try_replay_effect__'(Label) of
        {replayed, Value} ->
            Value;
        live ->
            %% The fun and the effects it performs form one journaled effect.
            Value =
                try
                    Fun()
                after
                    '__bif_leave_effect__'()
                end,
            case '__bif_record_effect__'(Value) of
                ok ->
                    Value;
                {zombie_killed, ErrTuple} ->
                    erlang:exit({grain_zombie_killed, ErrTuple});
                bad_context ->
                    erlang:error({bad_grain_context, effect})
            end;
        bad_context ->
            erlang:error({bad_grain_context, effect})
    end;
effect(_Label, _Fun) ->
    erlang:error(badarg).

schedule_reminder(Name, Schedule, Payload) ->
    case '__bif_schedule_reminder__'(Name, Schedule, Payload) of
        {ok, _Id} = Ok ->
            Ok;
        {error, _} = Err ->
            Err;
        {zombie_killed, ErrTuple} ->
            erlang:exit({grain_zombie_killed, ErrTuple});
        bad_context ->
            erlang:error({bad_grain_context, schedule_reminder})
    end.

cancel_reminder(ReminderId) ->
    case '__bif_cancel_reminder__'(ReminderId) of
        {ok, _Removed} = Ok ->
            Ok;
        {error, _} = Err ->
            Err;
        {zombie_killed, ErrTuple} ->
            erlang:exit({grain_zombie_killed, ErrTuple});
        bad_context ->
            erlang:error({bad_grain_context, cancel_reminder})
    end.

passivate() ->
    case '__bif_request_passivate__'() of
        ok -> ok;
        bad_context -> erlang:error({bad_grain_context, passivate})
    end.

drain(TargetNode) when is_atom(TargetNode); is_binary(TargetNode) ->
    ReplyRef = erlang:make_ref(),
    case '__bif_drain__'(TargetNode, ReplyRef) of
        {immediate, Result} ->
            Result;
        {wait, ReplyRef, TimeoutMs} ->
            receive
                {'$dreamvm_grain_reply', ReplyRef, Result} -> Result
            after TimeoutMs ->
                {error, timeout}
            end
    end;
drain(_TargetNode) ->
    erlang:error(badarg).

rewrite(GrainType) when is_atom(GrainType) ->
    rewrite_loop(GrainType, 0, 0);
rewrite(_GrainType) ->
    erlang:error(badarg).

rewrite_loop(GrainType, Cursor, AccCount) ->
    case '__bif_rewrite_page__'(GrainType, Cursor) of
        {done, AddedRustCount} ->
            {ok, AccCount + AddedRustCount};
        {batch, Module, TargetSchema, Items, NextCursor} ->
            ensure_module_available(Module),
            case rewrite_beam_batch(GrainType, Module, TargetSchema, Items, AccCount) of
                {ok, NextAcc} ->
                    case NextCursor of
                        none -> {ok, NextAcc};
                        Next when is_integer(Next) -> rewrite_loop(GrainType, Next, NextAcc)
                    end;
                {error, _} = Err ->
                    Err
            end;
        {error, _} = Err ->
            Err
    end.

rewrite_beam_batch(_GrainType, _Module, _TargetSchema, [], Acc) ->
    {ok, Acc};
rewrite_beam_batch(
    GrainType,
    Module,
    TargetSchema,
    [{RawIdBin, IdTerm, Epoch, SnapOpt, JournalItems} = Item | Rest],
    Acc
) ->
    Committed =
        case upcast_rewrite_item(Module, IdTerm, TargetSchema, SnapOpt, JournalItems) of
            {ok, UpSnapOpt, UpJournal} ->
                '__bif_rewrite_commit_item__'(GrainType, RawIdBin, Epoch, UpSnapOpt, UpJournal);
            {error, _} = UpErr ->
                UpErr
        end,
    case Committed of
        ok ->
            rewrite_beam_batch(GrainType, Module, TargetSchema, Rest, Acc + 1);
        skipped ->
            rewrite_beam_batch(GrainType, Module, TargetSchema, Rest, Acc);
        {error, _} = Err ->
            %% The batch stops here: release the records loaded for the items it never committed.
            ok = '__bif_rewrite_release__'(
                GrainType, [{Id, Ep} || {Id, _, Ep, _, _} <- [Item | Rest]]
            ),
            Err
    end.

upcast_rewrite_item(Module, IdTerm, TargetSchema, SnapOpt, JournalItems) ->
    SnapRes =
        case SnapOpt of
            none when JournalItems =:= [] ->
                {ok, none};
            none ->
                case invoke_activate(Module, IdTerm, fresh) of
                    {ok, InitState} -> {ok, {some, InitState}};
                    {error, _} = E -> E
                end;
            {some, SnapSchema, SnapTerm} ->
                case upcast_state_chain(Module, SnapSchema, TargetSchema, SnapTerm) of
                    {ok, UpState} -> {ok, {some, UpState}};
                    {error, _} = E -> E
                end
        end,
    case SnapRes of
        {error, _} = Err ->
            Err;
        {ok, UpSnapOpt} ->
            case upcast_journal_items(Module, TargetSchema, JournalItems, []) of
                {ok, UpJournal} -> {ok, UpSnapOpt, UpJournal};
                {error, _} = JErr -> JErr
            end
    end.

upcast_journal_items(_Module, _TargetSchema, [], Acc) ->
    {ok, lists:reverse(Acc)};
upcast_journal_items(
    Module, TargetSchema, [{TurnSeq, EntrySchema, EntryTerm} | Rest], Acc
) ->
    case upcast_entry_chain(Module, EntrySchema, TargetSchema, EntryTerm) of
        {ok, UpTerm} ->
            upcast_journal_items(Module, TargetSchema, Rest, [{TurnSeq, UpTerm} | Acc]);
        {error, _} = Err ->
            Err
    end.

info() ->
    '__bif_info_0__'().

info(Target) ->
    '__bif_info_1__'(Target).

%% ============================================================================
%% BEAM Grain Actor Boot, Schema Upcast, Branch Merge, Replay, & Turn Loop
%% ============================================================================

'__actor_boot__'(InitToken) ->
    case '__actor_claim_boot__'(InitToken) of
        {error, _Reason} ->
            ok;
        {ok,
            {Module, IdTerm, ReentrancyMode, TargetSchema, RestoredSpec, BranchesSpec,
                ReplayTurns}} ->
            ensure_module_available(Module),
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
                    case '__actor_mark_ready__'(InitToken) of
                        ok -> actor_loop(InitToken, Module, ReentrancyMode);
                        stop -> ok
                    end;
                {error, FailReason} ->
                    _ = '__actor_fail_boot__'(InitToken, FailReason),
                    ok
            end
    end.

boot_activate_and_replay(
    InitToken, Module, IdTerm, TargetSchema, RestoredSpec, BranchesSpec, ReplayTurns
) ->
    case restore_and_activate_one(Module, IdTerm, TargetSchema, RestoredSpec) of
        {error, _} = Err ->
            Err;
        {ok, BaseState} ->
            ok = '__actor_init_state__'(InitToken, BaseState),
            case replay_committed_turns(InitToken, Module, TargetSchema, ReplayTurns) of
                ok when BranchesSpec =:= [] ->
                    ok;
                ok ->
                    %% Branches merge into the fully recovered main copy, so the merged
                    %% snapshot covers every journal turn it prunes.
                    Folded = fold_branches(
                        InitToken, Module, IdTerm, TargetSchema, state(), BranchesSpec, []
                    ),
                    '__actor_finish_merge__'(InitToken, Folded);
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
            ok = '__actor_init_state__'(InitToken, CurState),
            ok = '__actor_set_branch_replay__'(InitToken, TurnSeq, Effects),
            case replay_turn_callback(Module, KindAtom, Payload, CurState) of
                {reply_with_state, _Rep, S1} ->
                    fold_branch_turns(InitToken, Module, TargetSchema, S1, Rest);
                {noreply_with_state, S1} ->
                    fold_branch_turns(InitToken, Module, TargetSchema, S1, Rest);
                {reply_keep_state, _Rep} ->
                    S1 = state(),
                    fold_branch_turns(InitToken, Module, TargetSchema, S1, Rest);
                noreply_keep_state ->
                    S1 = state(),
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
            {ok, CurState} = '__actor_begin_replay_turn__'(InitToken, TurnSeq),
            Finished =
                case replay_turn_callback(Module, KindAtom, Payload, CurState) of
                    {reply_with_state, Rep, NewState} ->
                        '__actor_finish_replay_turn__'(InitToken, with_state, NewState, {reply, Rep});
                    {noreply_with_state, NewState} ->
                        '__actor_finish_replay_turn__'(InitToken, with_state, NewState, noreply);
                    {reply_keep_state, Rep} ->
                        '__actor_finish_replay_turn__'(InitToken, keep_state, none, {reply, Rep});
                    noreply_keep_state ->
                        '__actor_finish_replay_turn__'(InitToken, keep_state, none, noreply);
                    {turn_error, Reason} ->
                        %% An interrupted turn that fails now aborts; a committed one cannot.
                        case '__actor_finish_replay_turn__'(InitToken, turn_error, none, Reason) of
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
            case '__actor_complete_handoff_freeze__'(InitToken, HandoffToken, DrainedEnvIds) of
                %% No move waits on this freeze, or the state could not be prepared for
                %% it: the grain keeps serving.
                keep_running -> actor_loop(InitToken, Module, ReentrancyMode);
                _ -> ok
            end
    end.

%% Merge the stored branches into the running main copy. A failed merge leaves its state and
%% the stored branches as they were; one whose branch changed while it folded starts over.
run_live_merge(InitToken, Module, EnvId) ->
    case '__actor_begin_merge__'(InitToken, EnvId) of
        {merge, IdTerm, TargetSchema, BranchesSpec, MainState} ->
            Folded = fold_branches(
                InitToken, Module, IdTerm, TargetSchema, MainState, BranchesSpec, []
            ),
            case '__actor_finish_merge__'(InitToken, Folded) of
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
    case '__actor_begin_turn__'(InitToken, EnvId) of
        skip ->
            continue;
        stop_zombie ->
            stop;
        {enter_branch, IdTerm, TargetSchema, BranchRestored, BranchTurns} ->
            %% The main copy's node is in the minority: its branch turns run on the branch.
            Entered = restore_branch(
                InitToken, Module, IdTerm, TargetSchema, BranchRestored, BranchTurns
            ),
            case '__actor_enter_branch__'(InitToken, EnvId, Entered) of
                retry -> execute_envelope(InitToken, Module, ReentrancyMode, ChainId, EnvId);
                skip -> continue
            end;
        {run, KindAtom, PayloadTerm, FromTerm, CurStateTerm, _ActiveChains} ->
            try invoke_turn_callback(Module, KindAtom, PayloadTerm, FromTerm, CurStateTerm) of
                {reply_with_state, Reply, NewState} ->
                    '__actor_commit_turn__'(
                        InitToken, EnvId, reply_with_state, Reply, NewState
                    );
                {reply_keep_state, Reply} ->
                    '__actor_commit_turn__'(
                        InitToken, EnvId, reply_keep_state, Reply, none
                    );
                {noreply_with_state, NewState} ->
                    '__actor_commit_turn__'(
                        InitToken, EnvId, noreply_with_state, ok, NewState
                    );
                noreply_keep_state ->
                    '__actor_commit_turn__'(
                        InitToken, EnvId, noreply_keep_state, ok, none
                    );
                {turn_error, Reason} ->
                    '__actor_commit_turn__'(
                        InitToken, EnvId, turn_error, Reason, none
                    )
            catch
                exit:{grain_zombie_killed, _} ->
                    stop;
                Class:Reason:_Stack ->
                    '__actor_commit_turn__'(
                        InitToken, EnvId, turn_error, {callback_exception, Class, Reason}, none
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
            OutRes = call(Target, OutReq, Timeout),
            LatestState = state(),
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
    case '__actor_check_idle_passivate__'(InitToken, Force, NowMonoMs, DoneToken) of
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
            case '__actor_finalize_passivate__'(InitToken, Outcome, DrainedEnvIds, DoneToken) of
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

%% ============================================================================
%% BIF Stubs (Replaced at Load Time by `CoreBifRegistry`)
%% ============================================================================

'__bif_register_type__'(_GrainType, _Module, _Opts) -> erlang:nif_error(undef).
'__bif_pre_outbound_call__'() -> erlang:nif_error(undef).
'__bif_dispatch_call__'(_Target, _Req, _Opts, _ReplyRef) -> erlang:nif_error(undef).
'__bif_dispatch_cast__'(_Target, _Msg) -> erlang:nif_error(undef).
'__bif_state__'() -> erlang:nif_error(undef).
'__bif_put_state__'(_NewState) -> erlang:nif_error(undef).
'__bif_persist__'(_MaybeNewState) -> erlang:nif_error(undef).
'__bif_try_replay_effect__'(_Label) -> erlang:nif_error(undef).
'__bif_record_effect__'(_Value) -> erlang:nif_error(undef).
'__bif_leave_effect__'() -> erlang:nif_error(undef).
'__bif_schedule_reminder__'(_Name, _Schedule, _Payload) -> erlang:nif_error(undef).
'__bif_cancel_reminder__'(_ReminderId) -> erlang:nif_error(undef).
'__bif_request_passivate__'() -> erlang:nif_error(undef).
'__bif_drain__'(_TargetNode, _ReplyRef) -> erlang:nif_error(undef).
'__bif_rewrite_page__'(_GrainType, _Cursor) -> erlang:nif_error(undef).
'__bif_rewrite_release__'(_GrainType, _Items) -> erlang:nif_error(undef).
'__bif_rewrite_commit_item__'(_GrainType, _RawId, _Epoch, _Snap, _Journal) ->
    erlang:nif_error(undef).
'__bif_info_0__'() -> erlang:nif_error(undef).
'__bif_info_1__'(_Target) -> erlang:nif_error(undef).
'__actor_claim_boot__'(_InitToken) -> erlang:nif_error(undef).
'__actor_fail_boot__'(_InitToken, _Reason) -> erlang:nif_error(undef).
'__actor_set_branch_replay__'(_InitToken, _TurnSeq, _Effects) -> erlang:nif_error(undef).
'__actor_begin_merge__'(_InitToken, _EnvId) -> erlang:nif_error(undef).
'__actor_finish_merge__'(_InitToken, _Folded) -> erlang:nif_error(undef).
'__actor_init_state__'(_InitToken, _State) -> erlang:nif_error(undef).
'__actor_enter_branch__'(_InitToken, _EnvId, _Entered) -> erlang:nif_error(undef).
'__actor_begin_replay_turn__'(_InitToken, _TurnSeq) -> erlang:nif_error(undef).
'__actor_finish_replay_turn__'(_InitToken, _Tag, _MaybeState, _Reply) -> erlang:nif_error(undef).
'__actor_mark_ready__'(_InitToken) -> erlang:nif_error(undef).
'__actor_begin_turn__'(_InitToken, _EnvId) -> erlang:nif_error(undef).
'__actor_commit_turn__'(_InitToken, _EnvId, _Kind, _Reply, _MaybeState) ->
    erlang:nif_error(undef).
'__actor_check_idle_passivate__'(_InitToken, _Force, _NowMonoMs, _DoneToken) ->
    erlang:nif_error(undef).
'__actor_finalize_passivate__'(_InitToken, _FinalState, _DrainedEnvIds, _DoneToken) ->
    erlang:nif_error(undef).
'__actor_complete_handoff_freeze__'(_InitToken, _HandoffToken, _DrainedEnvIds) ->
    erlang:nif_error(undef).
