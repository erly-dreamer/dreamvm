%% rizer_companion -- peer-side helper for the rizer toolbox.
%%
%% Implements the contract documented in
%% `docs/crates/rizer-anchor.md` "Companion library contract".
%% The Rust side (initially rizer-anchor) loads this module onto
%% a peer at runtime via `code:load_binary/3`, then drives it
%% over rpc. The compiled .beam bytes ship in the
%% rizer-companion-beams crate as `include_bytes!()` constants
%% (one per supported peer-OTP major).
%%
%% The wire-shape protocol with the Rust side is fixed at the
%% version encoded in the `-vsn/1` attribute below. Bumping the
%% protocol version is a deliberate change that requires
%% regenerating the bundled .beams (one rebuild per OTP major in
%% the supported range) so all blobs in the matrix carry the
%% same `vsn`. The xtask `check-companion-beams` enforces that
%% the bundled .beams agree.
-module(rizer_companion).

-vsn(2).

-export([version/0,
         install_anchor/2,
         update_anchor/2,
         ping_anchor/1,
         cleanup_anchor/1,
         ets_first_keys/2]).

%% The companion protocol version this module speaks. Must equal
%% `rizer_companion_beams::COMPANION_PROTOCOL_VSN` on the Rust
%% side; `check-companion-beams` asserts the bundled .beams all
%% carry the same value.
-define(PROTOCOL_VSN, 2).

%% Per-action cap, applied inside the anchor process when
%% running the cleanup list. An action that hangs longer is
%% abandoned and the next runs (see anchor scope doc
%% "Behavioural guarantees" -- per-action 5-second timeout,
%% skip on failure, no short-circuit).
-define(ACTION_TIMEOUT_MS, 5000).

%% Cap on `update_anchor` / `cleanup_anchor` waiting for the
%% anchor process to acknowledge. Bounded by the action cap
%% above plus a small margin for the dispatch loop itself.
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
cleanup_anchor(AnchorPid) when is_pid(AnchorPid) ->
    request_reply(AnchorPid, {cleanup, self()});
cleanup_anchor(_) ->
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

%% -- internals --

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

anchor_init(LocalNodeName, Actions) ->
    erlang:monitor_node(LocalNodeName, true),
    anchor_loop(LocalNodeName, Actions).

%% The mailbox shape mirrors the loop documented in the anchor
%% scope doc. `{nodedown, LocalNodeName}` fires for any
%% disconnect cause (process exit, kill -9, network break, ...).
anchor_loop(LocalNodeName, Actions) ->
    receive
        {nodedown, LocalNodeName} ->
            run_actions(Actions);
        {update, NewActions, From} ->
            From ! {anchor_reply, ok},
            anchor_loop(LocalNodeName, NewActions);
        {cleanup, From} ->
            run_actions(Actions),
            From ! {anchor_reply, ok};
        _Other ->
            %% Mailbox hygiene: a process that sits in `receive` for
            %% hours should not accumulate stray messages. Anything
            %% that doesn't match one of the contract shapes is
            %% silently discarded.
            anchor_loop(LocalNodeName, Actions)
    end.

run_actions(Actions) ->
    lists:foreach(fun run_one/1, Actions).

%% Each action runs in a throwaway worker process with a hard
%% timeout. An action that hangs past the cap is killed and the
%% next action runs; an action that throws is swallowed (the
%% worker exits, the parent observes the `'DOWN'` and moves on).
%% No retry, no short-circuit -- "name already gone" / "table
%% already gone" is the success state for a cleanup action.
run_one(Action) ->
    Self = self(),
    Ref = make_ref(),
    {Pid, MRef} = spawn_monitor(fun() ->
        _ = (catch do_action(Action)),
        Self ! {Ref, done}
    end),
    receive
        {Ref, done} ->
            erlang:demonitor(MRef, [flush]),
            ok;
        {'DOWN', MRef, process, Pid, _Reason} ->
            ok
    after ?ACTION_TIMEOUT_MS ->
        exit(Pid, kill),
        receive {'DOWN', MRef, process, Pid, _} -> ok after 0 -> ok end,
        ok
    end.

do_action({uncover, Module}) when is_atom(Module) ->
    cover:stop(Module);
do_action(stop_tracer) ->
    _ = (catch dbg:stop()),
    _ = (catch erlang:trace(all, false, [all])),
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

is_valid_action({uncover, M}) when is_atom(M) -> true;
is_valid_action(stop_tracer) -> true;
is_valid_action({unregister_name, N}) when is_atom(N) -> true;
is_valid_action({delete_ets, T}) when is_atom(T) -> true;
is_valid_action({apply, M, F, A})
        when is_atom(M), is_atom(F), is_list(A) -> true;
is_valid_action(_) -> false.
