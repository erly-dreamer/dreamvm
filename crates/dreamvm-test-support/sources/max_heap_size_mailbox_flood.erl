%% max_heap_size_mailbox_flood: M1 BEAM-compat gate -- the on-heap message
%% queue is folded into `max_heap_size` by the message word-size, NOT by a
%% 1-word-per-message placeholder.
%%
%% OTP folds every `on_heap`-mode message's full word-size into
%% `total_heap_size` at GC (`erl_gc.c:616-625` -- the `FS_ON_HEAP_MSGQ` guard
%% sums `erts_msg_attached_data_size(mp)` per message). So a victim whose own
%% LIVE heap is tiny, but whose mailbox is flooded by an external sender with
%% large terms, blows past `max_heap_size` and is killed with reason `killed`
%% (`erl_gc.c:1174-1177` -> `erts_set_self_exiting(p, am_killed)`).
%%
%% This is the load-bearing compat gate: with the old `mailbox.len()`
%% undercount (1 word/message) the victim would NOT reach the limit and would
%% survive -- a silent divergence from C BEAM. With the M1 word-size fold it is
%% killed, matching OTP (verified differentially: see the probe in the M1
%% commit message / the `max_heap_size_mailbox_flood` sched test).
%%
%% Shape (mirrors the OTP differential probe exactly):
%%   1. Spawn+monitor a victim. The victim sets a tight `max_heap_size`
%%      (kill=true) and `message_queue_data=on_heap`, then PARKS on a selective
%%      `receive go` -- it does NOT consume the flood, so the {m, _} messages
%%      pile up in its mailbox.
%%   2. Flood the victim with N large terms (each a long list -> many words).
%%   3. Send `go`; the victim forces a GC. The mailbox word-size now dominates
%%      `total_heap_size` and the GC kill fires.
%%   4. Assert the monitor sees `{'DOWN', Ref, process, Victim, killed}`.
%%
%% Returns `pass` on success.
%%
%% OTP source: `erl_gc.c:616-625` (msgq fold), `erl_gc.c:1174-1177` (kill),
%% `erl_message.c:667-686` (off-heap not folded), gc_SUITE.erl:230
%% (`{'DOWN', _, process, _, killed}`).
-module(max_heap_size_mailbox_flood).
-export([run/0, selected_victim/0, victim/1]).

run() ->
    Self = self(),
    %% Each message carries a 300-element list: ~600 words on the heap, far
    %% more than the 1-word placeholder would count. 60 such messages
    %% (~36000 words) dwarf the 4000-word limit, while the victim's own live
    %% heap (a parked process) stays small.
    Big = lists:seq(1, 300),
    Victim = spawn(fun() -> victim(Self) end),
    Ref = erlang:monitor(process, Victim),
    receive {ready, Victim} -> ok end,
    [Victim ! {m, Big} || _ <- lists:seq(1, 60)],
    Victim ! go,
    receive
        {'DOWN', Ref, process, Victim, killed} ->
            pass;
        {'DOWN', Ref, process, Victim, Reason} ->
            error({wrong_down_reason, Reason});
        {ack, Victim} ->
            error(victim_not_killed)
    after 5000 ->
        error({timeout, no_down_message})
    end.

%% on_heap victim with a tight max_heap_size. Parks on `go` so the flood stays
%% queued, then forces a GC which folds the mailbox words into total_heap_size.
victim(Parent) ->
    process_flag(message_queue_data, on_heap),
    process_flag(max_heap_size, #{size => 4000, kill => true, error_logger => false}),
    Parent ! {ready, self()},
    receive
        go -> ok
    end,
    %% Force a GC: the on_heap flood folds into total_heap_size -> killed.
    erlang:garbage_collect(),
    %% If we are still alive, the fold did not fire -- report survival so the
    %% parent's assertion fails loudly instead of timing out.
    Parent ! {ack, self()}.

%% Harness-spawned selected-runtime twin. The Rust oracle supplies the same
%% flood through the production stable-ingress route, so this entry needs no
%% in-VM spawn/1 precursor.
selected_victim() ->
    process_flag(message_queue_data, on_heap),
    process_flag(max_heap_size, #{size => 4000, kill => true, error_logger => false}),
    receive
        go -> ok
    end,
    true = erts_internal:garbage_collect(major),
    survived.
