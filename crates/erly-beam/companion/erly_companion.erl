%% erly_companion -- peer-side helper for the erly toolbox.
%%
%% Implements the `erly-inspect` companion library contract.
%% The Rust side (e.g. erly-inspect) loads this module onto
%% a peer at runtime via `code:load_binary/3`, then drives it
%% over rpc. The compiled .beam bytes ship in the
%% erly-beam crate as `include_bytes!()` constants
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

-vsn(7).

-export([version/0,
         install_anchor/2,
         update_anchor/2,
         ping_anchor/1,
         cleanup_anchor/2,
         dismiss_anchor/1,
         ets_first_keys/2,
         cover_instrument/5,
         cover_reset/4,
         cover_read/2,
         cover_uncover/2]).

%% The companion protocol version this module speaks. Must equal
%% `erly_beam::companion::COMPANION_PROTOCOL_VSN` on the Rust
%% side; `check-companion-beams` asserts the bundled .beams all
%% carry the same value.
-define(PROTOCOL_VSN, 7).

%% Per-action cap, applied inside the anchor process when
%% running the cleanup list. An action that hangs longer is
%% abandoned and the next runs (see anchor scope doc
%% "Behavioural guarantees" -- per-action 5-second timeout,
%% skip on failure, no short-circuit).
-define(ACTION_TIMEOUT_MS, 5000).

%% Brief bounded wait for the worker's `'DOWN'` after `exit(Pid, kill)`
%% on an action timeout, kept far below `DISPATCH_MARGIN_MS` so a wedged
%% action cannot double its budget past `reply_timeout_for/1`.
-define(KILL_DRAIN_TIMEOUT_MS, 100).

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
            request_reply(AnchorPid, {update, NewActions});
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
%%   `ok`                         -- every action completed successfully.
%%   `{error, {action_failures, Fs}}` -- one or more actions failed;
%%                                   `Fs` is a list of `{Action, Reason}`
%%                                   pairs in the actions' configured order.
%%                                   Failures do not short-circuit
%%                                   the run ("skip on failure"): every
%%                                   action still runs, the anchor has
%%                                   completed its run, and consumers
%%                                   should escalate.
%%   `{error, timeout}`           -- the reply window expired before the
%%                                   anchor responded. The anchor process
%%                                   may still be running actions on the
%%                                   peer; consumers should poll / retry.
%%   `{error, noproc}`            -- the anchor process was not alive.
cleanup_anchor(AnchorPid, ActionCount)
        when is_pid(AnchorPid), is_integer(ActionCount), ActionCount >= 0 ->
    Timeout = reply_timeout_for(ActionCount),
    request_reply_cleanup(AnchorPid, Timeout);
cleanup_anchor(_, _) ->
    {error, badarg}.

%% Compute the reply-wait timeout for a cleanup of `ActionCount` actions.
%% Each action has a hard per-action cap of `ACTION_TIMEOUT_MS`;
%% `DISPATCH_MARGIN_MS` is an allowance (not an enforced bound) added to
%% the reply wait to cover dispatch-loop bookkeeping between actions.
%% The result is always at least `DISPATCH_MARGIN_MS`
%% (so the zero-action case still waits long enough for the round-trip).
reply_timeout_for(ActionCount) ->
    ActionCount * ?ACTION_TIMEOUT_MS + ?DISPATCH_MARGIN_MS.

%% Terminate the anchor process WITHOUT running its actions.
%% The synchronous reply lands once the anchor has acknowledged
%% the dismiss message. This is the graceful-completion path for
%% asymmetric destructive verbs -- the consumer calls dismiss
%% when the operation succeeds and the revert should NOT fire.
dismiss_anchor(AnchorPid) when is_pid(AnchorPid) ->
    request_reply(AnchorPid, dismiss);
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

%% -- form-patch coverage (erly-inspect / erly-trace) --
%%
%% The erly form-patch path runs its OWN counter array, NOT OTP's `cover`
%% module. The instrumented forms (shipped from the Rust side after the
%% `erly-syntax` rewrite Instrument pass) carry per-site bump calls of the shape
%% `counters:add(persistent_term:get({cover, Module}), Index, 1)`, so the
%% counter array must exist in `persistent_term` under `{cover, Module}` before
%% the instrumented module runs. Its teardown is therefore `cover_uncover/2`
%% (reload the original bytes, erase the counter ref), NOT anything in OTP's
%% `cover` module: `cover` exports no per-module uncover at any arity, and
%% `cover:stop/1` takes a node, so a module atom passed to it type-checks and
%% reverts nothing. The anchor's `{cover_uncover, M, Owner}` cleanup action
%% routes here.
%%
%% Ownership. `cover_instrument/5` publishes `{erly_cover_owner, Module} =>
%% {Owner, OriginalBin}` beside the counter ref, where `Owner` is a fresh
%% reference returned to the session. Reset and uncover act only for the
%% matching owner, so one session cannot replace or erase another's counters.
%% Every ownership transition of a module runs under one node-local `global`
%% lock: each rpc request runs in its own process, so the check and the
%% publication would otherwise interleave across concurrent sessions.

-define(OWNER_KEY(Module), {erly_cover_owner, Module}).

%% Start covering `Module`: compile instrumented Erlang source and hot-load
%% it. `Source` is a binary carrying the instrumented module's source text,
%% produced Rust-side by `erly_syntax::erl_ast::print_module` after the
%% `erly-syntax` Instrument pass (the printer is round-trip-faithful:
%% re-parsing through `erl_parse` yields an equivalent form list). `NumSites`
%% sizes the counter array (number of bump sites the Instrument pass
%% emitted). `OriginalBin` is the object code the session instrumented,
%% which uncover reloads.
%%
%% Under the module's lock the start refuses a module another session owns
%% (`already_covered`) and a loaded module whose code differs from
%% `OriginalBin` (`loaded_code_differs`, the md5 comparison
%% `code:module_status/1` makes), since uncover would replace the running
%% code with different code. With an `Anchor`, the owner's
%% `{cover_uncover, Module, Owner}` action is added to the anchor before
%% anything is published, so the teardown survives a lost reply; an anchor
%% that is already gone refuses the start. Only then are the owner record and
%% counter array published and the new bytecode loaded. A refused or failed
%% start publishes nothing and leaves any previous binding untouched.
%% Returns `{ok, Owner}` | `{error, Reason}`.
cover_instrument(Module, Source, NumSites, OriginalBin, Anchor)
        when is_atom(Module), is_binary(Source),
             is_integer(NumSites), NumSites >= 0, is_binary(OriginalBin),
             (Anchor =:= undefined orelse is_pid(Anchor)) ->
    try cover_compile(Module, Source) of
        {ok, Bin} ->
            Owner = make_ref(),
            Action = {cover_uncover, Module, Owner},
            %% Register cleanup on the anchor BEFORE acquiring the per-module
            %% cover lock so `cover_instrument` never holds `cover_lock(Module)`
            %% while waiting on `Anchor` (which itself acquires
            %% `cover_lock(Module)` during cleanup/nodedown).
            case register_cleanup(Anchor, Action) of
                ok ->
                    Committed = try
                        with_cover_lock(Module, fun() ->
                            cover_start(Module, Bin, NumSites, OriginalBin, Anchor, Owner)
                        end)
                    of
                        {ok, _} = Ok ->
                            {keep, Ok};
                        {error, _} = ErrRes ->
                            {retract, ErrRes}
                    catch
                        Class:Reason:Stack ->
                            _ = unregister_cleanup(Anchor, Action),
                            erlang:raise(Class, Reason, Stack)
                    end,
                    case Committed of
                        {keep, OkRes} ->
                            OkRes;
                        {retract, FailRes} ->
                            _ = unregister_cleanup(Anchor, Action),
                            FailRes
                    end;
                {error, Reason} ->
                    {error, {anchor, Reason}}
            end;
        {error, _} = Err ->
            Err
    catch
        error:Reason -> {error, Reason}
    end;
cover_instrument(_, _, _, _, _) ->
    {error, badarg}.

cover_start(Module, Bin, NumSites, OriginalBin, Anchor, Owner) ->
    case Anchor =:= undefined orelse erlang:is_process_alive(Anchor) of
        false ->
            {error, {anchor, noproc}};
        true ->
            case persistent_term:get(?OWNER_KEY(Module), undefined) of
                undefined ->
                    case loaded_code_matches(Module, OriginalBin) of
                        true ->
                            persistent_term:put(?OWNER_KEY(Module), {Owner, OriginalBin}),
                            case cover_load_instrumented(Module, Bin, NumSites) of
                                ok ->
                                    {ok, Owner};
                                {error, _} = Err ->
                                    _ = persistent_term:erase(?OWNER_KEY(Module)),
                                    Err
                            end;
                        false ->
                            {error, loaded_code_differs}
                    end;
                _ ->
                    {error, already_covered}
            end
    end.

%% Restart the counters of a module this `Owner` covers: recompile `Source`
%% and reload it with a fresh counter array. Returns `ok` | `{error,
%% not_owner}` | `{error, Reason}`; a failure leaves the previous generation
%% and its counter binding in place.
cover_reset(Module, Source, NumSites, Owner)
        when is_atom(Module), is_binary(Source),
             is_integer(NumSites), NumSites >= 0, is_reference(Owner) ->
    try cover_compile(Module, Source) of
        {ok, Bin} ->
            with_cover_lock(Module, fun() ->
                case persistent_term:get(?OWNER_KEY(Module), undefined) of
                    {Owner, _} -> cover_load_instrumented(Module, Bin, NumSites);
                    _ -> {error, not_owner}
                end
            end);
        {error, _} = Err ->
            Err
    catch
        error:Reason -> {error, Reason}
    end;
cover_reset(_, _, _, _) ->
    {error, badarg}.

with_cover_lock(Module, Fun) ->
    global:trans({{erly_cover, Module}, self()}, Fun, [node()]).

%% A module that is not loaded has no running code to differ from.
loaded_code_matches(Module, OriginalBin) ->
    try erlang:get_module_info(Module, md5) of
        MD5 -> beam_lib:md5(OriginalBin) =:= {ok, {Module, MD5}}
    catch
        error:badarg -> true
    end.

register_cleanup(undefined, _Action) ->
    ok;
register_cleanup(Anchor, Action) ->
    request_reply(Anchor, {add, Action}).

unregister_cleanup(undefined, _Action) ->
    ok;
unregister_cleanup(Anchor, Action) ->
    _ = request_reply(Anchor, {remove, Action}),
    ok.

%% Scan, parse, and compile instrumented source for `Module`.
%% Returns `{ok, Bin}` | `{error, Reason}`.
cover_compile(Module, Source) ->
    case cover_source_to_forms(Source) of
        {ok, Forms} ->
            case compile:forms(Forms, [binary, return_errors]) of
                {ok, Module, Bin} -> {ok, Bin};
                Other -> {error, {compile, Other}}
            end;
        {error, _} = Err ->
            Err
    end.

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

%% Publish a fresh counter array and load the instrumented bytecode. On load
%% failure or exception the previous `{cover, Module}` binding, if any, is
%% restored (or erased if previously absent), so a failed replacement leaves
%% the still-current previous generation with the counter ref its bumps read
%% through.
cover_load_instrumented(Module, Bin, NumSites) ->
    Prev = persistent_term:get({cover, Module}, undefined),
    Cref = counters:new(max(NumSites, 1), [write_concurrency]),
    persistent_term:put({cover, Module}, Cref),
    try code:load_binary(Module, "erly_cover_instrumented", Bin) of
        {module, Module} ->
            ok;
        {error, LoadErr} ->
            cover_restore_previous(Module, Prev),
            {error, {load, LoadErr}}
    catch
        Class:Reason ->
            cover_restore_previous(Module, Prev),
            {error, {load, {Class, Reason}}}
    end.

%% Restore the `{cover, Module}` binding a still-current previous
%% generation bumps through; erase only when there was none.
cover_restore_previous(Module, undefined) ->
    persistent_term:erase({cover, Module});
cover_restore_previous(Module, Prev) ->
    persistent_term:put({cover, Module}, Prev).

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

%% Uncover a module this `Owner` covers: reload the object code captured at
%% start, then erase the owner record and the counter ref so the array can be
%% GC'd. A module this owner does not cover (never published, or already
%% uncovered) needs nothing and returns `ok`; one another session covers
%% returns `{error, not_owner}` and is left alone. A rejected reload returns
%% the error and leaves the bindings in place: the still-current instrumented
%% code bumps through `{cover, Module}`, so disposing of the counter would
%% crash every subsequent execution of it.
%% Returns `ok` | `{error, not_owner}` | `{error, {reload, Reason}}`.
cover_uncover(Module, Owner) when is_atom(Module), is_reference(Owner) ->
    with_cover_lock(Module, fun() ->
        case persistent_term:get(?OWNER_KEY(Module), undefined) of
            {Owner, OriginalBin} ->
                case code:load_binary(Module, "erly_cover_original", OriginalBin) of
                    {module, Module} ->
                        _ = persistent_term:erase({cover, Module}),
                        _ = persistent_term:erase(?OWNER_KEY(Module)),
                        ok;
                    {error, LoadErr} ->
                        {error, {reload, LoadErr}}
                end;
            undefined ->
                ok;
            _ ->
                {error, not_owner}
        end
    end);
cover_uncover(_, _) ->
    {error, badarg}.

%% -- internals --

%% Generic fixed-timeout request/reply for RPCs whose turnaround
%% does not depend on action count (update_anchor, dismiss_anchor, and a
%% form-patch start registering its teardown).
%%
%% `Request` is `{update, NewActions}`, `{add, Action}`, `{remove, Action}`,
%% or `dismiss`; this helper builds the matching anchor message (`{update,
%% NewActions, self(), Ref}`, `{add, Action, self(), Ref}`, `{remove, Action,
%% self(), Ref}`, or `{dismiss, self(), Ref}`) carrying a fresh `Ref`. The anchor echoes
%% the ref in `{anchor_reply, Ref, Reply}`, so a reply that lands after
%% a timeout is correlated with its own invocation and can never satisfy
%% a later call from this process. The monitor is scoped to this RPC;
%% the anchor process itself owns no monitors against the consumer
%% beyond `monitor_node/2`.
request_reply(AnchorPid, Request) ->
    %% Monitor before sending so an already-dead (or concurrently
    %% dying) anchor surfaces as `{error, noproc}` immediately rather
    %% than stalling the consumer for `?REPLY_TIMEOUT_MS`.
    Ref = make_ref(),
    MRef = erlang:monitor(process, AnchorPid),
    Msg = case Request of
        {update, NewActions} -> {update, NewActions, self(), Ref};
        {add, Action} -> {add, Action, self(), Ref};
        {remove, Action} -> {remove, Action, self(), Ref};
        dismiss -> {dismiss, self(), Ref}
    end,
    AnchorPid ! Msg,
    receive
        {anchor_reply, Ref, ok} ->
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
%%   `{anchor_reply, Ref, ok}`                     -- all actions completed.
%%   `{anchor_reply, Ref, {error, {action_failures, Fs}}}` -- actions ran
%%       but one or more failed; forwarded verbatim so the Rust side can
%%       surface a typed error.
%%
%% On receive-timeout the anchor process may still be running actions
%% on the peer; the caller receives `{error, timeout}`.
request_reply_cleanup(AnchorPid, Timeout) ->
    Ref = make_ref(),
    MRef = erlang:monitor(process, AnchorPid),
    AnchorPid ! {cleanup, self(), Ref},
    receive
        {anchor_reply, Ref, ok} ->
            erlang:demonitor(MRef, [flush]),
            ok;
        {anchor_reply, Ref, {error, _} = Err} ->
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
                {dismiss, From, Ref} ->
                    From ! {anchor_reply, Ref, ok};
                {cleanup, From, Ref} ->
                    From ! cleanup_reply(Ref, run_actions_collecting(Actions))
            after 0 ->
                %% Fire-and-forget path: run all actions, swallow failures.
                %% There is no reply recipient -- the anchor exits silently.
                run_actions(Actions)
            end;
        {update, NewActions, From, Ref} ->
            From ! {anchor_reply, Ref, ok},
            anchor_loop(LocalNodeName, NewActions);
        {add, Action, From, Ref} ->
            %% A form-patch start registering its owner's teardown before it
            %% acquires the module lock or publishes anything.
            From ! {anchor_reply, Ref, ok},
            anchor_loop(LocalNodeName, Actions ++ [Action]);
        {remove, Action, From, Ref} ->
            %% A form-patch start that was refused before publishing retracts
            %% its pre-registered teardown action synchronously.
            From ! {anchor_reply, Ref, ok},
            anchor_loop(LocalNodeName, lists:delete(Action, Actions));
        {cleanup, From, Ref} ->
            %% Synchronous cleanup: collect failures and report them.
            %% Consumers receive `ok` when all actions succeed, or
            %% `{error, {action_failures, Failures}}` when one or more
            %% actions fail. Either way the anchor has run to completion.
            From ! cleanup_reply(Ref, run_actions_collecting(Actions));
        {dismiss, From, Ref} ->
            From ! {anchor_reply, Ref, ok};
        _Other ->
            %% Mailbox hygiene: a process that sits in `receive` for
            %% hours should not accumulate stray messages. Anything
            %% that doesn't match one of the contract shapes is
            %% silently discarded.
            anchor_loop(LocalNodeName, Actions)
    end.

%% Run all actions sequentially; return a list of `{Action, Reason}` pairs
%% for every action that failed, in the actions' configured order. An empty
%% list means all actions completed without error. The "skip on failure"
%% contract holds: one action failing does not prevent the rest from running.
run_actions_collecting(Actions) ->
    lists:reverse(lists:foldl(fun(Action, Acc) ->
        case run_one_result(Action) of
            ok         -> Acc;
            {error, R} -> [{Action, R} | Acc]
        end
    end, [], Actions)).

%% Build the synchronous cleanup reply for a completed action run.
cleanup_reply(Ref, []) -> {anchor_reply, Ref, ok};
cleanup_reply(Ref, Failures) -> {anchor_reply, Ref, {error, {action_failures, Failures}}}.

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
        %% `exit(Pid, kill)` is asynchronous: wait (bounded) for the
        %% worker's termination so its 'DOWN' and any late result message
        %% are consumed here instead of lingering in this mailbox after
        %% the fold advances. If the bound lapses on a pathologically
        %% unscheduled worker, `demonitor/2` with `flush` disposes of the
        %% 'DOWN' and the drain disposes of the result; the kill signal
        %% itself always terminates the worker.
        exit(Pid, kill),
        receive {'DOWN', MRef, process, Pid, _} -> ok after ?KILL_DRAIN_TIMEOUT_MS -> ok end,
        erlang:demonitor(MRef, [flush]),
        receive {Ref, _} -> ok after 0 -> ok end,
        {error, timeout}
    end.

%% Form-patch coverage teardown for one owner: reload the original object
%% code and erase the counter ref. See the `cover_uncover/2` commentary above
%% for why this is not an OTP-`cover` call. A rejected reload or another
%% owner's module raises: the teardown did not complete, and the collector
%% must record the failure rather than report the action as done.
do_action({cover_uncover, Module, Owner})
        when is_atom(Module), is_reference(Owner) ->
    case cover_uncover(Module, Owner) of
        ok -> ok;
        {error, Reason} -> erlang:error(Reason)
    end;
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

is_valid_action({cover_uncover, M, Owner}) when is_atom(M), is_reference(Owner) -> true;
is_valid_action(set_coverage_mode_none) -> true;
is_valid_action(stop_tracer) -> true;
is_valid_action({unregister_name, N}) when is_atom(N) -> true;
is_valid_action({delete_ets, T}) when is_atom(T) -> true;
is_valid_action({apply, M, F, A})
        when is_atom(M), is_atom(F), is_list(A) -> true;
is_valid_action(_) -> false.
