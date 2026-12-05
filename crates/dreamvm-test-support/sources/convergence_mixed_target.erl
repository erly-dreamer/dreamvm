%% The application-shaped mixed-loop target for the process contract in
%% docs/reference/rust-sdk/process-homes.md (ADR 0045), covering a mixed
%% Rust loop and a yielding or receiving BEAM target.
%%
%% This module is BOTH halves' BEAM side. `run/0` is a pure-BEAM differential
%% that pins what the yielding, receiving and collecting targets must observe
%% about their own identity; the individual exports are what the Rust side
%% calls in a loop from a native process, so the same committed bytes back the
%% pinned-OTP contract and the Rust-side evidence.
%%
%% The targets are deliberately not micro-benchmarks. `collect/1` allocates
%% and folds a real list (so a collection can land mid-apply) and
%% `gc_then_self/0` forces one explicitly; `sum_to/1` is the scalar arithmetic
%% helper `work/1` burns, and `work/1` itself runs long enough to be
%% preempted. `recv_then_reply/1` suspends in a receive, and `echo_loop/0` is
%% a long-lived served process used as the "real served-process call" control.
%% ADR 0045 requires identity, dictionary and mailbox to survive every one of
%% those transitions, so an apply that only ever runs a leaf function proves
%% nothing.
%%
%% OTP 29.0.5 authority:
%%   erts/emulator/beam/erl_bif_op.c   erlang:yield/0 -> a voluntary
%%     reschedule of the CURRENT process; identity is unchanged.
%%   erts/emulator/beam/erl_gc.c       erlang:garbage_collect/0 collects the
%%     calling process; pids are not rewritten by a collection.
-module(convergence_mixed_target).
-export([
    run/0,
    work/1,
    work_with_beam_sibling/1,
    fairness_sibling/0,
    mixed_linked/0,
    nested_outer/0,
    cached_policy_fun/0,
    nested_fun_outer/0,
    nested_fun_bridge/1,
    nested_fun_second_bridge/1,
    nested_fun_control/0,
    nested_bridge/0,
    nested_inner/0,
    nested_error_outer/0,
    nested_error_bridge/0,
    nested_error_inner/0,
    nested_rejected_outer/0,
    nested_rejected_bridge/0,
    nested_forbidden/0,
    nested_wait_outer/0,
    nested_wait_bridge/0,
    linked_identity/1,
    sum_to/1,
    collect/1,
    yield_then_self/0,
    gc_then_self/0,
    recv_then_reply/1,
    echo_loop/0,
    stamp/1
]).

run() ->
    Self = self(),
    {
        %% Deterministic application-shaped results the Rust loop asserts on.
        {work_0, work(0)},
        {work_5, work(5)},
        {sum_to_1000, sum_to(1000)},
        {collect_8, collect(8)},

        %% Identity survives a voluntary yield, a forced collection and a
        %% receive. These are the three transitions a process-owned apply has
        %% to keep the parent parked across.
        {yield_preserves_identity, yield_then_self() =:= Self},
        {gc_preserves_identity, gc_then_self() =:= Self},
        {receive_preserves_identity, receive_probe() =:= Self},

        %% A dictionary entry written before a yield/collection is still there
        %% after it: retained process-local state, not a per-call scratch.
        {state_survives_transitions, state_probe()},

        %% The served-process control: a real gen-server-shaped call to a
        %% SEPARATE long-lived process answers with that process's identity,
        %% not the caller's. This is the semantic control R1 item 5 requires;
        %% it must never collapse into the same-pid rows above.
        {served_call_is_a_different_process, served_probe(Self)},
        {cached_fun_retains_identity_state_and_capture, nested_fun_control()}
    }.

%% Application-shaped work: each round adds a fixed reduction batch, so enough
%% rounds give preemption under any realistic budget and every iteration counts.
work(Rounds) ->
    work(Rounds, 0).

work(0, Acc) ->
    Acc;
work(N, Acc) when N > 0 ->
    work(N - 1, Acc + sum_to(1000)).

sum_to(N) ->
    sum_to(N, 0).

sum_to(0, Acc) ->
    Acc;
sum_to(N, Acc) when N > 0 ->
    sum_to(N - 1, Acc + N).

%% Allocates a real list and folds it, so the target has live heap when a
%% collection lands mid-apply.
collect(N) ->
    lists:sum([X * X || X <- lists:seq(1, N)]).

yield_then_self() ->
    true = erlang:yield(),
    self().

gc_then_self() ->
    Live = lists:seq(1, 256),
    _ = erlang:garbage_collect(),
    256 = length(Live),
    self().

%% A receiving target: suspends until a message arrives, then answers the
%% sender. Called from BEAM and from the Rust loop.
recv_then_reply(Timeout) ->
    receive
        {ping, From, Ref} ->
            From ! {pong, Ref, self()},
            {replied, self()}
    after Timeout ->
        timeout
    end.

%% A long-lived served process. `stamp/1` is its client side.
echo_loop() ->
    receive
        {stamp, From, Ref, Payload} ->
            From ! {stamped, Ref, Payload, self()},
            echo_loop();
        {stop, From, Ref} ->
            From ! {stopped, Ref}
    end.

stamp(Payload) ->
    Pid = spawn(?MODULE, echo_loop, []),
    Ref = make_ref(),
    Pid ! {stamp, self(), Ref, Payload},
    Result =
        receive
            {stamped, Ref, Echoed, Server} -> {Echoed, Server}
        after 5000 ->
            timeout
        end,
    StopRef = make_ref(),
    Pid ! {stop, self(), StopRef},
    receive
        {stopped, StopRef} -> ok
    after 5000 ->
        ok
    end,
    Result.

receive_probe() ->
    self() ! {probe, 1},
    receive
        {probe, 1} -> self()
    after 5000 ->
        timeout
    end.

state_probe() ->
    undefined = put(mixed_state, before_transitions),
    _ = erlang:yield(),
    A = get(mixed_state),
    _ = erlang:garbage_collect(),
    B = get(mixed_state),
    self() ! {probe, 2},
    receive
        {probe, 2} -> ok
    after 5000 ->
        ok
    end,
    C = get(mixed_state),
    _ = erase(mixed_state),
    {A, B, C}.

served_probe(Self) ->
    {Payload, Server} = stamp(payload),
    {Payload, Server =/= Self}.

%% A real BEAM sibling is seated before the start witness. Progress is selected
%% inside the applied work, independently of an external executor's wake delay.
work_with_beam_sibling(Rounds) ->
    Sibling = spawn(?MODULE, fairness_sibling, []),
    work_with_sibling(Rounds, Sibling).

fairness_sibling() ->
    receive
        {apply_running, Caller} -> Caller ! {sibling_progress, self()}
    end.

work_with_sibling(Rounds, Sibling) ->
    Sibling ! {apply_running, self()},
    work_with_sibling(Rounds, 0, Sibling).

work_with_sibling(0, Acc, _Sibling) ->
    {no_sibling_progress, Acc};
work_with_sibling(Rounds, Acc, Sibling) ->
    receive
        {sibling_progress, Sibling} ->
            {sibling_progress, Acc + work(Rounds)}
    after 0 ->
        work_with_sibling(Rounds - 1, Acc + sum_to(1000), Sibling)
    end.

%% DREAM's application-linked Rust helper implements this same identity law.
%% The containing module is loaded before the application provider can run.
linked_identity(Value) -> Value.

mixed_linked() ->
    Pid = self(),
    Pid = ?MODULE:linked_identity(Pid),
    Retained = get(retained_key),
    Chosen = receive {linked_selected, Value} -> Value end,
    true = erlang:yield(),
    _ = erlang:garbage_collect(),
    Retained = get(retained_key),
    Failure = try erlang:error(mixed_failure) catch error:Reason -> Reason end,
    {Pid, ?MODULE:linked_identity(Chosen), Retained, Failure}.

%% The stock implementation and linked process-aware Rust implementation both
%% enter the same inner function in the original process.
nested_outer() ->
    Retained = {outer_root, lists:seq(1, 256)},
    put(nested_state, before),
    Inner = ?MODULE:nested_bridge(),
    {self(), Inner, get(nested_state), Retained}.

nested_bridge() -> nested_inner().

nested_inner() ->
    _ = erlang:garbage_collect(),
    true = erlang:yield(),
    put(nested_state, after_inner),
    {self(), get(retained_key)}.

nested_error_outer() -> {self(), ?MODULE:nested_error_bridge(), get(nested_state)}.

nested_error_bridge() ->
    try nested_error_inner() catch error:Reason -> Reason end.

nested_error_inner() ->
    put(nested_state, error_child),
    erlang:error(nested_error).

nested_rejected_outer() -> ?MODULE:nested_rejected_bridge().
nested_rejected_bridge() -> erlang:error(native_only).
nested_forbidden() -> true.

nested_wait_outer() ->
    Retained = {waiting_parent, lists:seq(300, 302)},
    self() ! nested_started,
    Reply = ?MODULE:nested_wait_bridge(),
    {self(), Reply, Retained}.

nested_wait_bridge() -> convergence_apply_mailbox:take_wait(nested_release).


%% A cached policy closure keeps its defining generation and captured graph.
%% The actual Rust resource stores this owned fun before it is invoked.
cached_policy_fun() ->
    Captured = {fun_capture, lists:seq(1, 256)},
    fun() ->
        _ = erlang:garbage_collect(),
        true = erlang:yield(),
        put(nested_fun_state, inside_fun),
        Reply = ?MODULE:nested_fun_second_bridge(get(cached_policy_resource)),
        put(nested_fun_state, after_second),
        _ = erlang:garbage_collect(),
        {self(), Reply, get(nested_fun_state), Captured}
    end.

nested_fun_outer() ->
    Retained = {outer_fun_root, lists:seq(300, 302)},
    receive {cached_policy, Resource} ->
        put(cached_policy_resource, Resource),
        Reply = ?MODULE:nested_fun_bridge(Resource),
        {self(), Reply, Retained}
    end.

nested_fun_bridge(_Resource) -> erlang:error(native_only).

nested_fun_second_bridge(_Resource) ->
    convergence_apply_mailbox:take_wait_started(nested_fun_release).

%% The stock oracle enters the same closure directly, with the release already
%% queued, so it pins the VALUE shape: caller identity, captured data, both
%% bridge entries and the started marker. A pre-queued release means this
%% control cannot show the closure parking mid-callback; a suspension
%% witness needs a caller that holds the release until the started marker
%% arrives. Rust resource handles are an additive host boundary, not an OTP
%% term representation.
nested_fun_control() ->
    Fun = cached_policy_fun(),
    put(cached_policy_resource, stock_control),
    self() ! {nested_fun_release, 42},
    {Pid, Reply, State, {fun_capture, Captured}} = Fun(),
    Started = receive {started, nested_fun_release} -> true after 0 -> false end,
    {Pid =:= self(), Reply =:= 42,
     State =:= after_second andalso Captured =:= lists:seq(1, 256), Started}.
