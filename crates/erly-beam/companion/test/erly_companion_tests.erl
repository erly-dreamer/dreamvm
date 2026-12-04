%% EUnit tests for erly_companion.
%%
%% Compiled and run by `cargo xtask test-companion-beams`, which compiles
%% against the LAST `[[erlang]]` row of `otp-matrix.toml` (the newest
%% pinned major); the runner takes no version argument. Tests should
%% therefore be portable across the supported peer-OTP range.
%%
%% NOTE on the race fix: the `{nodedown, _}` arm of `anchor_loop/2`
%% carries a receive-with-after-0 drain, so a `{dismiss, From, Ref}` or
%% `{cleanup, From, Ref}` already sitting in the mailbox when nodedown
%% arrives is honoured instead of losing to it. The race test
%% `nodedown_drains_pending_dismiss_test` below uses
%% `erlang:suspend_process/1` to stage both messages in the mailbox
%% before the anchor runs its first `receive`, then resumes the process
%% and verifies the dismiss arm fires (no actions run).

-module(erly_companion_tests).

-include_lib("eunit/include/eunit.hrl").

%% ---------------------------------------------------------------------
%% version/0
%% ---------------------------------------------------------------------

version_returns_compiled_protocol_version_test() ->
    %% version/0 and the module's `-vsn` attribute are two independent
    %% authorities for the protocol version the Rust side checks.
    %% Bumping it is a deliberate cross-side change; this test catches
    %% accidental drift between the two authorities in this source.
    ?assertEqual(7, erly_companion:version()),
    ?assertMatch({vsn, [7]},
                 lists:keyfind(vsn, 1, erly_companion:module_info(attributes))).

%% ---------------------------------------------------------------------
%% Cleanup actions: coverage teardown
%% ---------------------------------------------------------------------
%%
%% `do_action/1` and `is_valid_action/1` are internal, so these drive them
%% through the public surface: `install_anchor/2` runs `validate_actions/1`
%% on the list, and `cleanup_anchor/2` runs each action via
%% `run_one_result/1`.

%% The pre-vsn-6 coverage action was `{uncover, Module}`, dispatched to
%% `cover:stop(Module)`. `cover:stop/1` takes a *node*, so it reverted
%% nothing, and OTP's `cover` exports no per-module uncover at any arity
%% (upstream OTP companion behaviour). The shape is gone from the closed
%% action set and must now be rejected at validation rather than silently
%% accepted and silently doing nothing.
old_uncover_action_shape_is_rejected_test() ->
    ?assertEqual({error, {bad_action, {uncover, some_mod}}},
                 erly_companion:install_anchor(node(), [{uncover, some_mod}])).

%% The form-patch teardown action reports a rejected reload as an action
%% failure and keeps the `{cover, Module}` counter binding: the still-current
%% instrumented code bumps through that binding, so a failed teardown must
%% not strand it.
cover_uncover_action_failure_is_reported_and_binding_survives_test() ->
    Mod = erly_companion_tests_fake_mod,
    Owner = make_ref(),
    persistent_term:put({cover, Mod}, marker),
    persistent_term:put({erly_cover_owner, Mod}, {Owner, <<"not-a-beam">>}),
    Action = {cover_uncover, Mod, Owner},
    {ok, Anchor} = erly_companion:install_anchor(node(), [Action]),
    {error, {action_failures, [{Action, {reload, _}}]}} =
        erly_companion:cleanup_anchor(Anchor, 1),
    ?assertEqual(marker, persistent_term:get({cover, Mod}, absent)),
    _ = persistent_term:erase({cover, Mod}),
    _ = persistent_term:erase({erly_cover_owner, Mod}).

%% ---------------------------------------------------------------------
%% Form-patch ownership
%% ---------------------------------------------------------------------
%%
%% Each test loads generation 1 of its own module (`x() -> 1`) as the
%% running code and instruments source whose `x()` returns 2, so `Mod:x()`
%% shows which generation is live.

%% Without an anchor, the start publishes and the matching owner's uncover
%% restores the original generation and erases both bindings.
start_then_uncover_restores_original_test() ->
    Mod = erly_companion_test_cover_plain,
    Orig = load_generation(Mod, 1),
    {ok, Owner} = erly_companion:cover_instrument(Mod, cover_source(Mod, 2), 1, Orig, undefined),
    ?assertEqual(2, Mod:x()),
    ?assertEqual({ok, [1]}, erly_companion:cover_read(Mod, 1)),
    ?assertEqual(ok, erly_companion:cover_uncover(Mod, Owner)),
    ?assertEqual(1, Mod:x()),
    assert_unpublished(Mod),
    ?assertEqual(ok, erly_companion:cover_uncover(Mod, Owner)),
    forget_module(Mod).

%% A start whose reply never reaches the session still tears down: the
%% owner's action reached the anchor before publication.
anchor_registered_at_publication_survives_a_lost_reply_test() ->
    Mod = erly_companion_test_cover_anchored,
    Orig = load_generation(Mod, 1),
    {ok, Anchor} = erly_companion:install_anchor(node(), []),
    {ok, _LostOwner} =
        erly_companion:cover_instrument(Mod, cover_source(Mod, 2), 1, Orig, Anchor),
    ?assertEqual(2, Mod:x()),
    ?assertEqual(ok, erly_companion:cleanup_anchor(Anchor, 0)),
    ?assertEqual(1, Mod:x()),
    assert_unpublished(Mod),
    forget_module(Mod).

%% An anchor that already ran its teardown refuses a later start, so a
%% delayed start cannot publish after its session's cleanup.
start_after_anchor_teardown_publishes_nothing_test() ->
    Mod = erly_companion_test_cover_late,
    Orig = load_generation(Mod, 1),
    {ok, Anchor} = erly_companion:install_anchor(node(), []),
    ok = erly_companion:cleanup_anchor(Anchor, 0),
    ?assertEqual({error, {anchor, noproc}},
                 erly_companion:cover_instrument(Mod, cover_source(Mod, 2), 1, Orig, Anchor)),
    ?assertEqual(1, Mod:x()),
    assert_unpublished(Mod),
    forget_module(Mod).

%% `cover_instrument/5` registers on the anchor BEFORE acquiring the
%% per-module cover lock, so an uncover running concurrently (e.g. from the
%% anchor's cleanup path) is never blocked waiting on a start that is itself
%% waiting on the anchor.
teardown_racing_publication_undoes_it_test() ->
    Mod = erly_companion_test_cover_race,
    Orig = load_generation(Mod, 1),
    Self = self(),
    Starter = spawn(fun() ->
        Self ! {started, erly_companion:cover_instrument(Mod, cover_source(Mod, 2), 1, Orig, Self)}
    end),
    {add, {cover_uncover, Mod, Owner}, From, Ref} = receive_add(),
    %% While Starter is waiting for the anchor reply, `cover_uncover/2` must
    %% NOT block on `cover_lock(Mod)` (avoiding AB-BA deadlock with Anchor).
    ?assertEqual(ok, erly_companion:cover_uncover(Mod, Owner)),
    From ! {anchor_reply, Ref, ok},
    ?assertEqual({ok, Owner}, receive {started, R} -> R after 10000 -> error({no_start, Starter}) end),
    ?assertEqual(ok, erly_companion:cover_uncover(Mod, Owner)),
    ?assertEqual(1, Mod:x()),
    assert_unpublished(Mod),
    forget_module(Mod).

%% Concurrent cleanup of an anchor holding `{cover_uncover, Mod, PrevOwner}`
%% and a new `cover_instrument(Mod, ..., Anchor)` must not AB-BA deadlock.
cover_instrument_and_anchor_cleanup_do_not_deadlock_test() ->
    Mod = erly_companion_test_cover_no_deadlock,
    Orig = load_generation(Mod, 1),
    {ok, Anchor} = erly_companion:install_anchor(node(), []),
    {ok, _Owner1} =
        erly_companion:cover_instrument(Mod, cover_source(Mod, 2), 1, Orig, Anchor),
    Self = self(),
    spawn(fun() ->
        Self ! {inst, erly_companion:cover_instrument(Mod, cover_source(Mod, 2), 1, Orig, Anchor)}
    end),
    ?assertEqual(ok, erly_companion:cleanup_anchor(Anchor, 1)),
    InstResult = receive {inst, R} -> R after 3000 -> error(deadlock) end,
    ?assert(InstResult =:= {error, {anchor, noproc}}
            orelse InstResult =:= {error, already_covered}),
    ?assertEqual(1, Mod:x()),
    assert_unpublished(Mod),
    forget_module(Mod).

%% Two sessions starting the same module at once: one wins publication and
%% the other is refused with `{error, already_covered}`; retiring the refused
%% session's anchor leaves the winner untouched and returns `ok`.
overlapping_starts_admit_one_owner_test() ->
    Mod = erly_companion_test_cover_overlap,
    Orig = load_generation(Mod, 1),
    {ok, Anchor1} = erly_companion:install_anchor(node(), []),
    {ok, Anchor2} = erly_companion:install_anchor(node(), []),
    Self = self(),
    Start = fun(Tag, Anchor) ->
        spawn(fun() ->
            Self ! {Tag, erly_companion:cover_instrument(Mod, cover_source(Mod, 2), 1, Orig, Anchor)}
        end)
    end,
    _ = Start(first, Anchor1),
    _ = Start(second, Anchor2),
    R1 = receive {first, V1} -> V1 after 10000 -> error(no_first_start) end,
    R2 = receive {second, V2} -> V2 after 10000 -> error(no_second_start) end,
    {WinnerAnchor, LoserAnchor} = case {R1, R2} of
        {{ok, _}, {error, already_covered}} -> {Anchor1, Anchor2};
        {{error, already_covered}, {ok, _}} -> {Anchor2, Anchor1};
        Other -> error({unexpected_overlap_results, Other})
    end,
    ?assertEqual(ok, erly_companion:cleanup_anchor(LoserAnchor, 1)),
    ?assertEqual(2, Mod:x()),
    ?assertEqual(ok, erly_companion:cleanup_anchor(WinnerAnchor, 1)),
    ?assertEqual(1, Mod:x()),
    assert_unpublished(Mod),
    forget_module(Mod).

%% Reset and uncover act only for the owner that started the coverage.
reset_and_uncover_require_the_owner_test() ->
    Mod = erly_companion_test_cover_owner,
    Orig = load_generation(Mod, 1),
    {ok, Owner} = erly_companion:cover_instrument(Mod, cover_source(Mod, 2), 1, Orig, undefined),
    Cref = persistent_term:get({cover, Mod}),
    Stranger = make_ref(),
    ?assertEqual({error, not_owner}, erly_companion:cover_reset(Mod, cover_source(Mod, 2), 1, Stranger)),
    ?assertEqual({error, not_owner}, erly_companion:cover_uncover(Mod, Stranger)),
    ?assertEqual(Cref, persistent_term:get({cover, Mod})),
    ?assertEqual(2, Mod:x()),
    ?assertEqual(ok, erly_companion:cover_reset(Mod, cover_source(Mod, 2), 1, Owner)),
    ?assertNotEqual(Cref, persistent_term:get({cover, Mod})),
    ?assertEqual(ok, erly_companion:cover_uncover(Mod, Owner)),
    forget_module(Mod).

%% The running generation differs from the object code the session would
%% restore, so uncover would end on different code: the start is refused
%% and the running generation stays.
loaded_code_differing_from_the_object_refuses_start_test() ->
    Mod = erly_companion_test_cover_generations,
    _Running = load_generation(Mod, 1),
    OnPath = generation_beam(Mod, 3),
    ?assertEqual({error, loaded_code_differs},
                 erly_companion:cover_instrument(Mod, cover_source(Mod, 2), 1, OnPath, undefined)),
    ?assertEqual(1, Mod:x()),
    assert_unpublished(Mod),
    forget_module(Mod).

%% A failed reset leaves the previous generation's counter binding and its
%% live bumps untouched instead of overwriting or erasing it.
failed_reset_restores_previous_counter_binding_test() ->
    Mod = erly_companion_test_reinstrument,
    Orig = load_generation(Mod, 1),
    {ok, Owner} = erly_companion:cover_instrument(Mod, cover_source(Mod, 2), 1, Orig, undefined),
    Cref = persistent_term:get({cover, Mod}),
    ok = counters:add(Cref, 1, 7),
    BadSrc = <<"-module(erly_companion_test_reinstrument). "
               "-export([x/0]). x() -> missing_function().">>,
    {error, {compile, _}} = erly_companion:cover_reset(Mod, BadSrc, 1, Owner),
    ?assertEqual(Cref, persistent_term:get({cover, Mod}, absent)),
    ?assertEqual({ok, [7]}, erly_companion:cover_read(Mod, 1)),
    ?assertEqual(ok, erly_companion:cover_uncover(Mod, Owner)),
    forget_module(Mod).

generation_beam(Mod, Value) ->
    {ok, Mod, Bin} =
        compile:forms([{attribute, 1, module, Mod},
                       {attribute, 2, export, [{x, 0}]},
                       {function, 3, x, 0, [{clause, 3, [], [], [{integer, 3, Value}]}]}],
                      [binary]),
    Bin.

load_generation(Mod, Value) ->
    Bin = generation_beam(Mod, Value),
    {module, Mod} = code:load_binary(Mod, "erly_companion_test", Bin),
    Bin.

%% Instrumented source: `x()` bumps the first counter and returns `Value`.
cover_source(Mod, Value) ->
    iolist_to_binary(io_lib:format(
        "-module(~s). -export([x/0]). "
        "x() -> counters:add(persistent_term:get({cover, ~s}), 1, 1), ~b.",
        [Mod, Mod, Value])).

assert_unpublished(Mod) ->
    ?assertEqual(absent, persistent_term:get({cover, Mod}, absent)),
    ?assertEqual(absent, persistent_term:get({erly_cover_owner, Mod}, absent)).

forget_module(Mod) ->
    _ = code:purge(Mod),
    _ = code:delete(Mod),
    _ = code:purge(Mod),
    ok.

receive_add() ->
    receive
        {add, _, _, _} = Add -> Add
    after 10000 ->
        error(no_teardown_registration)
    end.

%% Public update_anchor/2 replaces the cleanup action list synchronously
%% and returns `ok`, so a subsequent cleanup runs the new actions rather
%% than the old ones.
update_anchor_replaces_actions_test() ->
    Self = self(),
    OldAction = {apply, erlang, send, [Self, old_action_ran]},
    NewAction = {apply, erlang, send, [Self, new_action_ran]},
    {ok, Anchor} = erly_companion:install_anchor(node(), [OldAction]),
    ?assertEqual(ok, erly_companion:update_anchor(Anchor, [NewAction])),
    ?assertEqual(ok, erly_companion:cleanup_anchor(Anchor, 1)),
    receive
        new_action_ran -> ok
    after 2000 ->
        error({timeout_waiting_for_new_action, mailbox_contents()})
    end,
    receive
        old_action_ran -> error(old_action_ran_after_update)
    after 100 ->
        ok
    end.

%% Public dismiss_anchor/1 stops the anchor synchronously without running
%% its registered cleanup actions.
dismiss_anchor_stops_without_running_actions_test() ->
    Self = self(),
    Action = {apply, erlang, send, [Self, dismissed_action_ran]},
    {ok, Anchor} = erly_companion:install_anchor(node(), [Action]),
    MRef = erlang:monitor(process, Anchor),
    ?assertEqual(ok, erly_companion:dismiss_anchor(Anchor)),
    receive
        {'DOWN', MRef, process, Anchor, _} -> ok
    after 2000 ->
        error(anchor_did_not_exit_after_dismiss)
    end,
    ?assertEqual({error, noproc}, erly_companion:dismiss_anchor(Anchor)),
    receive
        dismissed_action_ran -> error(actions_ran_despite_dismiss)
    after 100 ->
        ok
    end.

%% A late `{anchor_reply, OldRef, ...}` sitting in the caller's mailbox
%% from a previous timed-out call must not satisfy a subsequent
%% `update_anchor/2`, `dismiss_anchor/1`, or `cleanup_anchor/2`.
late_reply_does_not_misroute_test() ->
    StaleRef1 = make_ref(),
    StaleRef2 = make_ref(),
    self() ! {anchor_reply, StaleRef1, ok},
    self() ! {anchor_reply, StaleRef2, {error, {action_failures, []}}},
    BadAction = {delete_ets, no_such_table_late_reply_test},
    {ok, Anchor} = erly_companion:install_anchor(node(), []),
    ?assertEqual(ok, erly_companion:update_anchor(Anchor, [BadAction])),
    ?assertMatch(
        {error, {action_failures, [{BadAction, badarg}]}},
        erly_companion:cleanup_anchor(Anchor, 1)
    ),
    %% A dead anchor must return `{error, noproc}` even with a stale `ok`
    %% reply in the caller's mailbox.
    ?assertEqual({error, noproc}, erly_companion:dismiss_anchor(Anchor)),
    %% Both stale messages must remain untouched in the mailbox; drain them.
    receive
        {anchor_reply, StaleRef1, ok} -> ok
    after 0 ->
        error(stale_ok_reply_was_consumed)
    end,
    receive
        {anchor_reply, StaleRef2, {error, {action_failures, []}}} -> ok
    after 0 ->
        error(stale_error_reply_was_consumed)
    end.

%% The native teardown. `code:set_coverage_mode/1` is OTP 27+; on this
%% test major it runs for real, and on an OTP 26 peer `do_action/1`
%% degrades the resulting `undef` to `ok` so the rest of the cleanup list
%% still runs. Either way the action reports success, never
%% `{error, {action_failures, _}}`.
set_coverage_mode_none_action_succeeds_test() ->
    Actions = [set_coverage_mode_none],
    {ok, Anchor} = erly_companion:install_anchor(node(), Actions),
    ?assertEqual(ok, erly_companion:cleanup_anchor(Anchor, length(Actions))).

%% Reported action failures are collected without short-circuiting the
%% run and arrive in the actions' configured order.
action_failures_are_reported_in_action_order_test() ->
    %% {delete_ets, gone} fails with badarg (table already gone);
    %% the apply action in the middle succeeds.
    OkAction = {apply, erlang, phash2, [1]},
    Bad1 = {delete_ets, no_such_table_first},
    Bad3 = {delete_ets, no_such_table_third},
    Actions = [Bad1, OkAction, Bad3],
    {ok, Anchor} = erly_companion:install_anchor(node(), Actions),
    {error, {action_failures, [{Bad1, badarg}, {Bad3, badarg}]}} =
        erly_companion:cleanup_anchor(Anchor, length(Actions)),
    ok.

%% ---------------------------------------------------------------------
%% Anchor race: {nodedown, _} drains {dismiss, _} pending in the mailbox
%% ---------------------------------------------------------------------
%%
%% The fix in `anchor_loop/2`:
%%
%%   {nodedown, LocalNodeName} ->
%%       receive
%%           {dismiss, From, Ref} -> From ! {anchor_reply, Ref, ok};
%%           {cleanup, From, Ref} -> ... run_actions_collecting + reply ...
%%       after 0 ->
%%           run_actions(Actions)
%%       end;
%%
%% guarantees that if the consumer's `{dismiss, _}` is already in the
%% mailbox when the anchor processes `{nodedown, _}`, the explicit
%% decision wins -- actions do NOT run.
%%
%% To exercise this without a real cluster, we use `erlang:suspend_process/1`
%% to pause the anchor process before it enters `receive`, hand-stage both
%% messages in its mailbox in the order that the bug would prefer
%% ({nodedown, _} first), then resume and verify the dismiss arm fires.
nodedown_drains_pending_dismiss_test() ->
    Self = self(),
    %% An action that signals back if it runs: if actions run despite
    %% the dismiss, `action_ran` lands in Self's mailbox and the test
    %% fails.
    Actions = [{apply, erlang, send, [Self, action_ran]}],
    %% Install the anchor against the local node so the kernel's real
    %% nodedown never fires (we are the local node; we are not going
    %% anywhere). The race signal is a hand-injected `{nodedown, _}`.
    {ok, Anchor} = erly_companion:install_anchor(node(), Actions),
    %% Pause the anchor to stage messages atomically.
    true = erlang:suspend_process(Anchor),
    Ref = make_ref(),
    Anchor ! {nodedown, node()},
    Anchor ! {dismiss, Self, Ref},
    true = erlang:resume_process(Anchor),
    %% Expect: dismiss arm fires, anchor replies {anchor_reply, Ref, ok},
    %% actions do NOT run.
    receive
        {anchor_reply, Ref, ok} ->
            ok
    after 2000 ->
        error({timeout_waiting_for_dismiss_reply, mailbox_contents()})
    end,
    %% Verify actions did not run: the action's signal must be absent
    %% from the mailbox the action targets.
    receive
        action_ran ->
            error(actions_ran_despite_dismiss_winning_race)
    after 100 ->
        ok
    end,
    ok.

%% Same race shape with the `{cleanup, _}` message instead of `{dismiss, _}`.
%% When cleanup is staged before nodedown is processed, the cleanup arm
%% runs the actions and replies. We assert both effects.
nodedown_drains_pending_cleanup_test() ->
    Self = self(),
    %% An action that always succeeds and signals back.
    Actions = [{apply, erlang, send, [Self, action_ran]}],
    {ok, Anchor} = erly_companion:install_anchor(node(), Actions),
    true = erlang:suspend_process(Anchor),
    Ref = make_ref(),
    Anchor ! {nodedown, node()},
    Anchor ! {cleanup, Self, Ref},
    true = erlang:resume_process(Anchor),
    %% Expect: cleanup arm fires, actions run, reply lands.
    receive
        action_ran -> ok
    after 2000 ->
        error({timeout_waiting_for_action_ran, mailbox_contents()})
    end,
    receive
        {anchor_reply, Ref, ok} -> ok
    after 2000 ->
        error({timeout_waiting_for_cleanup_reply, mailbox_contents()})
    end,
    ok.

%% Empty mailbox at nodedown time falls through `after 0` and runs the
%% actions -- the original behaviour preserved.
nodedown_with_empty_mailbox_runs_actions_test() ->
    Self = self(),
    Actions = [{apply, erlang, send, [Self, action_ran]}],
    {ok, Anchor} = erly_companion:install_anchor(node(), Actions),
    %% No suspend; just send nodedown. Anchor's receive picks it up and
    %% the after-0 drain finds nothing -> run_actions runs.
    Anchor ! {nodedown, node()},
    receive
        action_ran -> ok
    after 2000 ->
        error({timeout_waiting_for_action_ran, mailbox_contents()})
    end,
    ok.

%% ---------------------------------------------------------------------
%% Anchor init: monitor_node notalive guard
%% ---------------------------------------------------------------------
%%
%% The fix wraps `erlang:monitor_node(LocalNodeName, true)` in a
%% try-catch error:notalive arm. If the local node becomes not-alive
%% between spawn and the monitor_node call (e.g. net_kernel:stop()
%% races), the anchor honors the cleanup contract immediately rather
%% than crashing silently.
%%
%% Testing the literal notalive path directly requires net_kernel:stop,
%% which is hostile to the rest of the test suite. We test the
%% observable behaviour via a proxy: passing a bogus node name that is
%% guaranteed not to be connected. With the local node alive,
%% monitor_node/2 does NOT raise notalive (notalive fires only when
%% the LOCAL node isn't alive, per dist.c:6510-6512); instead it traps
%% to dmonitor_node/3 (erlang.erl:12546-12548) which sends an immediate
%% {nodedown, Node} to the calling process. The anchor receives the
%% nodedown and runs actions. The observable end-state ("actions run
%% when the anchor cannot establish a real node monitor") is the
%% target invariant; this test does not exercise the literal
%% catch error:notalive arm in anchor_init.
monitor_node_notalive_runs_actions_test() ->
    Self = self(),
    Actions = [{apply, erlang, send, [Self, action_ran]}],
    %% A bogus node name guaranteed to be not-alive.
    BogusNode = 'definitely_not_alive_test@nowhere.invalid',
    %% install_anchor returns {ok, Pid}; monitor_node does NOT raise
    %% notalive here because the LOCAL node is alive. The monitor traps
    %% to the disconnected-peer path, which sends {nodedown, BogusNode}
    %% immediately, and the anchor runs the actions and exits. The
    %% literal catch error:notalive arm in anchor_init is NOT exercised
    %% by this fixture (see the header comment above).
    {ok, _Anchor} = erly_companion:install_anchor(BogusNode, Actions),
    receive
        action_ran -> ok
    after 2000 ->
        error({timeout_waiting_for_action_ran_after_notalive, mailbox_contents()})
    end,
    ok.

%% ---------------------------------------------------------------------
%% Helpers
%% ---------------------------------------------------------------------

mailbox_contents() ->
    {messages, Msgs} = erlang:process_info(self(), messages),
    Msgs.
