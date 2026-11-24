%% erly_companion -- peer-side helper for the erly toolbox.
%%
%% Implements the contract documented in
%% `docs/crates/erly-inspect.md` "Companion library contract".
%% The Rust side (initially erly-anchor) loads this module onto
%% a peer at runtime via `code:load_binary/3`, then drives it
%% over rpc. The compiled .beam bytes ship in the
%% erly-companion-beams crate as `include_bytes!()` constants
%% (one per supported peer-OTP major).
%%
%% The wire-shape protocol with the Rust side is fixed at the
%% version encoded in the `-vsn/1` attribute below. Bumping the
%% protocol version is a deliberate change that requires
%% regenerating the bundled .beams (one rebuild per OTP major in
%% the supported range) so all blobs in the matrix carry the
%% same `vsn`. The xtask `check-companion-beams` enforces that
%% the bundled .beams agree.
-module(erly_companion).

-vsn(6).

-export([version/0,
         install_anchor/2,
         update_anchor/2,
         ping_anchor/1,
         cleanup_anchor/2,
         dismiss_anchor/1,
         ets_first_keys/2,
         cover_instrument/3,
         cover_read/2,
         cover_uncover/2]).

%% The companion protocol version this module speaks. Must equal
%% `erly_companion_beams::COMPANION_PROTOCOL_VSN` on the Rust
%% side; `check-companion-beams` asserts the bundled .beams all
%% carry the same value.
-define(PROTOCOL_VSN, 6).

%% Per-action cap, applied inside the anchor process when
%% running the cleanup list. An action that hangs longer is
%% abandoned and the next runs (see anchor scope doc
%% "Behavioural guarantees" -- per-action 5-second timeout,
%% skip on failure, no short-circuit).
-define(ACTION_TIMEOUT_MS, 5000).

%% Small overhead budget added on top of the per-action budget in
%% `reply_timeout_for/1` to cover dispatch-loop bookkeeping between
%% actions. Not a hard guarantee -- just keeps the reply window from
%% being unreasonably tight for lists with many fast actions.
-define(DISPATCH_MARGIN_MS, 1000).

%% Fixed cap for RPCs whose reply time is independent of action count
%% (`update_anchor`, `dismiss_anchor`). The anchor process acknowledges
%% these immediately without running the cleanup list.
-define(REPLY_TIMEOUT_MS, 30000).

%% Wire-protocol version. Probed once by the Rust side on
%% install; mismatches surface as a typed error on the consumer.
version() -> ?PROTOCOL_VSN.

%% Install a peer-side anchor: spawn a process that monitors the
%% consumer's local node and runs the supplied cleanup actions
%% on `{nodedown, _}`. Returns `{ok, AnchorPid}` on success,
%% `{error, Reason}` if the action list is malformed.
install_anchor(LocalNodeName, Actions)
        when is_atom(LocalNodeName), is_list(Actions) ->
    case validate_actions(Actions) of
        ok ->
            Pid = spawn(fun() -> anchor_init(LocalNodeName, Actions) end),
            {ok, Pid};
        {error, _} = Err ->
            Err
    end;
install_anchor(_, _) ->
    {error, badarg}.

%% Replace the cleanup action list on a live anchor. The anchor
%% acknowledges before the new list takes effect for any
%% subsequent `{nodedown, _}`.
update_anchor(AnchorPid, NewActions)
        when is_pid(AnchorPid), is_list(NewActions) ->
    case validate_actions(NewActions) of
        ok ->
            request_reply(AnchorPid, {update, NewActions, self()});
        {error, _} = Err ->
            Err
    end;
update_anchor(_, _) ->
    {error, badarg}.

%% Liveness probe.
ping_anchor(AnchorPid) when is_pid(AnchorPid) ->
    case is_process_alive(AnchorPid) of
        true -> pong;
        false -> {error, noproc}
    end;
ping_anchor(_) ->
    {error, badarg}.

%% Run the registered actions immediately and terminate the
%% anchor. The synchronous reply lands after the actions have
%% finished (or timed out per the per-action cap).
%%
%% `ActionCount` is the number of actions registered at the time of
%% the call (supplied by the Rust side, which tracks the count from
%% `install_anchor` and `update_anchor`). The reply timeout scales
%% with the action count so that a large action list does not falsely
%% time out while the peer is still running cleanup.
%%
%% Reply shapes:
%%   `ok`                         -- all actions completed (some may
%%                                   have errored; errors are non-fatal
%%                                   per the "skip on failure" contract).
%%   `{error, {action_failures, Fs}}` -- one or more actions failed;
%%                                   `Fs` is a list of `{Action, Reason}`
%%                                   pairs. The anchor has completed its
%%                                   run; consumers should escalate.
%%   `{error, timeout}`           -- the reply window expired before the
%%                                   anchor responded. The anchor process
%%                                   may still be running actions on the
%%                                   peer; consumers should poll / retry.
%%   `{error, noproc}`            -- the anchor process was not alive.
cleanup_anchor(AnchorPid, ActionCount)
        when is_pid(AnchorPid), is_integer(ActionCount), ActionCount >= 0 ->
    Timeout = reply_timeout_for(ActionCount),
    request_reply_cleanup(AnchorPid, {cleanup, self()}, Timeout);
cleanup_anchor(_, _) ->
    {error, badarg}.

%% Compute the reply-wait timeout for a cleanup of `ActionCount` actions.
%% Each action has a hard per-action cap of `ACTION_TIMEOUT_MS`; the
%% dispatch loop between actions adds at most `DISPATCH_MARGIN_MS` of
%% overhead total. The result is always at least `DISPATCH_MARGIN_MS`
%% (so the zero-action case still waits long enough for the round-trip).
reply_timeout_for(ActionCount) ->
    ActionCount * ?ACTION_TIMEOUT_MS + ?DISPATCH_MARGIN_MS.

%% Terminate the anchor process WITHOUT running its actions.
%% The synchronous reply lands once the anchor has acknowledged
%% the dismiss message. This is the graceful-completion path for
%% asymmetric destructive verbs -- the consumer calls dismiss
%% when the operation succeeds and the revert should NOT fire.
dismiss_anchor(AnchorPid) when is_pid(AnchorPid) ->
    request_reply(AnchorPid, {dismiss, self()});
dismiss_anchor(_) ->
    {error, badarg}.

%% Collect up to Max keys from an ETS table in traversal order.
%% Returns `{ok, Keys}` on success; `{error, badarg}` when the
%% table reference is invalid or Max is not a non-negative integer.
%% Reference: `lib/stdlib/src/ets.erl::first/1`, `next/2`;
%% traversal sentinel is `'$end_of_table'`.
ets_first_keys(TableRef, Max) when is_integer(Max), Max >= 0 ->
    try
        Keys = collect_keys(TableRef, ets:first(TableRef), Max, []),
        {ok, Keys}
    catch
        error:badarg -> {error, badarg};
        error:Reason -> {error, Reason}
    end;
ets_first_keys(_, _) -> {error, badarg}.

collect_keys(_, '$end_of_table', _, Acc) -> lists:reverse(Acc);
collect_keys(_, _, 0, Acc) -> lists:reverse(Acc);
collect_keys(Tab, Key, N, Acc) ->
    collect_keys(Tab, ets:next(Tab, Key), N - 1, [Key | Acc]).

%% -- form-patch coverage (erly-cover-blocking) --
%%
%% The erly form-patch path runs its OWN counter array, NOT OTP's `cover`
%% module. The instrumented forms (shipped from the Rust side after the
%% `erly-erl-rewrite` Instrument pass) carry per-site bump calls of the shape
%% `counters:add(persistent_term:get({cover, Module}), Index, 1)`, so the
%% counter array must exist in `persistent_term` under `{cover, Module}` before
%% the instrumented module runs. Its teardown is therefore `cover_uncover/2`
%% (reload the original bytes, erase the counter ref), NOT anything in OTP's
%% `cover` module: `cover` exports no per-module uncover at any arity, and
%% `cover:stop/1` takes a node, so a module atom passed to it type-checks and
%% reverts nothing. The anchor's `{cover_uncover, M, Bin}` cleanup action
%% routes here.

%% Compile instrumented Erlang source and hot-load it. `Source` is a binary
%% carrying the instrumented module's source text, produced Rust-side by
%% `erly_erl_ast::print_module` after the `erly-erl-rewrite` Instrument pass
%% (the printer is round-trip-faithful: re-parsing through `erl_parse` yields an
%% equivalent form list). `NumSites` sizes the counter array (number of bump
%% sites the Instrument pass emitted). Scans + parses the source into forms,
%% allocates the counter array, stores it in `persistent_term`, compiles, and
%% loads. On scan / parse / compile / load failure the `persistent_term` entry
%% is rolled back (or never created) so a failed instrument leaves no orphaned
%% counter ref. Returns `{ok, Module}` | `{error, Reason}`.
cover_instrument(Module, Source, NumSites)
        when is_atom(Module), is_binary(Source),
             is_integer(NumSites), NumSites >= 0 ->
    try
        case cover_source_to_forms(Source) of
            {ok, Forms} ->
                Cref = counters:new(max(NumSites, 1), [write_concurrency]),
                persistent_term:put({cover, Module}, Cref),
                case compile:forms(Forms, [binary, return_errors]) of
                    {ok, Module, Bin} ->
                        cover_load_instrumented(Module, Bin);
                    {ok, Module, Bin, _Warnings} ->
                        cover_load_instrumented(Module, Bin);
                    Other ->
                        persistent_term:erase({cover, Module}),
                        {error, {compile, Other}}
                end;
            {error, _} = Err ->
                Err
        end
    catch
        error:Reason -> {error, Reason}
    end;
cover_instrument(_, _, _) ->
    {error, badarg}.

%% Scan + parse Erlang source (a binary) into an `erl_parse` form list,
%% splitting the token stream on `dot` boundaries and parsing each form
%% independently. Returns `{ok, Forms}` | `{error, {scan|parse, Info}}`.
cover_source_to_forms(Source) ->
    case erl_scan:string(unicode:characters_to_list(Source)) of
        {ok, Tokens, _} -> cover_parse_forms(Tokens, [], []);
        {error, Info, _} -> {error, {scan, Info}}
    end.

cover_parse_forms([], [], Acc) ->
    {ok, lists:reverse(Acc)};
cover_parse_forms([], _Partial, _Acc) ->
    {error, {parse, trailing_tokens}};
cover_parse_forms([{dot, _} = Dot | Rest], Partial, Acc) ->
    case erl_parse:parse_form(lists:reverse([Dot | Partial])) of
        {ok, Form} -> cover_parse_forms(Rest, [], [Form | Acc]);
        {error, Info} -> {error, {parse, Info}}
    end;
cover_parse_forms([Tok | Rest], Partial, Acc) ->
    cover_parse_forms(Rest, [Tok | Partial], Acc).

cover_load_instrumented(Module, Bin) ->
    case code:load_binary(Module, "erly_cover_instrumented", Bin) of
        {module, Module} ->
            {ok, Module};
        {error, LoadErr} ->
            persistent_term:erase({cover, Module}),
            {error, {load, LoadErr}}
    end.

%% Read the counter array for an instrumented module. Returns
%% `{ok, [Count]}` indexed `1..NumSites`, or `{error, not_instrumented}`
%% when the `persistent_term` entry is absent (module was never instrumented
%% by this path, or was already uncovered).
cover_read(Module, NumSites)
        when is_atom(Module),
             is_integer(NumSites), NumSites >= 0 ->
    case persistent_term:get({cover, Module}, undefined) of
        undefined ->
            {error, not_instrumented};
        Cref ->
            Counts = [counters:get(Cref, I) || I <- lists:seq(1, max(NumSites, 1))],
            {ok, Counts}
    end;
cover_read(_, _) ->
    {error, badarg}.

%% Uncover an instrumented module: reload the original `.beam` bytes (shipped
%% from the Rust side, which captured them via `code:get_object_code/1` before
%% instrumenting), then erase the `persistent_term` counter ref so the array
%% can be GC'd. The erase runs even if the reload fails, so a half-uncovered
%% module never strands its counter ref. Returns `ok` | `{error, Reason}`.
cover_uncover(Module, OriginalBin)
        when is_atom(Module), is_binary(OriginalBin) ->
    Result =
        case code:load_binary(Module, "erly_cover_original", OriginalBin) of
            {module, Module} -> ok;
            {error, LoadErr} -> {error, {reload, LoadErr}}
        end,
    persistent_term:erase({cover, Module}),
    Result;
cover_uncover(_, _) ->
    {error, badarg}.

%% -- internals --

%% Generic fixed-timeout request/reply for RPCs whose turnaround
%% does not depend on action count (update_anchor, dismiss_anchor).
request_reply(AnchorPid, Msg) ->
    %% Monitor before sending so an already-dead (or concurrently
    %% dying) anchor surfaces as `{error, noproc}` immediately rather
    %% than stalling the consumer for `?REPLY_TIMEOUT_MS`. The
    %% monitor is scoped to this RPC; the anchor process itself owns
    %% no monitors against the consumer beyond `monitor_node/2`.
    MRef = erlang:monitor(process, AnchorPid),
    AnchorPid ! Msg,
    receive
        {anchor_reply, ok} ->
            erlang:demonitor(MRef, [flush]),
            ok;
        {'DOWN', MRef, process, AnchorPid, _Reason} ->
            {error, noproc}
    after ?REPLY_TIMEOUT_MS ->
        erlang:demonitor(MRef, [flush]),
        {error, timeout}
    end.

%% Cleanup-specific request/reply with a caller-supplied timeout.
%%
%% Handles the richer anchor_reply shapes that the cleanup path sends:
%%   `{anchor_reply, ok}`                     -- all actions completed.
%%   `{anchor_reply, {error, {action_failures, Fs}}}` -- actions ran but
%%       one or more failed; forwarded verbatim so the Rust side can
%%       surface a typed error.
%%
%% On receive-timeout the anchor process may still be running actions
%% on the peer; the caller receives `{error, timeout}`.
request_reply_cleanup(AnchorPid, Msg, Timeout) ->
    MRef = erlang:monitor(process, AnchorPid),
    AnchorPid ! Msg,
    receive
        {anchor_reply, ok} ->
            erlang:demonitor(MRef, [flush]),
            ok;
        {anchor_reply, {error, _} = Err} ->
            erlang:demonitor(MRef, [flush]),
            Err;
        {'DOWN', MRef, process, AnchorPid, _Reason} ->
            {error, noproc}
    after Timeout ->
        erlang:demonitor(MRef, [flush]),
        {error, timeout}
    end.

anchor_init(LocalNodeName, Actions) ->
    %% `monitor_node/2` raises `error:notalive` if the local node is
    %% not alive (e.g. `net_kernel:stop()` raced with the install RPC
    %% between `spawn` and this call). Honour the cleanup contract
    %% immediately rather than silently failing to register the monitor
    %% -- without this guard the spawned process would crash with an
    %% untrapped exception and the registered actions would never run.
    try erlang:monitor_node(LocalNodeName, true) of
        true -> anchor_loop(LocalNodeName, Actions)
    catch
        error:notalive ->
            run_actions(Actions)
    end.

%% The mailbox shape mirrors the loop documented in the anchor
%% scope doc. `{nodedown, LocalNodeName}` fires for any
%% disconnect cause (process exit, kill -9, network break, ...).
anchor_loop(LocalNodeName, Actions) ->
    receive
        {nodedown, LocalNodeName} ->
            %% Race window: the consumer may have sent `{dismiss, _}` or
            %% `{cleanup, _}` via the local RPC handler concurrently with
            %% the kernel's nodedown signal. Both originate on this peer
            %% but from different senders, so Erlang gives no ordering
            %% guarantee. Drain the mailbox with `after 0` so an already-
            %% landed explicit decision wins over the implicit caller-death
            %% path. Narrows the race to the genuinely-unfixable case
            %% where the explicit message is in flight but not yet
            %% enqueued.
            receive
                {dismiss, From} ->
                    From ! {anchor_reply, ok};
                {cleanup, From} ->
                    Failures = run_actions_collecting(Actions),
                    Reply = case Failures of
                        [] -> {anchor_reply, ok};
                        _  -> {anchor_reply, {error, {action_failures, Failures}}}
                    end,
                    From ! Reply
            after 0 ->
                %% Fire-and-forget path: run all actions, swallow failures.
                %% There is no reply recipient -- the anchor exits silently.
                run_actions(Actions)
            end;
        {update, NewActions, From} ->
            From ! {anchor_reply, ok},
            anchor_loop(LocalNodeName, NewActions);
        {cleanup, From} ->
            %% Synchronous cleanup: collect failures and report them.
            %% Consumers receive `ok` when all actions succeed, or
            %% `{error, {action_failures, Failures}}` when one or more
            %% actions fail. Either way the anchor has run to completion.
            Failures = run_actions_collecting(Actions),
            Reply = case Failures of
                [] -> {anchor_reply, ok};
                _  -> {anchor_reply, {error, {action_failures, Failures}}}
            end,
            From ! Reply;
        {dismiss, From} ->
            From ! {anchor_reply, ok};
        _Other ->
            %% Mailbox hygiene: a process that sits in `receive` for
            %% hours should not accumulate stray messages. Anything
            %% that doesn't match one of the contract shapes is
            %% silently discarded.
            anchor_loop(LocalNodeName, Actions)
    end.

%% Run all actions sequentially; return a list of `{Action, Reason}` pairs
%% for every action that failed. An empty list means all actions completed
%% without error. The "skip on failure" contract holds: one action
%% failing does not prevent the rest from running.
run_actions_collecting(Actions) ->
    lists:foldl(fun(Action, Acc) ->
        case run_one_result(Action) of
            ok         -> Acc;
            {error, R} -> [{Action, R} | Acc]
        end
    end, [], Actions).

%% Fire-and-forget variant used by the `{nodedown, _}` path.
run_actions(Actions) ->
    lists:foreach(fun(Action) -> _ = run_one_result(Action) end, Actions).

%% Each action runs in a throwaway worker process with a hard
%% timeout. An action that hangs past the cap is killed and the
%% next action runs.
%%
%% Returns `ok` when the action completed without throwing, or
%% `{error, Reason}` when:
%%   - the worker process raised an exception (`Reason` is the
%%     exception term from `catch`), or
%%   - the action exceeded the per-action cap (`Reason` is
%%     `timeout`).
%%
%% OTP raises `error:badarg` from `erlang:unregister/1` for an
%% already-gone name and from `ets:delete/1` for an already-gone
%% table; `do_action/1` calls those BIFs without a local catch, so
%% the `try` here turns each into `{error, badarg}`. Callers that
%% treat "name / table already gone" as success therefore have to
%% filter `{error, badarg}` themselves -- this function does not
%% coerce the absent-resource case to `ok`. Genuine failures (wrong
%% type, bad module name, unanticipated exits) surface as
%% `{error, Reason}` the same way.
run_one_result(Action) ->
    Self = self(),
    Ref = make_ref(),
    {Pid, MRef} = spawn_monitor(fun() ->
        Result = try
            _ = do_action(Action),
            done_ok
        catch
            _:Reason -> {done_err, Reason}
        end,
        Self ! {Ref, Result}
    end),
    receive
        {Ref, done_ok} ->
            erlang:demonitor(MRef, [flush]),
            ok;
        {Ref, {done_err, Reason}} ->
            erlang:demonitor(MRef, [flush]),
            {error, Reason};
        {'DOWN', MRef, process, Pid, normal} ->
            %% Worker exited normally without sending a result -- treat
            %% as success (do_action returned, worker just exited before
            %% the Ref message arrived; flush the Ref if present).
            receive {Ref, _} -> ok after 0 -> ok end,
            ok;
        {'DOWN', MRef, process, Pid, Reason} ->
            receive {Ref, _} -> ok after 0 -> ok end,
            {error, Reason}
    after ?ACTION_TIMEOUT_MS ->
        exit(Pid, kill),
        receive {'DOWN', MRef, process, Pid, _} -> ok after 0 -> ok end,
        receive {Ref, _} -> ok after 0 -> ok end,
        {error, timeout}
    end.

%% Form-patch coverage teardown: reload the original `.beam` bytes the Rust
%% side captured before instrumenting and erase the counter ref. See the
%% `cover_uncover/2` commentary above for why this is not an OTP-`cover` call.
do_action({cover_uncover, Module, OriginalBin})
        when is_atom(Module), is_binary(OriginalBin) ->
    cover_uncover(Module, OriginalBin);
%% Native coverage teardown. `code:set_coverage_mode/1` is node-global, so
%% one action reverts every module.
%%
%% The BIF is OTP 27+ and this module also ships compiled for OTP 26, where
%% the call raises `undef`. Degrade exactly that case to a no-op -- a peer
%% that cannot enter native coverage mode has nothing to revert -- and let
%% every other failure propagate to `run_one_result/1` as `{error, Reason}`,
%% the same handling the other actions get. In particular the `badarg` OTP
%% raises when the runtime was built without coverage support is a real
%% failure and is NOT swallowed here.
do_action(set_coverage_mode_none) ->
    try
        _ = code:set_coverage_mode(none),
        ok
    catch
        error:undef:Stack ->
            case Stack of
                [{code, set_coverage_mode, _, _} | _] -> ok;
                _ -> erlang:raise(error, undef, Stack)
            end
    end;
do_action(stop_tracer) ->
    try dbg:stop() of
        _ -> ok
    catch
        _:_ -> ok
    end,
    try erlang:trace(all, false, [all]) of
        _ -> ok
    catch
        _:_ -> ok
    end,
    ok;
do_action({unregister_name, Name}) when is_atom(Name) ->
    erlang:unregister(Name);
do_action({delete_ets, Table}) when is_atom(Table) ->
    ets:delete(Table);
do_action({apply, M, F, Args})
        when is_atom(M), is_atom(F), is_list(Args) ->
    erlang:apply(M, F, Args).

%% Shape-only validation. Semantics of `apply` are the
%% consumer's responsibility (see anchor scope doc).
validate_actions([]) -> ok;
validate_actions([H | T]) ->
    case is_valid_action(H) of
        true -> validate_actions(T);
        false -> {error, {bad_action, H}}
    end;
validate_actions(_) -> {error, badarg}.

is_valid_action({cover_uncover, M, Bin}) when is_atom(M), is_binary(Bin) -> true;
is_valid_action(set_coverage_mode_none) -> true;
is_valid_action(stop_tracer) -> true;
is_valid_action({unregister_name, N}) when is_atom(N) -> true;
is_valid_action({delete_ets, T}) when is_atom(T) -> true;
is_valid_action({apply, M, F, A})
        when is_atom(M), is_atom(F), is_list(A) -> true;
is_valid_action(_) -> false.
