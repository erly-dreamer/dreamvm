%% `-behaviour(dreamvm_grain)`: VM-native durable virtual actors for Erlang and Elixir.
%%
%% Each active grain executes inside a real BEAM actor (`self()`, links, monitors,
%% `process_info`, reductions, and `OriginAlloc` memory accounting) coordinated by the host
%% `GrainHost` directory, epoch-fenced storage, consistent-hash arbiter, and
%% `DREAM_GRAIN_SNAP_V1` dual-lane snapshot packer.
-module(dreamvm_grain).
-moduledoc """
Define durable actors addressed by `{GrainType, Id}`. Calling or casting to a
cold grain activates it on demand. A grain's durability settings govern
state restoration, recorded effects, and reminders.
""".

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
    passivate/2,
    await_passivation/1,
    await_passivation/2,
    drain/1,
    rewrite/1,
    info/0,
    info/1
]).

-type grain_key() :: {atom(), term()}.
-type restored_state() :: fresh | {snapshot, term()}.
%% A call takes a timeout, or a map with `timeout` and `request_id` keys; other atom
%% keys are ignored. `persist/0,1` stores state by the grain's durability: `none` stores
%% nothing, `snapshot` writes a fenced snapshot before returning, and `journal` records
%% the call and writes the snapshot when the turn commits.
-type call_opts() :: timeout() | map().
-type passivation_outcome() ::
    {passivated, non_neg_integer()}
    | already_cold
    | evicted
    | {fenced, term()}
    | {migrated, atom()}.
-type passivation_result() :: {ok, passivation_outcome()} | {error, term()}.
%% A call whose handler returns `noreply` or `{noreply, NewState}` replies `ok`. `From` only
%% identifies the caller: no reply can be sent to it later.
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

-doc "Register a grain type using its module callback defaults.".
-spec register_type(atom()) -> ok | {error, term()}.
register_type(GrainType) when is_atom(GrainType) ->
    register_type(GrainType, #{});
register_type(_Other) ->
    erlang:error(badarg).

-doc "Register a grain type with explicit options overriding its module defaults.".
-spec register_type(atom(), map()) -> ok | {error, term()}.
register_type(GrainType, Opts0) when is_atom(GrainType), is_map(Opts0) ->
    ensure_grain_host_loaded(),
    Mod0 = maps:get(module, Opts0, GrainType),
    case is_atom(Mod0) of
        false ->
            erlang:error(badarg);
        true ->
            ensure_module_load_attempted(Mod0),
            BaseOpts =
                case erlang:function_exported(Mod0, '__grain_options__', 0) of
                    true ->
                        case Mod0:'__grain_options__'() of
                            M when is_map(M) -> M;
                            Other ->
                                %% A misdeclared options callback would otherwise
                                %% drop the module's own declaration silently.
                                erlang:error({invalid_grain_options, Mod0, Other})
                        end;
                    false ->
                        #{}
                end,
            Opts = maps:merge(BaseOpts, Opts0),
            Module = maps:get(module, Opts, Mod0),
            ensure_module_load_attempted(Module),
            case maps:get(partition, Opts, consistency) of
                availability ->
                    case erlang:function_exported(Module, merge, 3) of
                        true -> '__dreamvm_host':'__bif_register_type__'(GrainType, Module, Opts);
                        false -> {error, missing_merge_handler}
                    end;
                _ ->
                    '__dreamvm_host':'__bif_register_type__'(GrainType, Module, Opts)
            end
    end;
register_type(_GrainType, _Opts) ->
    erlang:error(badarg).

ensure_grain_host_loaded() ->
    case '__dreamvm_host':'__bif_ensure_grain_host_loaded__'() of
        ok ->
            ok;
        pending ->
            erlang:yield(),
            ensure_grain_host_loaded()
    end.

%% Best-effort code load: a failed load stays `ok` here. Callers (and the
%% callbacks they invoke next) surface the real failure when the module is
%% actually needed.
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

-doc "Call a grain and wait for its reply using the default timeout.".
-spec call(grain_key(), term()) -> term().
call(Target, Req) ->
    call(Target, Req, #{}).

-doc "Call a grain with a timeout or options map. Supply request_id to deduplicate retries.".
-spec call(grain_key(), term(), call_opts()) -> term().
call({GrainType, _Id} = Target, Req, TimeoutOrOpts) when is_atom(GrainType) ->
    ensure_grain_host_loaded(),
    case '__dreamvm_host':'__bif_pre_outbound_call__'() of
        {replayed, ReplayedOutcome} ->
            ReplayedOutcome;
        not_replaying ->
            ReplyRef = erlang:make_ref(),
            case '__dreamvm_host':'__bif_dispatch_call__'(Target, Req, TimeoutOrOpts, ReplyRef) of
                {immediate, RecordEffect, Outcome} ->
                    maybe_record_outbound_effect(RecordEffect, Outcome);
                {wait, ReplyRef, CancelToken, TimeoutMs, RecordEffect, WaitCtx} ->
                    Outcome = await_outbound_reply(ReplyRef, CancelToken, TimeoutMs, WaitCtx),
                    maybe_record_outbound_effect(RecordEffect, Outcome)
            end
    end;
call(_Target, _Req, _TimeoutOrOpts) ->
    erlang:error(badarg).

maybe_record_outbound_effect(false, Outcome) ->
    Outcome;
maybe_record_outbound_effect(true, Outcome) ->
    case '__dreamvm_host':'__bif_record_effect__'(Outcome) of
        ok ->
            Outcome;
        {zombie_killed, ErrTuple} ->
            erlang:exit({grain_zombie_killed, ErrTuple});
        bad_context ->
            Outcome
    end.

await_outbound_reply(ReplyRef, CancelToken, TimeoutMs, none) ->
    receive
        {'$dreamvm_grain_reply', ReplyRef, Outcome} ->
            Outcome
    after TimeoutMs ->
        cancel_and_flush_reply(ReplyRef, CancelToken)
    end;
await_outbound_reply(
    ReplyRef, CancelToken, TimeoutMs, {InitToken, Module, ReentrancyMode, ActiveChains}
) ->
    StartMs = erlang:monotonic_time(millisecond),
    await_reentrant_loop(
        ReplyRef, CancelToken, TimeoutMs, StartMs, InitToken, Module, ReentrancyMode, ActiveChains
    ).

cancel_and_flush_reply(ReplyRef, CancelToken) ->
    _ = '__dreamvm_host':'__bif_cancel_reply__'(CancelToken),
    receive
        {'$dreamvm_grain_reply', ReplyRef, _LateOutcome} -> ok
    after 0 ->
        ok
    end,
    {error, timeout}.

await_reentrant_loop(
    ReplyRef, CancelToken, TimeoutMs, StartMs, InitToken, Module, ReentrancyMode, ActiveChains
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
                cancel_and_flush_reply(ReplyRef, CancelToken)
            end;
        call_chain ->
            receive
                {'$dreamvm_grain_reply', ReplyRef, Outcome} ->
                    Outcome;
                {'$dreamvm_grain_ctrl', evict_zombie} ->
                    erlang:exit(normal);
                {'$dreamvm_grain_env', ChainId, EnvId} when is_map_key(ChainId, ActiveChains) ->
                    case
                        '__dreamvm_grain_host':execute_envelope(
                            InitToken, Module, ReentrancyMode, ChainId, EnvId
                        )
                    of
                        Stop when Stop =:= stop; Stop =:= stop_zombie ->
                            erlang:exit(normal);
                        _ ->
                            await_reentrant_loop(
                                ReplyRef,
                                CancelToken,
                                TimeoutMs,
                                StartMs,
                                InitToken,
                                Module,
                                ReentrancyMode,
                                ActiveChains
                            )
                    end
            after RemMs ->
                cancel_and_flush_reply(ReplyRef, CancelToken)
            end;
        interleave ->
            receive
                {'$dreamvm_grain_reply', ReplyRef, Outcome} ->
                    Outcome;
                {'$dreamvm_grain_ctrl', evict_zombie} ->
                    erlang:exit(normal);
                {'$dreamvm_grain_env', ChainId, EnvId} ->
                    case
                        '__dreamvm_grain_host':execute_envelope(
                            InitToken, Module, ReentrancyMode, ChainId, EnvId
                        )
                    of
                        Stop when Stop =:= stop; Stop =:= stop_zombie ->
                            erlang:exit(normal);
                        _ ->
                            await_reentrant_loop(
                                ReplyRef,
                                CancelToken,
                                TimeoutMs,
                                StartMs,
                                InitToken,
                                Module,
                                ReentrancyMode,
                                ActiveChains
                            )
                    end
            after RemMs ->
                cancel_and_flush_reply(ReplyRef, CancelToken)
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

-doc "Submit a message without waiting for the handler to finish.".
-spec cast(grain_key(), term()) -> ok | {error, term()}.
cast({GrainType, _Id} = Target, Msg) when is_atom(GrainType) ->
    ensure_grain_host_loaded(),
    case '__dreamvm_host':'__bif_dispatch_cast__'(Target, Msg) of
        {record_effect, Outcome} ->
            maybe_record_outbound_effect(true, Outcome);
        {zombie_killed, ErrTuple} ->
            erlang:exit({grain_zombie_killed, ErrTuple});
        Outcome ->
            Outcome
    end;
cast(_Target, _Msg) ->
    erlang:error(badarg).

-doc "Read the state of the grain running the current callback.".
-spec state() -> term().
state() ->
    case '__dreamvm_host':'__bif_state__'() of
        {ok, S} -> S;
        bad_context -> erlang:error({bad_grain_context, state})
    end.

-doc "Replace the current grain state in memory.".
-spec put_state(term()) -> ok.
put_state(NewState) ->
    case '__dreamvm_host':'__bif_put_state__'(NewState) of
        ok -> ok;
        {error, Reason} -> erlang:error(Reason);
        bad_context -> erlang:error({bad_grain_context, put_state})
    end.

-doc "Save the current state according to the grain durability settings.".
-spec persist() -> ok | {error, term()}.
persist() ->
    do_persist(none).

-doc "Replace the current state and save it according to the grain durability settings.".
-spec persist(term()) -> ok | {error, term()}.
persist(NewState) ->
    do_persist({some, NewState}).

do_persist(Arg) ->
    case '__dreamvm_host':'__bif_persist__'(Arg) of
        ok ->
            ok;
        {error, _} = Err ->
            Err;
        {zombie_killed, ErrTuple} ->
            erlang:exit({grain_zombie_killed, ErrTuple});
        bad_context ->
            erlang:error({bad_grain_context, persist})
    end.

-doc "Run a side effect and return its recorded result during journal replay.".
-spec effect(term(), fun(() -> term())) -> term().
effect(Label, Fun) when is_function(Fun, 0) ->
    case '__dreamvm_host':'__bif_try_replay_effect__'(Label) of
        {replayed, Value} ->
            Value;
        live ->
            %% The fun and the effects it performs form one journaled effect.
            Value =
                try
                    Fun()
                after
                    '__dreamvm_host':'__bif_leave_effect__'()
                end,
            case '__dreamvm_host':'__bif_record_effect__'(Value) of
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

-doc "Schedule a durable reminder for the current grain.".
-spec schedule_reminder(term(), term(), term()) -> {ok, non_neg_integer()} | {error, term()}.
schedule_reminder(Name, Schedule, Payload) ->
    case '__dreamvm_host':'__bif_schedule_reminder__'(Name, Schedule, Payload) of
        {ok, _Id} = Ok ->
            Ok;
        {error, _} = Err ->
            Err;
        {zombie_killed, ErrTuple} ->
            erlang:exit({grain_zombie_killed, ErrTuple});
        bad_context ->
            erlang:error({bad_grain_context, schedule_reminder})
    end.

-doc "Cancel a durable reminder and report whether it existed.".
-spec cancel_reminder(term()) -> {ok, boolean()} | {error, term()}.
cancel_reminder(ReminderId) ->
    case '__dreamvm_host':'__bif_cancel_reminder__'(ReminderId) of
        {ok, _Removed} = Ok ->
            Ok;
        {error, _} = Err ->
            Err;
        {zombie_killed, ErrTuple} ->
            erlang:exit({grain_zombie_killed, ErrTuple});
        bad_context ->
            erlang:error({bad_grain_context, cancel_reminder})
    end.

-doc "Ask the current grain to passivate after pending work drains.".
-spec passivate() -> ok.
passivate() ->
    case '__dreamvm_host':'__bif_request_passivate__'() of
        ok -> ok;
        bad_context -> erlang:error({bad_grain_context, passivate})
    end.

-doc "Request clean passivation of a grain and wait up to the timeout.".
-spec passivate(grain_key(), timeout()) -> passivation_result().
passivate({GrainType, _Id} = Target, Timeout)
  when is_atom(GrainType),
       ((is_integer(Timeout) andalso Timeout >= 0) orelse Timeout =:= infinity) ->
    ensure_grain_host_loaded(),
    Ref = erlang:make_ref(),
    case '__dreamvm_host':'__bif_passivate_grain__'(Target, Ref) of
        {ok, Outcome} ->
            {ok, Outcome};
        {wait, Ref, CancelToken} ->
            receive
                {'$dreamvm_grain_reply', Ref, Result} -> Result
            after Timeout ->
                cancel_and_flush_reply(Ref, CancelToken)
            end;
        {error, Reason} ->
            {error, Reason}
    end;
passivate(_Target, _Timeout) ->
    erlang:error(badarg).

-doc "Wait for the observed activation to passivate using the default timeout.".
-spec await_passivation(grain_key()) -> passivation_result().
await_passivation(Target) ->
    await_passivation(Target, 5000).

-doc "Wait for the observed activation to passivate without starting passivation.".
-spec await_passivation(grain_key(), timeout()) -> passivation_result().
await_passivation({GrainType, _Id} = Target, Timeout)
  when is_atom(GrainType),
       ((is_integer(Timeout) andalso Timeout >= 0) orelse Timeout =:= infinity) ->
    ensure_grain_host_loaded(),
    Ref = erlang:make_ref(),
    case '__dreamvm_host':'__bif_await_grain_passivation__'(Target, Ref) of
        {ok, Outcome} ->
            {ok, Outcome};
        {wait, Ref, CancelToken} ->
            receive
                {'$dreamvm_grain_reply', Ref, Result} -> Result
            after Timeout ->
                cancel_and_flush_reply(Ref, CancelToken)
            end;
        {error, Reason} ->
            {error, Reason}
    end;
await_passivation(_Target, _Timeout) ->
    erlang:error(badarg).

-doc "Move eligible grain activations away from the node.".
-spec drain(atom() | binary()) -> {ok, non_neg_integer()} | {error, term()}.
drain(TargetNode) when is_atom(TargetNode); is_binary(TargetNode) ->
    ReplyRef = erlang:make_ref(),
    case '__dreamvm_host':'__bif_drain__'(TargetNode, ReplyRef) of
        {immediate, Result} ->
            Result;
        {wait, ReplyRef, TimeoutMs, CancelToken} ->
            receive
                {'$dreamvm_grain_reply', ReplyRef, Result} -> Result
            after TimeoutMs ->
                cancel_and_flush_reply(ReplyRef, CancelToken)
            end
    end;
drain(_TargetNode) ->
    erlang:error(badarg).

-doc "Apply the registered schema upgrades to stored state for a grain type.".
-spec rewrite(atom()) -> {ok, non_neg_integer()} | {error, term()}.
rewrite(GrainType) when is_atom(GrainType) ->
    ensure_grain_host_loaded(),
    rewrite_loop(GrainType, 0, 0);
rewrite(_GrainType) ->
    erlang:error(badarg).

rewrite_loop(GrainType, Cursor, AccCount) ->
    case '__dreamvm_host':'__bif_rewrite_page__'(GrainType, Cursor) of
        {done, AddedRustCount} ->
            {ok, AccCount + AddedRustCount};
        {rust_page, AddedRustCount, NextCursor} ->
            NextAcc = AccCount + AddedRustCount,
            case NextCursor of
                none -> {ok, NextAcc};
                Next -> rewrite_loop(GrainType, Next, NextAcc)
            end;
        {batch, Module, TargetSchema, Items, NextCursor} ->
            ensure_module_load_attempted(Module),
            case rewrite_beam_batch(Module, TargetSchema, Items, AccCount) of
                {ok, NextAcc} ->
                    case NextCursor of
                        none -> {ok, NextAcc};
                        Next -> rewrite_loop(GrainType, Next, NextAcc)
                    end;
                {error, _} = Err ->
                    Err
            end;
        {error, _} = Err ->
            Err
    end.

%% Each item's loaded records are a resource of this process, and its grain cannot wake
%% until the item is committed, discarded, or freed with the process. A batch that stops
%% discards the rest, so those grains can wake at once.
rewrite_beam_batch(_Module, _TargetSchema, [], Acc) ->
    {ok, Acc};
rewrite_beam_batch(Module, TargetSchema, [{Capture, SnapOpt, JournalItems} | Rest], Acc) ->
    Committed =
        case upcast_rewrite_item(Module, TargetSchema, SnapOpt, JournalItems) of
            {ok, UpSnapOpt, UpJournal} ->
                '__dreamvm_host':'__bif_rewrite_commit_item__'(
                    Capture, UpSnapOpt, UpJournal
                );
            {error, _} = UpErr ->
                UpErr
        end,
    case Committed of
        ok -> rewrite_beam_batch(Module, TargetSchema, Rest, Acc + 1);
        skipped -> rewrite_beam_batch(Module, TargetSchema, Rest, Acc);
        {error, _} = Err ->
            lists:foreach(
                fun({Held, _, _}) ->
                    '__dreamvm_host':'__bif_rewrite_commit_item__'(Held, discard, [])
                end,
                [{Capture, SnapOpt, JournalItems} | Rest]
            ),
            Err
    end.

%% A grain with only a journal keeps having no snapshot: its entries are upcast alone.
upcast_rewrite_item(Module, TargetSchema, SnapOpt, JournalItems) ->
    SnapRes =
        case SnapOpt of
            none ->
                {ok, none};
            {some, SnapSchema, SnapTerm} ->
                case
                    '__dreamvm_grain_host':upcast_state_chain(
                        Module, SnapSchema, TargetSchema, SnapTerm
                    )
                of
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
    case
        '__dreamvm_grain_host':upcast_entry_chain(
            Module, EntrySchema, TargetSchema, EntryTerm
        )
    of
        {ok, UpTerm} ->
            upcast_journal_items(Module, TargetSchema, Rest, [{TurnSeq, UpTerm} | Acc]);
        {error, _} = Err ->
            Err
    end.

-doc "Read summary information about the grain host.".
-spec info() -> map().
info() ->
    erlang:nif_error(undef).

-doc "Read information about a registered grain type or grain instance.".
-spec info(atom() | grain_key()) -> map() | undefined | {error, term()}.
info(_Target) ->
    erlang:nif_error(undef).
