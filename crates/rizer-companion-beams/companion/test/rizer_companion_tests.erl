%% EUnit tests for rizer_companion.
%%
%% Compiled and run by `cargo xtask test-companion-beams`, which uses the
%% mise-pinned erlc/erl for one OTP major (the default test target). Tests
%% should be portable across the supported peer-OTP range; pin a specific
%% major in the xtask command if a test ever needs to be version-sensitive.
%%
%% NOTE on the race fix: the F-0004 / F-0007 commit (847de884) added a
%% receive-with-after-0 drain inside the `{nodedown, _}` arm of
%% `anchor_loop/2`. The race test `nodedown_drains_pending_dismiss_test`
%% below uses `erlang:suspend_process/1` to stage both messages in the
%% mailbox before the anchor runs its first `receive`, then resumes the
%% process and verifies the dismiss arm fires (no actions run).

-module(rizer_companion_tests).

-include_lib("eunit/include/eunit.hrl").

%% ---------------------------------------------------------------------
%% version/0
%% ---------------------------------------------------------------------

version_returns_compiled_protocol_version_test() ->
    %% The companion module's `-vsn` attribute is the protocol version
    %% the Rust side checks. Bumping it is a deliberate cross-side
    %% change; this test catches accidental drift between the source
    %% and the rebuilt .beam.
    ?assertEqual(5, rizer_companion:version()).

%% ---------------------------------------------------------------------
%% Anchor race: {nodedown, _} drains {dismiss, _} pending in the mailbox
%% ---------------------------------------------------------------------
%%
%% The fix in `anchor_loop/2`:
%%
%%   {nodedown, LocalNodeName} ->
%%       receive
%%           {dismiss, From} -> From ! {anchor_reply, ok};
%%           {cleanup, From} -> ... run_actions_collecting + reply ...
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
    {ok, Anchor} = rizer_companion:install_anchor(node(), Actions),
    %% Pause the anchor to stage messages atomically.
    true = erlang:suspend_process(Anchor),
    Anchor ! {nodedown, node()},
    Anchor ! {dismiss, Self},
    true = erlang:resume_process(Anchor),
    %% Expect: dismiss arm fires, anchor replies {anchor_reply, ok},
    %% actions do NOT run.
    receive
        {anchor_reply, ok} ->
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
    {ok, Anchor} = rizer_companion:install_anchor(node(), Actions),
    true = erlang:suspend_process(Anchor),
    Anchor ! {nodedown, node()},
    Anchor ! {cleanup, Self},
    true = erlang:resume_process(Anchor),
    %% Expect: cleanup arm fires, actions run, reply lands.
    receive
        action_ran -> ok
    after 2000 ->
        error({timeout_waiting_for_action_ran, mailbox_contents()})
    end,
    receive
        {anchor_reply, ok} -> ok
    after 2000 ->
        error({timeout_waiting_for_cleanup_reply, mailbox_contents()})
    end,
    ok.

%% Empty mailbox at nodedown time falls through `after 0` and runs the
%% actions -- the original behaviour preserved.
nodedown_with_empty_mailbox_runs_actions_test() ->
    Self = self(),
    Actions = [{apply, erlang, send, [Self, action_ran]}],
    {ok, Anchor} = rizer_companion:install_anchor(node(), Actions),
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
    {ok, _Anchor} = rizer_companion:install_anchor(BogusNode, Actions),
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
