%% EUnit tests for erly_companion.
%%
%% Compiled and run by `cargo xtask test-companion-beams`, which uses the
%% mise-pinned erlc/erl for one OTP major (the default test target). Tests
%% should be portable across the supported peer-OTP range; pin a specific
%% major in the xtask command if a test ever needs to be version-sensitive.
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
    %% The companion module's `-vsn` attribute is the protocol version
    %% the Rust side checks. Bumping it is a deliberate cross-side
    %% change; this test catches accidental drift between the source
    %% and the rebuilt .beam.
    ?assertEqual(6, erly_companion:version()).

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
    persistent_term:put({cover, Mod}, marker),
    Action = {cover_uncover, Mod, <<"not-a-beam">>},
    {ok, Anchor} = erly_companion:install_anchor(node(), [Action]),
    {error, {action_failures, [{Action, {reload, _}}]}} =
        erly_companion:cleanup_anchor(Anchor, 1),
    ?assertEqual(marker, persistent_term:get({cover, Mod}, absent)).

%% The success path: a teardown whose reload is accepted erases the
%% counter binding and reports `ok` through the cleanup fold.
cover_uncover_action_succeeds_and_erases_counter_ref_test() ->
    Mod = erly_companion_test_uncover_ok,
    {ok, Mod, Bin} =
        compile:forms([{attribute, 1, module, Mod},
                       {attribute, 2, export, [{x, 0}]},
                       {function, 3, x, 0, [{clause, 3, [], [], [{integer, 3, 1}]}]}],
                      [binary]),
    {module, Mod} = code:load_binary(Mod, "erly_companion_test", Bin),
    persistent_term:put({cover, Mod}, marker),
    Actions = [{cover_uncover, Mod, Bin}],
    {ok, Anchor} = erly_companion:install_anchor(node(), Actions),
    ok = erly_companion:cleanup_anchor(Anchor, length(Actions)),
    ?assertEqual(absent, persistent_term:get({cover, Mod}, absent)).

%% A failed re-instrument leaves the previous generation's counter
%% binding and its live bumps untouched instead of overwriting or erasing it.
failed_reinstrument_restores_previous_counter_binding_test() ->
    Mod = erly_companion_test_reinstrument,
    GoodSrc = <<"-module(erly_companion_test_reinstrument). "
                "-export([x/0]). x() -> 1.">>,
    {ok, Mod} = erly_companion:cover_instrument(Mod, GoodSrc, 1),
    Cref = persistent_term:get({cover, Mod}),
    ok = counters:add(Cref, 1, 7),
    BadSrc = <<"-module(erly_companion_test_reinstrument). "
               "-export([x/0]). x() -> missing_function().">>,
    {error, {compile, _}} = erly_companion:cover_instrument(Mod, BadSrc, 1),
    ?assertEqual(Cref, persistent_term:get({cover, Mod}, absent)),
    ?assertEqual({ok, [7]}, erly_companion:cover_read(Mod, 1)).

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
    %% An action that signals back if it runs. If actions run despite the
    %% dismiss, this message lands and the test fails.
    RecordPid = spawn(fun() ->
        receive
            stop -> ok
        after 5000 ->
            ok
        end
    end),
    Actions = [{apply, erlang, send, [RecordPid, action_ran]}],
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
    %% Verify actions did not run.
    receive
        action_ran ->
            error(actions_ran_despite_dismiss_winning_race)
    after 100 ->
        ok
    end,
    RecordPid ! stop,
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
    %% install_anchor returns {ok, Pid} even though monitor_node will
    %% raise notalive; the try-catch arm makes the anchor run actions
    %% immediately and exit.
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
