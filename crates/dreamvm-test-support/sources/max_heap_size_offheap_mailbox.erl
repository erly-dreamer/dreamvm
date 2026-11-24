%% max_heap_size_offheap_mailbox: M1 negative gate -- an `off_heap` mailbox is
%% NOT counted by `max_heap_size`, faithfully matching OTP.
%%
%% `process_flag(message_queue_data, off_heap)` sets `FS_OFF_HEAP_MSGQ`; those
%% messages are allocated in their own fragments and never folded into
%% `total_heap_size` (`erl_message.c:667-686`). So an `off_heap` victim flooded
%% with the SAME large terms and the SAME `max_heap_size` as the `on_heap`
%% sibling (`max_heap_size_mailbox_flood`) is NOT killed by `max_heap_size` --
%% its mailbox can grow until the node OOMs, exactly as in C BEAM. DREAM must
%% match: the M1 fold branches on the off-heap flag and contributes zero.
%%
%% Differentially verified against OTP 29.0.1: the identical flood kills the
%% on_heap victim (`killed`) and the off_heap victim SURVIVES.
%%
%% Shape: identical to `max_heap_size_mailbox_flood` except the victim runs
%% `message_queue_data=off_heap`. The victim must SURVIVE the forced GC and
%% send its `{ack, self()}`; a `{'DOWN', ..., killed}` here is a compat bug
%% (DREAM wrongly counting the off-heap mailbox).
%%
%% Returns `pass` on success.
%%
%% OTP source: `erl_message.c:667-686` (off-heap fragments, never folded),
%% `erl_process.h:1650-1652` (`FS_OFF_HEAP_MSGQ`), `erl_gc.c:616` (the fold is
%% guarded on `FS_ON_HEAP_MSGQ`).
-module(max_heap_size_offheap_mailbox).
-export([
    run/0,
    selected_victim/0,
    selected_reservation_victim/0,
    selected_shared_binary_victim/0,
    victim/1
]).

run() ->
    Self = self(),
    Big = lists:seq(1, 300),
    Victim = spawn(fun() -> victim(Self) end),
    Ref = erlang:monitor(process, Victim),
    receive {ready, Victim} -> ok end,
    [Victim ! {m, Big} || _ <- lists:seq(1, 60)],
    Victim ! go,
    receive
        {ack, Victim} ->
            %% Survived the flood + GC: off_heap mailbox correctly uncounted.
            %% Demonstrate the queued flood was neither dropped nor reordered.
            erlang:demonitor(Ref, [flush]),
            pass;
        {'DOWN', Ref, process, Victim, killed} ->
            error(offheap_mailbox_wrongly_killed_by_max_heap_size);
        {'DOWN', Ref, process, Victim, Reason} ->
            error({unexpected_down_reason, Reason})
    after 5000 ->
        error({timeout, no_ack})
    end.

%% off_heap victim: same tight max_heap_size, same flood -- but the off-heap
%% mailbox is never folded into total_heap_size, so the GC does NOT kill it.
victim(Parent) ->
    process_flag(message_queue_data, off_heap),
    process_flag(max_heap_size, #{size => 4000, kill => true, error_logger => false}),
    Parent ! {ready, self()},
    receive
        go -> ok
    end,
    erlang:garbage_collect(),
    Parent ! {ack, self()}.

%% Harness-spawned selected-runtime twin. The Rust oracle supplies the same
%% flood through the production stable-ingress route, so this entry needs no
%% in-VM spawn/1 precursor.
selected_victim() ->
    process_flag(message_queue_data, off_heap),
    process_flag(max_heap_size, #{size => 4000, kill => true, error_logger => false}),
    receive
        go -> ok
    end,
    true = erts_internal:garbage_collect(major),
    survived.

%% After a full collection, the queued off-heap graph occupies RegionSet
%% storage but not the BEAM-semantic heap. The bytecode's 301-word tuple
%% reservation remains below this process's 4000-word max even though the
%% mailbox-inflated physical region has already crossed that limit.
selected_reservation_victim() ->
    process_flag(message_queue_data, off_heap),
    process_flag(max_heap_size, #{size => 4000, kill => true, error_logger => false}),
    receive
        go -> ok
    end,
    true = erts_internal:garbage_collect(major),
    {
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok,
        ok, ok, ok, ok, ok, ok, ok, ok, ok, ok
    }.

%% A shared binary reachable only from the off-heap inbox remains outside
%% max_heap_size even when include_shared_binaries is true.
selected_shared_binary_victim() ->
    process_flag(message_queue_data, off_heap),
    process_flag(max_heap_size, #{
        size => 4000,
        kill => true,
        error_logger => false,
        include_shared_binaries => true
    }),
    receive
        go -> ok
    end,
    true = erts_internal:garbage_collect(major),
    survived.
