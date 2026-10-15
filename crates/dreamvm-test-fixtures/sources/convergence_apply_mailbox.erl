%% Pinned-OTP reference for the "Mailbox Rust to BEAM", "Mailbox BEAM to Rust"
%% and "Selective receive and priority" rows of the semantic evidence matrix in
%% docs/plans/rust-beam-process-convergence.md.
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
-export([run/0, take/1, take_wait/1, take_wait_started/1, post_send/0, queue_len/0, send_three/0]).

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
