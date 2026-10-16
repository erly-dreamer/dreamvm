%% Pinned-OTP reference for the "Mailbox Rust to BEAM", "Mailbox BEAM to Rust"
%% and "Selective receive and priority" semantics under the process contract in
%% docs/design/process/rust-beam-process-convergence.md.
%%
%% ADR 0045 selects ONE ordered mailbox and ONE receive cursor shared by the
%% Rust and BEAM sides of a process. Pure BEAM already has that property by
%% construction, so this fixture is the statement of the contract: it pins the
%% exact ordering, visibility, `message_queue_len` and save-position facts that
%% a converged native process must reproduce when the apply boundary is
%% crossed in the middle of a receive sequence.
%%
%% Everything returned is an ordering or a count, never a pid or a ref, so the
%% term is byte-identical across VMs and runs.
%%
%% OTP 29.0.5 authority:
%%   erts/emulator/beam/erl_proc_sig_queue.c -- one signal queue per process;
%%     receive scans the queue in arrival order from the save pointer.
%%   erts/emulator/beam/beam_common.c        -- remove_message / loop_rec_end
%%     move the save pointer; an apply does not touch it.
%%   erts/emulator/beam/erl_bif_info.c  process_info_aux (am_message_queue_len)
-module(convergence_apply_mailbox).
-export([run/0, take/1, take_wait/1, take_wait_started/1, post_send/0, queue_len/0, send_three/0,
         priority_trace_wait/1, priority_trace_readback/0,
         start_priority_trace_control/1, priority_trace_control_result/0,
         run_priority_trace_handoff/0]).

run() ->
    Self = self(),

    %% (1) BEAM -> applied target: a message already in the queue when the
    %% apply starts is consumed by the applied code with no requeue and no
    %% second delivery.
    Self ! {pre, 1},
    Pre = apply(?MODULE, take, [pre]),
    PreLeft = queue_len(),

    %% (2) applied target -> BEAM: a self-send performed inside the apply is
    %% the caller's next eligible message once the apply returns.
    ok = apply(?MODULE, post_send, []),
    Post = receive {post, V} -> {got, V} after 0 -> nothing end,

    %% (3) FIFO across the boundary: sends made before, inside and after one
    %% apply arrive in issue order.
    Self ! {ord, 1},
    ok = apply(?MODULE, send_three, []),
    Self ! {ord, 5},
    Order = drain_ord([]),

    %% (4) `message_queue_len` read INSIDE the apply reports the caller's
    %% queue, not a private one. A split mailbox reports 0 here.
    Self ! {len, a},
    Self ! {len, b},
    LenInside = apply(?MODULE, queue_len, []),
    _ = drain_len([]),

    %% (5) A selective receive's save position survives an apply issued
    %% between the selective receive and the receive of the skipped messages.
    Self ! {sel, a},
    Self ! {sel, b},
    Self ! {sel, c},
    SelB = receive {sel, b} -> b after 0 -> nothing end,
    LenAfterSelective = apply(?MODULE, queue_len, []),
    SelRest = drain_sel([]),

    %% (6) A receive with a timeout that runs an apply in its body still sees
    %% the remaining queue in order afterwards.
    Self ! {tmo, 1},
    Self ! {tmo, 2},
    TmoFirst = receive {tmo, N} -> apply(?MODULE, take, [tmo]) + N after 100 -> nothing end,

    {
        {pre_visible_to_applied_code, Pre},
        {pre_not_redelivered, PreLeft},
        {post_send_visible_to_caller, Post},
        {fifo_across_apply, Order},
        {queue_len_inside_apply, LenInside},
        {selective_receive_picked, SelB},
        {queue_len_after_selective, LenAfterSelective},
        {skipped_messages_still_in_order, SelRest},
        {apply_inside_receive_body, TmoFirst}
    }.

%% Consume one {Tag, V} message from the CALLING process's mailbox.
take(Tag) ->
    receive
        {Tag, V} -> V
    after 0 ->
        empty
    end.

post_send() ->
    self() ! {post, 42},
    ok.

queue_len() ->
    {message_queue_len, N} = erlang:process_info(self(), message_queue_len),
    N.

send_three() ->
    Self = self(),
    Self ! {ord, 2},
    Self ! {ord, 3},
    Self ! {ord, 4},
    ok.

drain_ord(Acc) ->
    receive
        {ord, N} -> drain_ord([N | Acc])
    after 0 ->
        lists:reverse(Acc)
    end.

drain_len(Acc) ->
    receive
        {len, V} -> drain_len([V | Acc])
    after 0 ->
        lists:reverse(Acc)
    end.

drain_sel(Acc) ->
    receive
        {sel, V} -> drain_sel([V | Acc])
    after 0 ->
        lists:reverse(Acc)
    end.

%% A receiving target for an owned callback's live parent-close controls.
take_wait(Tag) -> receive {Tag, Value} -> Value end.


%% An execution witness for terminal controls through multiple parked callers.
take_wait_started(Tag) ->
    self() ! {started, Tag},
    take_wait(Tag).


%% The same controller drives the ordinary OTP worker and the native same-pid
%% apply consumer. Its ready message is issued by the applied target while the
%% original parent is parked. Receive tracing observes arrival, independently
%% of the later selective receive and native mailbox consumption.
priority_trace_wait(Controller) ->
    Alias = alias([priority]),
    Controller ! {handoff_ready, self(), Alias},
    receive handoff_prefix_seen -> Controller ! {handoff_prefix_seen, self()} end,
    receive handoff_release -> priority_trace_readback() end.

priority_trace_readback() ->
    {priority_messages, true} = process_info(self(), priority_messages),
    {self(), get(handoff_dictionary), true}.

start_priority_trace_control(Target) ->
    spawn(fun() ->
        try priority_trace_control(Target)
        catch Class:Reason:Stack ->
            Target ! {handoff_control, {Class, Reason, Stack}}
        end
    end).

priority_trace_control(Target) ->
    receive {handoff_ready, Target, Alias} ->
        First = spawn(fun() -> handoff_trace_sink([]) end),
        Second = spawn(fun() -> handoff_trace_sink([]) end),
        %% The target acknowledges the later marker while the alias stays
        %% unread. This pins processing before enable without a scheduling race.
        ok = erlang:send(Alias, handoff_before_enable, [priority]),
        Target ! handoff_prefix_seen,
        receive {handoff_prefix_seen, Target} -> ok end,
        1 = erlang:trace(Target, true, ['receive', {tracer, First}]),
        Target ! handoff_before,
        handoff_trace_barrier(Target),
        1 = erlang:trace(Target, false, [all]),
        1 = erlang:trace(Target, true, ['receive', {tracer, Second}]),
        ok = erlang:send(Alias, handoff_priority, [priority]),
        Target ! handoff_after,
        Target ! handoff_release,
        handoff_trace_barrier(Target),
        1 = erlang:trace(Target, false, [all]),
        [{trace, Target, 'receive', handoff_before}] = handoff_trace_events(First),
        [{trace, Target, 'receive', handoff_priority},
         {trace, Target, 'receive', handoff_after},
         {trace, Target, 'receive', handoff_release}] = handoff_trace_events(Second),
        Target ! {handoff_control, ok}
    end.

handoff_trace_barrier(Target) ->
    Ref = erlang:trace_delivered(Target),
    receive {trace_delivered, Target, Ref} -> ok end.

handoff_trace_sink(Events) ->
    receive
        {handoff_events, From} -> From ! {handoff_events, lists:reverse(Events)};
        Event -> handoff_trace_sink([Event | Events])
    end.

handoff_trace_events(Tracer) ->
    Tracer ! {handoff_events, self()},
    receive {handoff_events, Events} -> Events end.

priority_trace_control_result() ->
    receive {handoff_control, Result} -> Result end.

%% This is the pinned OTP counterpart. The Rust consumer replaces only this
%% worker's outer body, including its receives after the applied child returns.
run_priority_trace_handoff() ->
    Parent = self(),
    Worker = spawn(fun() ->
        put(handoff_dictionary, retained),
        self() ! handoff_unread,
        receive {handoff_controller, Controller} ->
            {Self, retained, true} = priority_trace_wait(Controller),
            true = Self =:= self(),
            {Self, retained, true} = priority_trace_readback(),
            [handoff_before_enable, handoff_priority, handoff_unread,
             handoff_before, handoff_after] =
                [receive Message -> Message end || _ <- lists:seq(1, 5)],
            ok = priority_trace_control_result(),
            Parent ! handoff_complete
        end
    end),
    Controller = start_priority_trace_control(Worker),
    Worker ! {handoff_controller, Controller},
    receive handoff_complete -> ok end.
