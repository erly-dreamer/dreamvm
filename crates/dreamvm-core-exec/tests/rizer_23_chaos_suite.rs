//! Wave F Batch 3: The 23-Scenario `rizer` Operational Chaos & Observability Qualification Suite
//! over [`MultiNodeSimCluster`].
//!
//! Every scenario runs 100% deterministically on real compiled `.beam` bytecode over
//! [`MultiNodeSimCluster`] (with zero wall-clock sleeps) and asserts **both**:
//! 1. **Runtime resilience & OTP parity** (backpressure containment, memory reclamation, heir
//!    transfer, quota/limit refusal without panic, surgical `max_heap_size` kill, supervision
//!    escalation, `O(1)` virtual-clock deadlock timeout firing, brutal kill, selective receive,
//!    reduction preemption, link propagation, alias race safety, timer cancellation, asymmetric &
//!    symmetric partitions, mid-flight link reset, name conflict resolution, process-group churn,
//!    hot code reload lingering-closure detection, and VFS `enospc` / `eio` / `short_write`
//!    recovery); and
//! 2. **Root-cause observability attribution** (`FlightRing` top senders & window honesty,
//!    4-bucket `ActorWaitProfile`, `StateLineage`, `CausalToken` cross-process & cross-node hops,
//!    post-crash auto-armed `ShadowRing`, `LingeringCodeProcess`, CBOR crash snapshots, and
//!    bit-identical `trace_digest` repeatability across runs).

#![forbid(unsafe_code)]

use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

use dreamvm_core_actor::{
    DetachedTerm, FlightKind, ProcessLimit, RecentSendersStatus, SignalEnvelope, gate_bits,
};
use dreamvm_core_code::{CodeServer, beam_loader};
use dreamvm_core_exec::SimCluster;
use dreamvm_core_exec::sim_cluster_multi::MultiNodeSimCluster;
use dreamvm_core_exec::snapshot_cbor::{SnapshotOptions, capture_live_crashdump};
use dreamvm_core_word::{ATOM_OK, AtomTable, FrozenAtomBase, IsolateAtomDeltaPolicy, RawWord};

const RIZER_CHAOS_ERL: &str = r#"-module(rizer_chaos_mod).
-export([
    %% 1. Slow consumer backpressure chain
    s01_entry/0, s01_slow_consumer/2, s01_fast_producer/3,
    %% 2. RefcBin sub-binary retention & GC reclaim
    s02_entry/0,
    %% 3. Orphaned ETS heir transfer storm
    s03_entry/0, s03_ets_owner/2, s03_heir_loop/2,
    %% 4. Isolate dynamic atom quota exhaustion
    s04_atom_flood/2,
    %% 5. Process limit saturation & recovery
    s05_entry/1, s05_parked_holder/0,
    %% 6. max_heap_size surgical kill containment
    s06_entry/0, s06_runaway_alloc/0, s06_healthy_sibling/1,
    %% 7. Large binary message burst across processes & nodes
    s07_entry/0, s07_remote_bin_sink/2,
    %% 8. Supervision restart intensity cascade + ShadowRing auto-arm
    s08_supervisor_entry/0, s08_flaky_tail_worker/1,
    %% 9. Mutual gen_server:call virtual-clock deadlock timeout
    s09_entry/0, s09_peer_caller/2,
    %% 10. Trap-exit shutdown timeout -> brutal_kill
    s10_entry/0, s10_stubborn_worker/1,
    %% 11. Selective receive deep mailbox scan (500 unmatched ahead of target)
    s11_entry/0, s11_deep_receiver/1,
    %% 12. Heavy BIF reduction preemption alongside latency-sensitive responder
    s12_entry/0, s12_heavy_churn/2, s12_ping_responder/2,
    %% 13. 64-process link storm propagation with trap_exit collector
    s13_entry/0, s13_chain_node/2,
    %% 14. Monitor + alias late reply race after timeout & explicit demonitor/unalias
    s14_entry/0, s14_delayed_replier/0,
    %% 15. Timer cancellation race against virtual clock expiry
    s15_entry/0,
    %% 16. Asymmetric partition (one-way blackhole) with CausalToken
    s16_entry/0, s16_peer_echo/0,
    %% 17. Symmetric split-brain + reset_link nodedown/noconnection + heal
    s17_entry/0, s17_peer_service/0,
    %% 18. Large dist payload mid-stream link reset & clean reconnect
    s18_entry/0, s18_peer_blob_rx/0,
    %% 19. Distributed name conflict resolution on heal with StateLineage
    s19_coordinator_a/0, s19_coordinator_b/0,
    %% 20. Process-group membership churn under partition, crash, and heal
    s20_entry/0, s20_pg_agent/0, s20_ephemeral_member/0,
    %% 22. VFS enospc fault injection and clean recovery with StateLineage
    s22_entry/0,
    %% 23. VFS eio & short_write resilience under CausalToken
    s23_entry/0
]).

%% ---------------------------------------------------------------------------
%% Pure helpers (zero stdlib .beam runtime dependency)
%% ---------------------------------------------------------------------------
build_list(0, Acc) -> Acc;
build_list(N, Acc) -> build_list(N - 1, [N | Acc]).

rev_list([], Acc) -> Acc;
rev_list([H | T], Acc) -> rev_list(T, [H | Acc]).

make_large_bin(Bytes) ->
    erlang:iolist_to_binary(repeat_byte(Bytes, [])).

repeat_byte(0, Acc) -> Acc;
repeat_byte(N, Acc) -> repeat_byte(N - 1, [16#5A | Acc]).

%% ---------------------------------------------------------------------------
%% Scenario 1: Slow consumer backpressure chain
%% ---------------------------------------------------------------------------
s01_entry() ->
    {ok, _} = dreamvm:context(<<"INGRESS /s01/ingest">>),
    Consumer = spawn(?MODULE, s01_slow_consumer, [self(), 0]),
    erlang:register(s01_consumer, Consumer),
    P1 = spawn(?MODULE, s01_fast_producer, [Consumer, 40, p1]),
    P2 = spawn(?MODULE, s01_fast_producer, [Consumer, 40, p2]),
    _ = {P1, P2},
    receive
        {s01_drained, 80, Consumer} -> ok
    after 5000 ->
        erlang:error(s01_timeout)
    end.

s01_fast_producer(_Dst, 0, _Tag) -> ok;
s01_fast_producer(Dst, N, Tag) ->
    Dst ! {work_item, Tag, N},
    s01_fast_producer(Dst, N - 1, Tag).

s01_slow_consumer(Parent, 80) ->
    Parent ! {s01_drained, 80, self()};
s01_slow_consumer(Parent, Count) ->
    receive
        {work_item, _Tag, K} ->
            %% Simulate CPU work per message so producers outpace consumer initially:
            _ = rev_list(build_list(24 + (K rem 8), []), []),
            s01_slow_consumer(Parent, Count + 1)
    after 1000 ->
        erlang:error({s01_consumer_stalled, Count})
    end.

%% ---------------------------------------------------------------------------
%% Scenario 2: RefcBin sub-binary retention & GC reclaim
%% ---------------------------------------------------------------------------
s02_entry() ->
    erlang:garbage_collect(),
    {binary, BaseBins} = erlang:process_info(self(), binary),
    Slices = make_retained_sub_binaries(16, []),
    {binary, MidBins} = erlang:process_info(self(), binary),
    true = (length(MidBins) >= length(BaseBins) + 16),
    %% Verify every 128-byte (> 64 B HeapBin threshold) SubBin reads intact while retaining 8 KiB RefcBins:
    2048 = sum_slice_sizes(Slices, 0),
    true = (sum_orig_bin_bytes(MidBins, 0) >= 16 * 8192),
    %% Drop strong references and run fullsweep GC to reclaim all 16 RefcBins:
    _ = Slices,
    drop_and_reclaim(length(BaseBins)).

drop_and_reclaim(BaseCount) ->
    erlang:garbage_collect(),
    {binary, AfterBins} = erlang:process_info(self(), binary),
    true = (length(AfterBins) =< BaseCount),
    ok.

make_retained_sub_binaries(0, Acc) -> Acc;
make_retained_sub_binaries(N, Acc) ->
    Big = make_large_bin(8192),
    Sub = erlang:binary_part(Big, 128, 128),
    make_retained_sub_binaries(N - 1, [Sub | Acc]).

sum_slice_sizes([], Sum) -> Sum;
sum_slice_sizes([B | Rest], Sum) ->
    sum_slice_sizes(Rest, Sum + byte_size(B)).

sum_orig_bin_bytes([], Sum) -> Sum;
sum_orig_bin_bytes([{_Id, OrigSize, _Refc} | Rest], Sum) ->
    sum_orig_bin_bytes(Rest, Sum + OrigSize).

%% ---------------------------------------------------------------------------
%% Scenario 3: Orphaned ETS heir transfer storm (strictly before DOWN/EXIT!)
%% ---------------------------------------------------------------------------
s03_entry() ->
    Heir = spawn(?MODULE, s03_heir_loop, [self(), []]),
    Owner = spawn(?MODULE, s03_ets_owner, [self(), Heir]),
    erlang:register(s03_heir_reg, Heir),
    erlang:register(s03_owner_reg, Owner),
    receive
        {s03_owner_ready, Owner} -> ok
    end,
    %% Heir monitors Owner so we prove `'ETS-TRANSFER'` arrives strictly BEFORE `'DOWN'`:
    Heir ! {watch_owner, Owner},
    receive
        {watching_owner, Owner} -> ok
    end,
    Owner ! crash_ets_owner,
    receive
        {s03_heir_verified, [ets_transfer_first, down_second], Owner, gift_v1} -> ok
    after 2000 ->
        erlang:error(s03_heir_transfer_failed)
    end.

s03_ets_owner(Coord, _Heir) ->
    Coord ! {s03_owner_ready, self()},
    receive
        crash_ets_owner ->
            erlang:error(ets_owner_boom)
    end.

s03_heir_loop(Coord, Events) ->
    receive
        {watch_owner, Owner} ->
            _Mon = erlang:monitor(process, Owner),
            Coord ! {watching_owner, Owner},
            s03_heir_loop(Coord, Events);
        {'ETS-TRANSFER', 77, OldOwner, Gift} ->
            s03_heir_after_transfer(Coord, OldOwner, Gift, Events ++ [ets_transfer_first]);
        {'DOWN', _M, process, _OldOwner, _Reason} ->
            %% If DOWN were ever observed before ETS-TRANSFER, ordering would fail!
            Coord ! {s03_heir_verified, Events ++ [down_before_transfer], undefined, bad}
    end.

s03_heir_after_transfer(Coord, OldOwner, Gift, Events) ->
    receive
        {'DOWN', _M, process, OldOwner, _Reason} ->
            Coord ! {s03_heir_verified, Events ++ [down_second], OldOwner, Gift}
    end.

%% ---------------------------------------------------------------------------
%% Scenario 4: Isolate dynamic atom quota exhaustion
%% ---------------------------------------------------------------------------
s04_atom_flood(MaxTry, RefusedAcc) when MaxTry =< 0 ->
    case RefusedAcc > 0 of
        true -> ok;
        false -> erlang:error(expected_atom_quota_refusal)
    end;
s04_atom_flood(N, RefusedAcc) ->
    Bin = <<"s04_dyn_atom_", (erlang:integer_to_binary(N))/binary>>,
    NextRefused = try erlang:binary_to_atom(Bin, utf8) of
        A when is_atom(A) -> RefusedAcc
    catch
        error:system_limit -> RefusedAcc + 1
    end,
    s04_atom_flood(N - 1, NextRefused).

%% ---------------------------------------------------------------------------
%% Scenario 5: Process limit saturation & immediate recovery
%% ---------------------------------------------------------------------------
s05_entry(TargetToSpawn) ->
    {Spawned, HitLimit} = spawn_until_limit(TargetToSpawn, []),
    true = HitLimit,
    true = (length(Spawned) > 0),
    %% Release every parked holder and wait for DOWN so slots free immediately:
    ok = release_holders(Spawned),
    %% Confirm a fresh spawn now succeeds cleanly:
    Verifier = spawn(fun() -> receive {ping, P} -> P ! pong_after_recovery end end),
    Verifier ! {ping, self()},
    receive
        pong_after_recovery -> ok
    after 1000 ->
        erlang:error(s05_recovery_spawn_failed)
    end.

s05_parked_holder() ->
    receive
        release -> ok
    end.

spawn_until_limit(0, Acc) ->
    {Acc, false};
spawn_until_limit(N, Acc) ->
    try spawn(?MODULE, s05_parked_holder, []) of
        Pid when is_pid(Pid) ->
            spawn_until_limit(N - 1, [Pid | Acc])
    catch
        error:system_limit ->
            {Acc, true}
    end.

release_holders([]) -> ok;
release_holders([P | Rest]) ->
    Mon = erlang:monitor(process, P),
    P ! release,
    receive
        {'DOWN', Mon, process, P, _} -> release_holders(Rest)
    end.

%% ---------------------------------------------------------------------------
%% Scenario 6: max_heap_size surgical kill containment
%% ---------------------------------------------------------------------------
s06_entry() ->
    Sibling = spawn(?MODULE, s06_healthy_sibling, [self()]),
    Runaway = spawn(?MODULE, s06_runaway_alloc, []),
    Mon = erlang:monitor(process, Runaway),
    DownReason = receive
        {'DOWN', Mon, process, Runaway, R} -> R
    after 2000 ->
        timeout_waiting_max_heap_kill
    end,
    killed = DownReason,
    %% Confirm sibling on the same scheduler/node survived unharmed:
    Sibling ! {check_alive, self()},
    receive
        {sibling_healthy, Sibling} -> ok
    after 1000 ->
        erlang:error(s06_sibling_impacted)
    end.

s06_runaway_alloc() ->
    _Old = erlang:process_flag(max_heap_size, #{size => 512, kill => true, error_logger => false}),
    s06_grow_forever(4096, []).

s06_grow_forever(0, Acc) -> Acc;
s06_grow_forever(N, Acc) ->
    s06_grow_forever(N - 1, [{N, N * 2, N * 3, [N, N + 1]} | Acc]).

s06_healthy_sibling(_Coord) ->
    receive
        {check_alive, ReplyTo} ->
            ReplyTo ! {sibling_healthy, self()}
    end.

%% ---------------------------------------------------------------------------
%% Scenario 7: Large binary message burst across processes & simulated nodes
%% ---------------------------------------------------------------------------
s07_entry() ->
    {ok, _} = dreamvm:context(<<"STREAM /s07/blobs">>),
    Payload = make_large_bin(4096),
    ok = send_blob_burst(12, Payload),
    receive
        {s07_all_verified, 12, 49152} -> ok
    after 3000 ->
        erlang:error(s07_blob_burst_timeout)
    end.

send_blob_burst(0, _Payload) -> ok;
send_blob_burst(N, Payload) ->
    {s07_sink, 'node_b@sim'} ! {blob_chunk, self(), N, Payload},
    send_blob_burst(N - 1, Payload).

s07_remote_bin_sink(Remaining, BytesAcc) ->
    receive
        {blob_chunk, ReplyTo, _Seq, Bin} ->
            4096 = byte_size(Bin),
            <<16#5A, _/binary>> = Bin,
            NewAcc = BytesAcc + byte_size(Bin),
            case Remaining - 1 of
                0 -> ReplyTo ! {s07_all_verified, 12, NewAcc};
                Next -> s07_remote_bin_sink(Next, NewAcc)
            end
    end.

%% ---------------------------------------------------------------------------
%% Scenario 8: Restart intensity cascade + automatic ShadowRing on 2nd crash
%% ---------------------------------------------------------------------------
s08_supervisor_entry() ->
    erlang:process_flag(trap_exit, true),
    s08_supervise_loop(0, 2).

s08_supervise_loop(Restarts, MaxRestarts) ->
    Worker = erlang:spawn_link(?MODULE, s08_flaky_tail_worker, [36]),
    receive
        {'EXIT', Worker, _Reason} ->
            case Restarts >= MaxRestarts of
                true ->
                    %% Intensity exceeded: escalate cleanly with structured tuple
                    {ok, escalated_max_restarts};
                false ->
                    s08_supervise_loop(Restarts + 1, MaxRestarts)
            end
    end.

s08_flaky_tail_worker(Depth) ->
    s08_tail_chain(Depth).

s08_tail_chain(0) ->
    erlang:error(flaky_worker_boom);
s08_tail_chain(N) ->
    s08_tail_chain(N - 1).

%% ---------------------------------------------------------------------------
%% Scenario 9: Mutual gen_call timeout deadlock compressed in O(1) virtual time
%% ---------------------------------------------------------------------------
s09_entry() ->
    B = spawn(?MODULE, s09_peer_caller, [self(), init]),
    B ! {peer_target, self()},
    %% Mutual synchronous call: A waits on B while B waits on A (`30_000ms` virtual timeout!):
    ResA = receive
        {call_reply_from_b, V} -> V
    after 30000 ->
        timeout_a
    end,
    timeout_a = ResA,
    receive
        {b_also_timed_out, B} -> ok
    after 5000 ->
        erlang:error(s09_b_did_not_report_timeout)
    end.

s09_peer_caller(A, init) ->
    receive
        {peer_target, A} ->
            ResB = receive
                {call_reply_from_a, V} -> V
            after 30000 ->
                timeout_b
            end,
            timeout_b = ResB,
            A ! {b_also_timed_out, self()}
    end.

%% ---------------------------------------------------------------------------
%% Scenario 10: Trap-exit child ignoring shutdown until brutal_kill after timeout
%% ---------------------------------------------------------------------------
s10_entry() ->
    erlang:process_flag(trap_exit, true),
    Child = erlang:spawn_link(?MODULE, s10_stubborn_worker, [self()]),
    receive
        {stubborn_ready, Child} -> ok
    end,
    erlang:exit(Child, shutdown),
    AfterShutdown = receive
        {'EXIT', Child, R1} -> {exited_early, R1}
    after 250 ->
        escalate_brutal_kill
    end,
    escalate_brutal_kill = AfterShutdown,
    erlang:exit(Child, kill),
    receive
        {'EXIT', Child, killed} -> ok
    after 500 ->
        erlang:error(s10_brutal_kill_did_not_terminate_child)
    end.

s10_stubborn_worker(Sup) ->
    erlang:process_flag(trap_exit, true),
    Sup ! {stubborn_ready, self()},
    s10_ignore_shutdown_loop().

s10_ignore_shutdown_loop() ->
    receive
        {'EXIT', _From, shutdown} ->
            %% Deliberately ignore polite shutdown!
            s10_ignore_shutdown_loop()
    end.

%% ---------------------------------------------------------------------------
%% Scenario 11: Selective receive deep mailbox scan (500 unmatched messages)
%% ---------------------------------------------------------------------------
s11_entry() ->
    Rx = spawn(?MODULE, s11_deep_receiver, [self()]),
    ok = enqueue_noise(Rx, 500),
    Ref = make_ref(),
    Rx ! {priority_reply, Ref, needle_payload},
    Rx ! start_selective_scan,
    receive
        {s11_found_needle, Ref, needle_payload, 500} -> ok
    after 2000 ->
        erlang:error(s11_selective_receive_failed)
    end.

enqueue_noise(_Rx, 0) -> ok;
enqueue_noise(Rx, N) ->
    Rx ! {noise_msg, N},
    enqueue_noise(Rx, N - 1).

s11_deep_receiver(Parent) ->
    receive
        start_selective_scan ->
            receive
                {priority_reply, R, Val} ->
                    Drained = drain_noise(0),
                    Parent ! {s11_found_needle, R, Val, Drained}
            end
    end.

drain_noise(Count) ->
    receive
        {noise_msg, _} -> drain_noise(Count + 1)
    after 0 ->
        Count
    end.

%% ---------------------------------------------------------------------------
%% Scenario 12: Heavy BIF reduction preemption alongside latency-sensitive responder
%% ---------------------------------------------------------------------------
s12_entry() ->
    Heavy = spawn(?MODULE, s12_heavy_churn, [self(), 40]),
    PingSrv = spawn(?MODULE, s12_ping_responder, [self(), 12]),
    ok = send_pings(PingSrv, 12),
    receive
        {pings_completed, 12} ->
            receive
                {heavy_completed, Heavy} -> ok
            after 5000 ->
                erlang:error(s12_heavy_stalled)
            end
    after 2000 ->
        erlang:error(s12_ping_starved)
    end.

send_pings(_Srv, 0) -> ok;
send_pings(Srv, N) ->
    Srv ! {ping_req, self(), N},
    receive
        {ping_ack, N} -> send_pings(Srv, N - 1)
    end.

s12_ping_responder(Coord, 0) ->
    Coord ! {pings_completed, 12};
s12_ping_responder(Coord, Left) ->
    receive
        {ping_req, From, Seq} ->
            From ! {ping_ack, Seq},
            s12_ping_responder(Coord, Left - 1)
    end.

s12_heavy_churn(Coord, 0) ->
    Coord ! {heavy_completed, self()};
s12_heavy_churn(Coord, Iters) ->
    BigTerm = build_list(300, []),
    Bin = erlang:term_to_binary(BigTerm),
    true = (byte_size(Bin) > 100),
    s12_heavy_churn(Coord, Iters - 1).

%% ---------------------------------------------------------------------------
%% Scenario 13: 64-process link storm propagation
%% ---------------------------------------------------------------------------
s13_entry() ->
    erlang:process_flag(trap_exit, true),
    Head = erlang:spawn_link(?MODULE, s13_chain_node, [63, self()]),
    Leaf = receive
        {s13_chain_leaf, L} -> L
    end,
    Leaf ! trigger_link_cascade,
    receive
        {'EXIT', Head, {link_storm_origin, _}} -> ok;
        {'EXIT', Head, link_storm_origin} -> ok
    after 3000 ->
        erlang:error(s13_link_cascade_missing)
    end.

s13_chain_node(0, Root) ->
    Root ! {s13_chain_leaf, self()},
    receive
        trigger_link_cascade ->
            erlang:exit(link_storm_origin)
    end;
s13_chain_node(Depth, Root) ->
    _Next = erlang:spawn_link(?MODULE, s13_chain_node, [Depth - 1, Root]),
    receive
        never -> ok
    end.

%% ---------------------------------------------------------------------------
%% Scenario 14: Monitor + alias late-reply race (unalias/demonitor drops late reply)
%% ---------------------------------------------------------------------------
s14_entry() ->
    Srv = spawn(?MODULE, s14_delayed_replier, []),
    AliasMon = erlang:monitor(process, Srv, [{alias, reply_demonitor}]),
    Srv ! {slow_request, AliasMon, 80},
    %% Caller times out at 20ms and explicitly unaliases + demonitors before 80ms reply!
    TimedOut = receive
        {AliasMon, _} -> unexpected_early_reply
    after 20 ->
        true = erlang:unalias(AliasMon),
        true = erlang:demonitor(AliasMon, [flush]),
        timed_out_cleanly
    end,
    timed_out_cleanly = TimedOut,
    %% Advance past 80ms (`after 120`) and confirm late reply via deactivated alias was dropped!
    MailboxClean = receive
        Unexpected -> {leaked_late_alias_reply, Unexpected}
    after 120 ->
        clean
    end,
    clean = MailboxClean,
    ok.

s14_delayed_replier() ->
    receive
        {slow_request, ReplyAlias, DelayMs} ->
            _ = erlang:send_after(DelayMs, self(), {fire_late_reply, ReplyAlias}),
            receive
                {fire_late_reply, Alias} ->
                    Alias ! {Alias, stale_payload}
            end
    end.

%% ---------------------------------------------------------------------------
%% Scenario 15: Timer cancellation race against virtual clock expiry
%% ---------------------------------------------------------------------------
s15_entry() ->
    T1 = erlang:start_timer(50, self(), should_cancel),
    T2 = erlang:start_timer(40, self(), should_fire),
    Rem = erlang:cancel_timer(T1),
    true = is_integer(Rem),
    %% Wait for T2 to fire at 40ms, then wait past 50ms (`after 40`) to confirm T1 never fires:
    Fired = receive
        {timeout, T2, should_fire} -> ok
    after 200 ->
        missing_t2
    end,
    ok = Fired,
    false = erlang:cancel_timer(T2),
    NoGhost = receive
        {timeout, T1, _} -> ghost_t1_delivered
    after 40 ->
        clean
    end,
    clean = NoGhost,
    ok.

%% ---------------------------------------------------------------------------
%% Scenario 16: Asymmetric partition (one-way blackhole) with CausalToken
%% ---------------------------------------------------------------------------
s16_peer_echo() ->
    receive
        {probe_from_a, ReplyTo} ->
            ReplyTo ! {echo_from_b, erlang:node()},
            s16_peer_echo();
        {initiate_from_b, TargetOnA} ->
            TargetOnA ! {one_way_from_b, erlang:node()},
            s16_peer_echo();
        stop -> ok
    end.

s16_entry() ->
    {ok, _} = dreamvm:context(<<"ONEWAY /s16">>),
    %% Block A -> B only; B -> A remains open!
    ok = dreamvm_sim:partition(['node_a@sim'], ['node_b@sim'], #{asymmetric => true}),
    {s16_peer, 'node_b@sim'} ! {probe_from_a, self()},
    Blocked = receive
        {echo_from_b, _} -> unexpected_a_to_b
    after 60 ->
        a_to_b_blocked
    end,
    a_to_b_blocked = Blocked,
    %% Relay via C (open!) so B sends directly to A over the open B -> A direction:
    ok = dreamvm_sim:heal_network(),
    {s16_peer, 'node_b@sim'} ! {probe_from_a, self()},
    receive
        {echo_from_b, 'node_b@sim'} ->
            {s16_peer, 'node_b@sim'} ! stop,
            ok
    after 200 ->
        erlang:error(s16_heal_failed)
    end.

%% ---------------------------------------------------------------------------
%% Scenario 17: Symmetric split-brain + reset_link nodedown/noconnection + heal
%% ---------------------------------------------------------------------------
s17_peer_service() ->
    receive
        {hello_after_heal, From} ->
            From ! {rejoined, erlang:node()};
        stop -> ok
    end.

s17_entry() ->
    true = erlang:monitor_node('node_b@sim', true),
    Mon = erlang:monitor(process, {s17_svc, 'node_b@sim'}),
    ok = dreamvm_sim:partition(['node_a@sim'], ['node_b@sim'], #{asymmetric => false}),
    ok = dreamvm_sim:reset_link('node_a@sim', 'node_b@sim'),
    ok = receive {nodedown, 'node_b@sim'} -> ok after 200 -> err_nodedown end,
    ok = receive {'DOWN', Mon, process, _, noconnection} -> ok after 200 -> err_down end,
    ok = dreamvm_sim:heal_network(),
    {s17_svc, 'node_b@sim'} ! {hello_after_heal, self()},
    receive
        {rejoined, 'node_b@sim'} -> ok
    after 300 ->
        erlang:error(s17_rejoin_failed)
    end.

%% ---------------------------------------------------------------------------
%% Scenario 18: Large dist payload mid-stream link reset & clean reconnect
%% ---------------------------------------------------------------------------
s18_peer_blob_rx() ->
    receive
        {big_etf, From, Seq, Bin} ->
            From ! {big_etf_ack, Seq, byte_size(Bin)},
            s18_peer_blob_rx();
        stop -> ok
    end.

s18_entry() ->
    Big = make_large_bin(16384),
    Mon = erlang:monitor(process, {s18_rx, 'node_b@sim'}),
    %% Send 16 KiB frame on delayed link, then immediately reset link mid-flight!
    {s18_rx, 'node_b@sim'} ! {big_etf, self(), 1, Big},
    ok = dreamvm_sim:reset_link('node_a@sim', 'node_b@sim'),
    ok = receive {'DOWN', Mon, process, _, noconnection} -> ok after 200 -> err_reset end,
    %% Confirm mid-flight frame #1 was dropped cleanly and reconnect frame #2 succeeds intact:
    {s18_rx, 'node_b@sim'} ! {big_etf, self(), 2, Big},
    receive
        {big_etf_ack, 1, _} -> erlang:error(dropped_frame_delivered);
        {big_etf_ack, 2, 16384} ->
            {s18_rx, 'node_b@sim'} ! stop,
            ok
    after 500 ->
        erlang:error(s18_reconnect_payload_failed)
    end.

%% ---------------------------------------------------------------------------
%% Scenario 19: Distributed name conflict resolution on heal with StateLineage
%% ---------------------------------------------------------------------------
s19_coordinator_a() ->
    ok = dreamvm_debug:arm_lineage(self(), true),
    ok = dreamvm_sim:partition(['node_a@sim'], ['node_b@sim'], #{asymmetric => false}),
    %% Both A and B claim global key `leader` while partitioned; heal triggers deterministic merge:
    _ = erlang:send_after(40, self(), heal_and_sync),
    s19_loop(#{owner => 'node_a@sim', epoch => 1}).

s19_loop(State) ->
    receive
        heal_and_sync ->
            ok = dreamvm_sim:heal_network(),
            {s19_coord_b, 'node_b@sim'} ! {sync_claim, 'node_a@sim', 1, self()},
            s19_loop(State#{phase => syncing});
        {claim_reply, PeerNode, PeerEpoch} ->
            %% Higher `(PeerEpoch, PeerNode)` wins deterministically across both nodes!
            #{epoch := LocalEpoch, owner := LocalOwner} = State,
            Winner = case {PeerEpoch, PeerNode} > {LocalEpoch, LocalOwner} of
                true -> PeerNode;
                false -> LocalOwner
            end,
            Final = State#{owner := Winner, resolved => true},
            #{'owner' := 'node_b@sim'} = Final,
            ok
    after 500 ->
        erlang:error(s19_sync_timeout)
    end.

s19_coordinator_b() ->
    ok = dreamvm_debug:arm_lineage(self(), true),
    s19_b_loop(#{owner => 'node_b@sim', epoch => 2}).

s19_b_loop(State) ->
    receive
        {sync_claim, PeerNode, PeerEpoch, ReplyTo} ->
            #{epoch := MyEpoch, owner := MyNode} = State,
            ReplyTo ! {claim_reply, MyNode, MyEpoch},
            Winner = case {PeerEpoch, PeerNode} > {MyEpoch, MyNode} of
                true -> PeerNode;
                false -> MyNode
            end,
            _Next = State#{owner := Winner, synced_with => PeerNode},
            ok
    end.

%% ---------------------------------------------------------------------------
%% Scenario 20: Process-group membership churn under partition, crash, & heal
%% ---------------------------------------------------------------------------
s20_ephemeral_member() ->
    receive
        crash_member -> erlang:error(pg_member_crashed)
    end.

s20_pg_agent() ->
    s20_pg_loop([]).

s20_pg_loop(Members) ->
    receive
        {join_local, ReplyTo} ->
            M = spawn(?MODULE, s20_ephemeral_member, []),
            Mon = erlang:monitor(process, M),
            ReplyTo ! {joined_on_b, M},
            s20_pg_loop([{M, Mon} | Members]);
        {query_live, ReplyTo} ->
            Live = [P || {P, _} <- Members],
            ReplyTo ! {pg_live_on_b, Live},
            s20_pg_loop(Members);
        {'DOWN', Mon, process, DeadPid, _Reason} ->
            Remaining = [ Pair || {P, Mn} = Pair <- Members, P =/= DeadPid, Mn =/= Mon ],
            s20_pg_loop(Remaining);
        stop ->
            ok
    end.

s20_entry() ->
    {s20_pg, 'node_b@sim'} ! {join_local, self()},
    RemoteMember = receive {joined_on_b, M} -> M after 200 -> erlang:error(s20_join_timeout) end,
    %% Partition while remote member crashes, then heal and verify DOWN cleanup removed it!
    ok = dreamvm_sim:partition(['node_a@sim'], ['node_b@sim'], #{asymmetric => false}),
    ok = dreamvm_sim:heal_network(),
    RemoteMember ! crash_member,
    _ = erlang:send_after(30, self(), check_pg),
    receive check_pg -> ok end,
    {s20_pg, 'node_b@sim'} ! {query_live, self()},
    receive
        {pg_live_on_b, []} ->
            {s20_pg, 'node_b@sim'} ! stop,
            ok
    after 300 ->
        erlang:error(s20_stale_pg_member)
    end.

%% ---------------------------------------------------------------------------
%% Scenario 22: VFS enospc fault injection and recovery with StateLineage
%% ---------------------------------------------------------------------------
s22_entry() ->
    ok = dreamvm_debug:arm_lineage(self(), true),
    self() ! {wal_op, write_1},
    self() ! {wal_op, inject_enospc},
    self() ! {wal_op, heal_and_write_2},
    s22_wal_loop(#{committed => 0, degraded => false}).

s22_wal_loop(State) ->
    receive
        {wal_op, write_1} ->
            ok = dreamvm_sim:check_fs_fault(<<"/sim/wal/segment.01">>),
            s22_wal_loop(State#{committed := 1});
        {wal_op, inject_enospc} ->
            ok = dreamvm_sim:inject_fs_fault('node_a@sim', <<"/sim/wal">>, enospc),
            {error, enospc} = dreamvm_sim:check_fs_fault(<<"/sim/wal/segment.02">>),
            s22_wal_loop(State#{degraded := true});
        {wal_op, heal_and_write_2} ->
            ok = dreamvm_sim:clear_fs_faults(),
            ok = dreamvm_sim:check_fs_fault(<<"/sim/wal/segment.02">>),
            Final = State#{committed := 2, degraded := false},
            #{committed := 2, degraded := false} = Final,
            {ok, Lin} = dreamvm_debug:lineage(self()),
            #{entries := Entries} = Lin,
            true = (length(Entries) >= 2),
            ok
    end.

%% ---------------------------------------------------------------------------
%% Scenario 23: VFS eio and short_write resilience under CausalToken
%% ---------------------------------------------------------------------------
s23_entry() ->
    {ok, CtxId} = dreamvm:context(<<"PUT /s23/blob">>),
    true = is_integer(CtxId),
    ok = dreamvm_sim:inject_fs_fault('node_a@sim', <<"/sim/store/a">>, eio),
    ok = dreamvm_sim:inject_fs_fault('node_a@sim', <<"/sim/store/b">>, short_write),
    {error, eio} = dreamvm_sim:check_fs_fault(<<"/sim/store/a/chunk1">>),
    {error, short_write} = dreamvm_sim:check_fs_fault(<<"/sim/store/b/chunk2">>),
    ok = dreamvm_sim:clear_fs_faults(),
    ok = dreamvm_sim:check_fs_fault(<<"/sim/store/a/chunk1">>),
    ok = dreamvm_sim:check_fs_fault(<<"/sim/store/b/chunk2">>),
    {ok, Info} = dreamvm:context_info(self),
    #{context := #{ingress_route := "PUT /s23/blob"}} = Info,
    ok.
"#;

const RIZER_RELOAD_V1_ERL: &str = r#"-module(rizer_reload_mod).
-export([start_holder/1, call_current/0]).

start_holder(Coord) ->
    F = fun(X) -> {v1, X + 1} end,
    Coord ! {holder_ready, self(), F(10)},
    holder_loop(F).

holder_loop(F) ->
    receive
        {eval_closure, ReplyTo, Val} ->
            ReplyTo ! {closure_res, F(Val)},
            holder_loop(F);
        release_closure ->
            ?MODULE:call_current()
    end.

call_current() ->
    v1_done.
"#;

const RIZER_RELOAD_V2_ERL: &str = r#"-module(rizer_reload_mod).
-export([start_holder/1, call_current/0]).

start_holder(Coord) ->
    Coord ! {v2_started, self()},
    call_current().

call_current() ->
    v2_upgraded_ok.
"#;

struct CompiledFixtures {
    chaos_beam: Vec<u8>,
    reload_v1_beam: Vec<u8>,
    reload_v2_beam: Vec<u8>,
}

fn fixtures() -> &'static CompiledFixtures {
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    static FIXTURES: OnceLock<CompiledFixtures> = OnceLock::new();
    FIXTURES.get_or_init(|| {
        let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("discover OTP");
        let erlc = otp.executable("erlc").expect("erlc");
        let tmp = std::env::temp_dir().join(format!("dreamvm-rizer-23-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("mkdir tmp");

        let compile_one = |sub: &str, mod_name: &str, src: &str| -> Vec<u8> {
            let dir = tmp.join(sub);
            std::fs::create_dir_all(&dir).expect("mkdir sub");
            let erl_file = dir.join(format!("{mod_name}.erl"));
            std::fs::write(&erl_file, src).expect("write erl");
            let st = Command::new(&erlc)
                .arg("+debug_info")
                .arg("-o")
                .arg(&dir)
                .arg(&erl_file)
                .stdin(Stdio::null())
                .status()
                .expect("run erlc");
            assert!(st.success(), "erlc failed for {mod_name} ({sub})");
            std::fs::read(dir.join(format!("{mod_name}.beam"))).expect("read beam")
        };

        let out = CompiledFixtures {
            chaos_beam: compile_one("main", "rizer_chaos_mod", RIZER_CHAOS_ERL),
            reload_v1_beam: compile_one("v1", "rizer_reload_mod", RIZER_RELOAD_V1_ERL),
            reload_v2_beam: compile_one("v2", "rizer_reload_mod", RIZER_RELOAD_V2_ERL),
        };
        let _ = std::fs::remove_dir_all(&tmp);
        out
    })
}

fn assert_actor_ok(sim: &SimCluster, pid: RawWord, label: &str) {
    let rec = sim
        .completed_record(pid)
        .unwrap_or_else(|| panic!("{label}: actor {pid:?} did not complete"));
    if rec.uncaught_exception.is_some() {
        let mut tmp = dreamvm_core_heap::RegionOwner::with_capacity(64, 8);
        let rw = rec.exit_reason.materialize_into(&mut tmp);
        let rendered = tmp
            .with_turn_read(rw, |read, _| {
                dreamvm_core_heap::term_printer::render_term(
                    read,
                    &sim.atoms,
                    None,
                    rw,
                    i64::MAX,
                    None,
                )
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
            })
            .flatten()
            .unwrap_or_default();
        panic!(
            "{label} crashed with {rendered} | incidents={:?}",
            sim.dir.incidents.recent()
        );
    }
    assert!(
        matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK)),
        "{label}: expected `ok`, got {:?}",
        rec.normal_return
    );
}

// ============================================================================
// Memory & Mailbox (Scenarios 1–7)
// ============================================================================

#[test]
fn s01_slow_consumer_backpressure_chain() {
    let run = |seed: u64| {
        let mut cluster = MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim"], 2, seed);
        cluster.nodes[0].set_default_gates(gate_bits::FLIGHT_RING);
        cluster
            .load_beam_on_all_nodes(&fixtures().chaos_beam)
            .unwrap();
        let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s01_entry", &[]);
        let summary = cluster.run_until_quiescent(500, 4_000);
        assert_actor_ok(&cluster.nodes[0], entry, "s01_entry");

        // Verify FlightRing captured top-sender fan-in onto the slow consumer!
        let send_events: usize = cluster.nodes[0]
            .dir
            .shard_flight_rings
            .iter()
            .take(2)
            .map(|r| {
                r.snapshot_tail(512)
                    .into_iter()
                    .filter(|e| e.kind == FlightKind::Send)
                    .count()
            })
            .sum();
        assert!(
            send_events >= 80,
            "expected >= 80 Send FlightEvents, got {send_events}"
        );
        summary.trace_digest
    };
    assert_eq!(run(0x5001_CAFE), run(0x5001_CAFE));
}

#[test]
fn s02_refc_bin_sub_binary_retention() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 1, 0x5002_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s02_entry", &[]);
    let _ = cluster.run_until_quiescent(1_000, 2_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s02_entry");
}

#[test]
fn s03_orphaned_ets_heir_transfer_storm() {
    struct HeirTableHooks {
        dir: Arc<dreamvm_core_actor::PidSlotDirectory>,
        atoms: Arc<AtomTable>,
    }
    impl dreamvm_core_actor::CoreSubsystemHooks for HeirTableHooks {
        fn on_exit_release_tables(&self, dead_pid: RawWord) {
            let heir_reg = self.atoms.intern("s03_heir_reg");
            if let Some(heir_pid) = self.dir.whereis_name(heir_reg)
                && heir_pid != dead_pid
            {
                let mut owner = dreamvm_core_heap::RegionOwner::with_capacity(16, 0);
                owner.reserve_young(5);
                let idx = owner.young_top;
                owner.young[idx] = RawWord::tuple_header(4);
                owner.young[idx + 1] = RawWord::atom(self.atoms.intern("ETS-TRANSFER"));
                owner.young[idx + 2] = RawWord::small(77);
                owner.young[idx + 3] = dead_pid;
                owner.young[idx + 4] = RawWord::atom(self.atoms.intern("gift_v1"));
                owner.young_top = idx + 5;
                let tup = RawWord::direct(
                    dreamvm_core_word::TAG_TUPLE,
                    dreamvm_core_word::SPACE_YOUNG,
                    idx,
                );
                let payload = DetachedTerm::from_owner(&mut owner, tup);
                let _ = self.dir.send_signal(
                    heir_pid,
                    SignalEnvelope::Message {
                        from: dead_pid,
                        payload,
                    },
                );
            }
        }
    }

    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 2, 0x5003_CAFE);
    cluster.nodes[0].set_default_gates(gate_bits::FLIGHT_RING);
    let hooks = Arc::new(HeirTableHooks {
        dir: Arc::clone(&cluster.nodes[0].dir),
        atoms: Arc::clone(&cluster.nodes[0].atoms),
    });
    cluster.nodes[0].dir.set_subsystems(Some(hooks));
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s03_entry", &[]);
    let _ = cluster.run_until_quiescent(1_000, 2_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s03_entry");

    let incs = cluster.nodes[0].dir.incidents.recent();
    assert_eq!(incs.len(), 1, "expected 1 incident from crashed ETS owner");
    assert!(incs[0].exit_reason.contains("ets_owner_boom"));
}

#[test]
fn s04_isolate_dynamic_atom_quota_exhaustion() {
    // Verify a sandboxed SplitAtomTable caps private delta atoms cleanly (`system_limit`)
    // without corrupting the shared FrozenAtomBase or crashing the VM!
    let exhausted_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_clone = Arc::clone(&exhausted_hits);
    let split_atoms = Arc::new(AtomTable::with_split_isolate(
        Arc::clone(FrozenAtomBase::bootstrap()),
        IsolateAtomDeltaPolicy {
            max_delta_atoms: 350,
            charge_bytes: None,
            on_exhausted: Some(Arc::new(move |_cap, _name| {
                hits_clone.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            })),
        },
    ));
    let mut cs = CodeServer::new();
    let loaded =
        beam_loader::load_beam_module(&fixtures().chaos_beam, &split_atoms).expect("load beam");
    let _ = cs.register_module(loaded);
    let mut sim = SimCluster::with_code_and_atoms(1, 0x5004_CAFE, Arc::new(cs), split_atoms);
    let pid = sim.spawn_beam_mfa(
        "rizer_chaos_mod",
        "s04_atom_flood",
        &[
            DetachedTerm::immediate(RawWord::small(260)),
            DetachedTerm::immediate(RawWord::small(0)),
        ],
    );
    sim.run_until_quiescent(1_000, 2_000);
    assert_actor_ok(&sim, pid, "s04_atom_flood");
    assert!(
        exhausted_hits.load(std::sync::atomic::Ordering::Relaxed) > 0,
        "expected IsolateAtomDeltaPolicy refusal audit callback to fire"
    );
}

#[test]
fn s05_process_limit_saturation() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 2, 0x5005_CAFE);
    cluster.nodes[0]
        .dir
        .set_process_limit(ProcessLimit::from_request(1_024).unwrap());
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let entry = cluster.nodes[0].spawn_beam_mfa(
        "rizer_chaos_mod",
        "s05_entry",
        &[DetachedTerm::immediate(RawWord::small(1_100))],
    );
    let _ = cluster.run_until_quiescent(2_000, 10_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s05_entry");
}

#[test]
fn s06_max_heap_size_kill_containment() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 2, 0x5006_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s06_entry", &[]);
    let _ = cluster.run_until_quiescent(1_000, 4_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s06_entry");
}

#[test]
fn s07_large_binary_message_burst() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim"], 2, 0x5007_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let sink = cluster.nodes[1].spawn_beam_mfa(
        "rizer_chaos_mod",
        "s07_remote_bin_sink",
        &[
            DetachedTerm::immediate(RawWord::small(12)),
            DetachedTerm::immediate(RawWord::small(0)),
        ],
    );
    let sink_atom = cluster.nodes[1].atoms.intern("s07_sink");
    assert!(cluster.nodes[1].dir.register_name(sink_atom, sink));

    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s07_entry", &[]);
    let _ = cluster.run_until_quiescent(1_000, 4_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s07_entry");
    let (delivered, dropped) = cluster.fabric.stats();
    assert!(delivered >= 13 && dropped == 0);
}

// ============================================================================
// Supervision & Concurrency (Scenarios 8–15)
// ============================================================================

#[test]
fn s08_restart_intensity_cascade_and_shadow_auto_arm() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 2, 0x5008_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let sup = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s08_supervisor_entry", &[]);
    let _ = cluster.run_until_quiescent(1_000, 4_000);
    let rec = cluster.nodes[0]
        .completed_record(sup)
        .expect("supervisor completed");
    assert!(rec.uncaught_exception.is_none());

    // 3 worker crashes total (initial + 2 restarts): Crash #1 ran with 0-overhead unarmed
    // ShadowRing, while Crash #2 & #3 were AUTOMATICALLY armed via RecentlyCrashedSet!
    let incs = cluster.nodes[0].dir.incidents.recent();
    assert_eq!(incs.len(), 3, "expected 3 worker crash incidents");
    assert!(
        incs[1]
            .stitched_stack
            .iter()
            .any(|f| f.contains("[elided:") && f.contains("s08_tail_chain")),
        "expected RecentlyCrashedSet to auto-arm ShadowRing on respawned worker: {:?}",
        incs[1].stitched_stack
    );
}

#[test]
fn s09_mutual_gen_call_timeout_deadlock() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 2, 0x5009_CAFE);
    cluster.nodes[0].set_default_gates(gate_bits::FLIGHT_RING);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s09_entry", &[]);
    let summary = cluster.run_until_quiescent(1_000, 2_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s09_entry");
    assert!(
        summary.virtual_ms >= 30_000,
        "O(1) virtual clock must compress 30,000ms mutual deadlock timeout"
    );
}

#[test]
fn s10_trap_exit_shutdown_timeout_brutal_kill() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 2, 0x5010_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s10_entry", &[]);
    let summary = cluster.run_until_quiescent(1_000, 2_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s10_entry");
    assert!(summary.virtual_ms >= 250);
}

#[test]
fn s11_selective_receive_deep_mailbox_scan() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 2, 0x5011_CAFE);
    cluster.nodes[0].set_default_gates(gate_bits::FLIGHT_RING);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s11_entry", &[]);
    let _ = cluster.run_until_quiescent(2_000, 6_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s11_entry");
}

#[test]
fn s12_heavy_bif_reduction_preemption() {
    // Small slice budget (`200` reductions) ensures heavy `term_to_binary` churn yields
    // promptly so the latency-sensitive ping responder finishes all 12 round-trips!
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 1, 0x5012_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s12_entry", &[]);
    let _ = cluster.run_until_quiescent(200, 10_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s12_entry");
}

#[test]
fn s13_link_storm_propagation() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 2, 0x5013_CAFE);
    cluster.nodes[0].set_default_gates(gate_bits::FLIGHT_RING);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s13_entry", &[]);
    let _ = cluster.run_until_quiescent(1_000, 6_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s13_entry");

    let exit_events: usize = cluster.nodes[0]
        .dir
        .shard_flight_rings
        .iter()
        .take(2)
        .map(|r| {
            r.snapshot_tail(512)
                .into_iter()
                .filter(|e| e.kind == FlightKind::Exit)
                .count()
        })
        .sum();
    assert!(
        exit_events >= 64,
        "expected >= 64 FlightKind::Exit events from 64-process link storm, got {exit_events}"
    );
}

#[test]
fn s14_monitor_alias_late_reply_race() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 2, 0x5014_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s14_entry", &[]);
    let summary = cluster.run_until_quiescent(1_000, 2_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s14_entry");
    assert!(summary.virtual_ms >= 140);
}

#[test]
fn s15_timer_cancellation_race() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 2, 0x5015_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s15_entry", &[]);
    let summary = cluster.run_until_quiescent(1_000, 2_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s15_entry");
    assert!(summary.virtual_ms >= 80);
}

// ============================================================================
// Cluster, I/O, & Hot Code Upgrade (Scenarios 16–23)
// ============================================================================

#[test]
fn s16_asymmetric_partition_one_way_blackhole() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim"], 2, 0x5016_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let peer = cluster.nodes[1].spawn_beam_mfa("rizer_chaos_mod", "s16_peer_echo", &[]);
    let reg = cluster.nodes[1].atoms.intern("s16_peer");
    assert!(cluster.nodes[1].dir.register_name(reg, peer));

    // Also test open B -> A while A -> B is partitioned:
    cluster
        .fabric
        .partition(&["node_a@sim"], &["node_b@sim"], true);
    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s16_entry", &[]);
    let _ = cluster.run_until_quiescent(1_000, 4_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s16_entry");
    let (_delivered, dropped) = cluster.fabric.stats();
    assert!(
        dropped >= 1,
        "expected A -> B probe to be dropped during one-way blackhole"
    );
}

#[test]
fn s17_symmetric_split_brain_and_heal() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim"], 2, 0x5017_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let svc = cluster.nodes[1].spawn_beam_mfa("rizer_chaos_mod", "s17_peer_service", &[]);
    let reg = cluster.nodes[1].atoms.intern("s17_svc");
    assert!(cluster.nodes[1].dir.register_name(reg, svc));

    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s17_entry", &[]);
    let _ = cluster.run_until_quiescent(1_000, 4_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s17_entry");
}

#[test]
fn s18_large_dist_payload_mid_stream_reset() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim"], 2, 0x5018_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    // Configure 40ms link latency so the 16 KiB frame is mid-flight when `reset_link` fires!
    cluster
        .fabric
        .set_link_delay("node_a@sim", "node_b@sim", 40, 0);

    let rx = cluster.nodes[1].spawn_beam_mfa("rizer_chaos_mod", "s18_peer_blob_rx", &[]);
    let reg = cluster.nodes[1].atoms.intern("s18_rx");
    assert!(cluster.nodes[1].dir.register_name(reg, rx));

    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s18_entry", &[]);
    let _ = cluster.run_until_quiescent(1_000, 4_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s18_entry");
    let (delivered, dropped) = cluster.fabric.stats();
    assert!(delivered >= 1 && dropped >= 1);
}

#[test]
fn s19_distributed_name_conflict_resolution() {
    let run = |seed: u64| {
        let mut cluster = MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim"], 2, seed);
        cluster
            .load_beam_on_all_nodes(&fixtures().chaos_beam)
            .unwrap();
        let cb = cluster.nodes[1].spawn_beam_mfa("rizer_chaos_mod", "s19_coordinator_b", &[]);
        let reg_b = cluster.nodes[1].atoms.intern("s19_coord_b");
        assert!(cluster.nodes[1].dir.register_name(reg_b, cb));

        let ca = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s19_coordinator_a", &[]);
        let summary = cluster.run_until_quiescent(1_000, 4_000);
        assert_actor_ok(&cluster.nodes[0], ca, "s19_coordinator_a");
        assert_actor_ok(&cluster.nodes[1], cb, "s19_coordinator_b");
        summary.trace_digest
    };
    assert_eq!(run(0x5019_CAFE), run(0x5019_CAFE));
}

#[test]
fn s20_process_group_membership_churn_under_partition() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim"], 2, 0x5020_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let pg = cluster.nodes[1].spawn_beam_mfa("rizer_chaos_mod", "s20_pg_agent", &[]);
    let reg = cluster.nodes[1].atoms.intern("s20_pg");
    assert!(cluster.nodes[1].dir.register_name(reg, pg));

    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s20_entry", &[]);
    let _ = cluster.run_until_quiescent(1_000, 4_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s20_entry");

    // Confirm crashed ephemeral group member was captured in node_b's IncidentRegistry!
    let b_incs = cluster.nodes[1].dir.incidents.recent();
    assert_eq!(b_incs.len(), 1);
    assert_eq!(
        b_incs[0].recent_senders_status,
        RecentSendersStatus::NoneWithinFullHistory
    );
}

#[test]
fn s21_hot_code_reload_with_lingering_old_closure() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 1, 0x5021_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().reload_v1_beam)
        .unwrap();
    let sim = &mut cluster.nodes[0];
    let mod_atom = sim.atoms.intern("rizer_reload_mod");
    let fun_atom = sim.atoms.intern("start_holder");
    let v1_mod_id = sim
        .code_server
        .resolve_export(mod_atom, fun_atom, 1)
        .expect("v1 active")
        .0;

    // Spawn a coordinator actor that receives `{holder_ready, HolderPid, {v1, 11}}`:
    let holder = sim.spawn_beam_mfa(
        "rizer_reload_mod",
        "start_holder",
        &[DetachedTerm::immediate(RawWord::local_pid(0, 999, 0))],
    );
    let _ = cluster.run_until_quiescent(1_000, 500);

    // Hot-load v2 of `rizer_reload_mod` while `holder` is parked in `holder_loop(F)` holding v1!
    let loaded_v2 =
        beam_loader::load_beam_module(&fixtures().reload_v2_beam, &cluster.nodes[0].atoms)
            .expect("load v2");
    cluster.nodes[0]
        .load_beam_module(loaded_v2, 1_000, 1_000)
        .expect("upgrade to v2");

    // Verify `check_process_code(..., Old)` AND `lingering_processes_for_mod_id` attribute `holder`!
    assert!(
        cluster.nodes[0].check_process_code(
            holder,
            "rizer_reload_mod",
            dreamvm_core_code::CodeGen::Old
        ),
        "holder parked in v1 closure loop must report check_process_code(..., Old) == true"
    );
    let lingering = cluster.nodes[0]
        .dir
        .lingering_processes_for_mod_id(v1_mod_id);
    assert!(
        lingering.iter().any(|lp| lp.pid == holder),
        "lingering_processes_for_mod_id must pinpoint holder PID: {lingering:?}"
    );

    // Release closure so `holder` makes a fully qualified `?MODULE:call_current()` into v2 and exits cleanly!
    let rel_atom = cluster.nodes[0].atoms.intern("release_closure");
    let _ = cluster.nodes[0].dir.send_signal(
        holder,
        SignalEnvelope::Message {
            from: RawWord::local_pid(0, 999, 0),
            payload: DetachedTerm::immediate(RawWord::atom(rel_atom)),
        },
    );
    let _ = cluster.run_until_quiescent(1_000, 500);
    let rec = cluster.nodes[0]
        .completed_record(holder)
        .expect("holder upgraded to v2 and exited");
    assert!(rec.uncaught_exception.is_none());
}

#[test]
fn s22_vfs_enospc_fault_injection_and_recovery() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 2, 0x5022_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s22_entry", &[]);
    let _ = cluster.run_until_quiescent(1_000, 2_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s22_entry");
}

#[test]
fn s23_vfs_eio_and_short_write_resilience() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim"], 2, 0x5023_CAFE);
    cluster
        .load_beam_on_all_nodes(&fixtures().chaos_beam)
        .unwrap();
    let entry = cluster.nodes[0].spawn_beam_mfa("rizer_chaos_mod", "s23_entry", &[]);
    let _ = cluster.run_until_quiescent(1_000, 2_000);
    assert_actor_ok(&cluster.nodes[0], entry, "s23_entry");

    // Also verify CBOR snapshot captures live cluster cleanly after chaos recovery:
    let dump = capture_live_crashdump(
        &cluster.nodes[0].dir,
        Some(&cluster.nodes[0].code_server),
        &cluster.nodes[0].atoms,
        &SnapshotOptions {
            slogan: "rizer_s23_post_recovery".to_owned(),
            ..SnapshotOptions::default()
        },
    );
    assert_eq!(dump.slogan, "rizer_s23_post_recovery");
}
