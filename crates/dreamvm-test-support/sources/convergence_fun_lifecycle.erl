%% Pinned-OTP reference for the reload / soft purge / hard purge / missing-code
%% / stale-fun half of the "Local fun" and "External fun" semantics under the
%% same-pid process contract in docs/reference/rust-sdk/process-homes.md (ADR 0045).
%%
%% ADR 0045's design requires a local fun to retain EXACT generation identity
%% while dormant and to acquire a callable-generation lease at invocation,
%% while an external fun resolves the LATEST exported generation at
%% invocation. This fixture pins the OTP 29 behaviour that rule must
%% reproduce, and in particular the three facts that are easy to get wrong:
%%
%%   1. Holding a dormant local fun does NOT keep old code alive. In OTP 29
%%      `check_process_code/2` reports false for a process whose only link to
%%      the old generation is a fun on its heap, so a soft purge succeeds and
%%      a hard purge does not kill that process.
%%   2. Only a process EXECUTING old code blocks a soft purge and is killed by
%%      a hard purge. `linger/1` is that process.
%%   3. Calling a fun whose generation has been purged does not silently
%%      resolve against the latest code. The dispatch address is replaced by
%%      `beam_unloaded_fun` and the call raises `badfun` when some other
%%      generation of the module is current, or reaches
%%      `error_handler:undefined_lambda/3` (and so `undef`) when no generation
%%      is current at all.
%%
%% Old-generation references are held by CHILD processes, never by run/2
%% itself: a hard purge kills processes lingering in the purged code, so a
%% driver that parks in the target module kills itself half way through.
%%
%% OTP 29.0.5 authority:
%%   erts/emulator/beam/erl_fun.c:159 fun_purge_foreach -- a purge rewrites
%%     every fun entry inside the purged range to `beam_unloaded_fun`.
%%   erts/emulator/beam/beam_common.c:1629 call_fun -- the `beam_unloaded_fun`
%%     arm raises EXC_BADFUN when a current module exists but does not define
%%     the fun, and otherwise dispatches to `undefined_lambda/3`.
%%   erts/emulator/beam/beam_bif_load.c:2157 erts_internal:purge_module/2.
%%   lib/kernel/src/code.erl soft_purge/1, purge/1, delete/1.
%%   erts/preloaded/src/erlang.erl:11676 fun_info/1 doc -- local funs call the
%%     version of the code that created them; `fun M:F/A` always calls the
%%     latest code for M.
-module(convergence_fun_lifecycle).
-export([run_reload/2, run_purge/2, print_reload/2, print_purge/2, holder/2,
         tail_invoke/1]).

-compile({no_inline, [tail_invoke/1]}).

-define(MOD, convergence_fun_gen).
-define(TIMEOUT, 5000).

%% The reload half: everything up to but NOT including a hard purge. Split
%% out so a VM that cannot survive `code:purge/1` with a lingering process
%% still produces the reload evidence.
run_reload(Gen1Path, Gen2Path) ->
    Gen1 = load_generation(Gen1Path),
    LocalHolder1 = start_holder(local),
    ExternalHolder = start_holder(external),
    Politely = start_lingerer(),
    Doomed = start_lingerer(),
    Before = {ask(LocalHolder1), ask(ExternalHolder), direct_generation()},

    %% (1) Reload. The local fun created by generation 1 keeps calling
    %% generation 1; the external fun and a direct call follow the new current
    %% generation.
    Gen2 = load_generation(Gen2Path),
    AfterReload = {ask(LocalHolder1), ask(ExternalHolder), direct_generation()},

    %% (2) Who counts as "running old code". A dormant fun does not; a process
    %% parked inside the old generation's code does.
    ChecksAfterReload = {
        {dormant_local_fun_holder, erlang:check_process_code(LocalHolder1, ?MOD)},
        {external_fun_holder, erlang:check_process_code(ExternalHolder, ?MOD)},
        {lingering_in_old_code, erlang:check_process_code(Doomed, ?MOD)},
        {self, erlang:check_process_code(self(), ?MOD)}
    },

    %% (3) A soft purge is refused while ANY process lingers in old code,
    %% still refused with one lingerer left, even though two processes then
    %% hold only dormant generation-1 funs on their heaps.
    SoftWhileLingering = code:soft_purge(?MOD),
    stop_lingerer(Politely),
    SoftWithOneLingerer = code:soft_purge(?MOD),

    %% (4) A holder created after the reload owns generation 2.
    LocalHolder2 = start_holder(local),
    Generation2Holder = {
        {check_process_code, erlang:check_process_code(LocalHolder2, ?MOD)},
        {value, ask(LocalHolder2)}
    },

    stop(LocalHolder1),
    stop(LocalHolder2),
    stop(ExternalHolder),
    stop_lingerer(Doomed),
    {
        {generation_1_loaded, Gen1},
        {generation_2_loaded, Gen2},
        {before_reload, Before},
        {after_reload, AfterReload},
        {check_process_code_after_reload, ChecksAfterReload},
        {soft_purge_while_lingering, SoftWhileLingering},
        {soft_purge_with_one_lingerer, SoftWithOneLingerer},
        {generation_2_holder, Generation2Holder}
    }.

%% The purge half: hard purge, missing code and the two stale-fun edges. Kept
%% separate because a hard purge is the operation that has to move a lingering
%% process off code that no longer exists, which is where an implementation
%% either has an exact terminal or faults.
run_purge(Gen1Path, Gen2Path) ->
    _Gen1 = load_generation(Gen1Path),
    LocalHolder1 = start_holder(local),
    ExternalHolder = start_holder(external),
    Doomed = start_lingerer(),
    _Gen2 = load_generation(Gen2Path),

    %% (1) A hard purge kills the process still lingering in old code and
    %% leaves the dormant-fun holders untouched.
    DoomedRef = erlang:monitor(process, Doomed),
    HardPurged = code:purge(?MOD),
    DoomedTerminal = wait_down(DoomedRef),
    AfterHardPurge = {
        {local_fun_holder_alive, erlang:is_process_alive(LocalHolder1)},
        {external_fun_holder_alive, erlang:is_process_alive(ExternalHolder)},
        %% The stale-fun edge: generation 1 is gone, generation 2 is current,
        %% and the retained fun is NOT silently re-resolved against it.
        {stale_local_fun_call, ask(LocalHolder1)},
        {external_fun_call, ask(ExternalHolder)},
        {direct_call, direct_generation()}
    },

    LocalHolder2 = start_holder(local),
    TailLocal = ?MOD:make_local(),

    %% (5) Missing code. delete/1 makes the current generation old and removes
    %% its exports, so a fresh call and an external fun raise undef, while a
    %% process holding a local fun keeps running the code it captured.
    Deleted = code:delete(?MOD),
    AfterDelete = {
        {direct_call, direct_generation()},
        {local_fun_call, ask(LocalHolder2)},
        {external_fun_call, ask(ExternalHolder)},
        {module_loaded, code:is_loaded(?MOD) =/= false}
    },

    %% (6) The final purge removes the last generation. Now NO generation of
    %% the module is current, so the retained local fun takes the
    %% undefined_lambda path instead of the badfun path.
    FinalPurged = code:purge(?MOD),
    AfterFinalPurge = {
        {local_fun_holder_alive, erlang:is_process_alive(LocalHolder2)},
        {stale_local_fun_call, ask(LocalHolder2)},
        {tail_local_fun_call, tail_lambda_undef(TailLocal)},
        {external_fun_call, ask(ExternalHolder)},
        {direct_call, direct_generation()},
        {module_loaded, code:is_loaded(?MOD) =/= false}
    },

    stop(LocalHolder1),
    stop(LocalHolder2),
    stop(ExternalHolder),
    {
        {hard_purge_result, HardPurged},
        {lingerer_terminal, DoomedTerminal},
        {after_hard_purge, AfterHardPurge},
        {delete_result, Deleted},
        {after_delete, AfterDelete},
        {final_purge_result, FinalPurged},
        {after_final_purge, AfterFinalPurge}
    }.

%% `tag|value` transcript form for the CLI differential. `~w` is the canonical
%% (non-pretty) writer, so each row is exactly one line on both VMs and the
%% shared support::result_lines projection can compare them row by row.
print_reload(Gen1Path, Gen2Path) ->
    print_rows(run_reload(Gen1Path, Gen2Path)).

print_purge(Gen1Path, Gen2Path) ->
    print_rows(run_purge(Gen1Path, Gen2Path)).

print_rows(Rows) ->
    _ = [io:format("~s|~w~n", [Label, Value]) || {Label, Value} <- tuple_to_list(Rows)],
    ok.

load_generation(Path) ->
    {ok, Bin} = file:read_file(Path),
    case code:load_binary(?MOD, "convergence_fun_gen.beam", Bin) of
        {module, ?MOD} -> loaded;
        Other -> {load_failed, Other}
    end.

direct_generation() ->
    safe(fun() -> ?MOD:generation() end).

%% A holder owns exactly one fun of the requested kind and answers `call`
%% requests with the result of invoking it. `local` captures the generation
%% current when the holder started; `external` captures no generation at all.
%% Between requests the holder parks in holder_loop/1, its own module's code,
%% so the old-code scan observes it only as a DORMANT reference; the captured
%% fun itself runs only while answering a `call`.
start_holder(Kind) ->
    Pid = spawn(?MODULE, holder, [Kind, self()]),
    receive
        {holder_ready, Pid} -> Pid
    after ?TIMEOUT ->
        exit({holder_did_not_start, Kind})
    end.

holder(Kind, Parent) ->
    Fun =
        case Kind of
            local -> ?MOD:make_local();
            external -> ?MOD:make_external()
        end,
    Parent ! {holder_ready, self()},
    holder_loop(Fun).

holder_loop(Fun) ->
    receive
        {call, From, Ref} ->
            From ! {holder_result, Ref, safe(Fun)},
            holder_loop(Fun);
        {stop, From, Ref} ->
            From ! {holder_result, Ref, stopped}
    end.

%% A process parked INSIDE the target module's code.
start_lingerer() ->
    Pid = spawn(?MOD, linger, [self()]),
    receive
        {lingering, Pid, _Generation} -> Pid
    after ?TIMEOUT ->
        exit(lingerer_did_not_start)
    end.

stop_lingerer(Pid) ->
    Ref = erlang:monitor(process, Pid),
    Pid ! stop,
    wait_down(Ref).

ask(Pid) ->
    request(Pid, call).

stop(Pid) ->
    request(Pid, stop).

request(Pid, Verb) ->
    Ref = make_ref(),
    MonRef = erlang:monitor(process, Pid),
    Pid ! {Verb, self(), Ref},
    Result =
        receive
            {holder_result, Ref, Value} -> Value;
            {'DOWN', MonRef, process, Pid, Reason} -> {holder_dead, normalise_reason(Reason)}
        after ?TIMEOUT ->
            holder_timeout
        end,
    erlang:demonitor(MonRef, [flush]),
    Result.

wait_down(Ref) ->
    receive
        {'DOWN', Ref, process, _Pid, Reason} -> normalise_reason(Reason)
    after ?TIMEOUT ->
        no_down_signal
    end.

safe(Fun) ->
    try Fun() of
        Value -> {value, Value}
    catch
        Class:Reason -> {Class, normalise_reason(Reason)}
    end.

%% Exercise a real tail CallFun over the purged local fun. OTP's unloaded-fun
%% terminal names that exact fun and the live arguments in a prebuilt
%% three-element frame. The tail helper is absent, while this catcher remains.
tail_lambda_undef(Fun) ->
    try tail_invoke(Fun) of
        Value -> {unexpected_value, Value}
    catch
        error:undef:Stack ->
            case Stack of
                [{TopFun, [], []} | Rest] when TopFun =:= Fun ->
                    {error, undef,
                     {tail_frame_absent, not has_frame(tail_invoke, Rest)},
                     {catcher_frame_present, has_frame(tail_lambda_undef, Rest)}};
                _ -> {unexpected_undef_stack, Stack}
            end;
        Class:Reason:Stack ->
            {unexpected_exception, Class, normalise_reason(Reason), Stack}
    end.

tail_invoke(Fun) ->
    Fun().

has_frame(_, []) ->
    false;
has_frame(Name, [{?MODULE, Name, _, _} | _]) ->
    true;
has_frame(Name, [_ | Rest]) ->
    has_frame(Name, Rest).

%% Drop stacktraces and fun terms: neither is comparable across VMs.
normalise_reason({undef, Stack}) when is_list(Stack) ->
    undef;
normalise_reason({badfun, Fun}) when is_function(Fun) ->
    {badfun, fun_term};
normalise_reason({Reason, Stack}) when is_list(Stack) ->
    {Reason, stacktrace_dropped};
normalise_reason(Reason) ->
    Reason.
