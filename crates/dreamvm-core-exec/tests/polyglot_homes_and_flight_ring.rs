#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use core::future::Future;
use core::task::{Context, Poll, Waker};
use std::cell::RefCell;
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::task::Wake;
use std::time::Duration;

use dreamvm_core_actor::{
    ACTOR_HOT_BYTE_SIZE, AsyncHandle, BeamDecode, BeamEncode, BoundaryOutcome, CallAction,
    CastAction, DetachedTerm, FiberCoroutine, FiberCtx, FiberStep, FlatMapFieldCache, FlightEvent,
    FlightKind, GenCallFrom, MigrationError, SentTo, ServiceCtx, ThreadTierPool, TypedGenServer,
    decode_from_owner, gate_bits,
};
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::{MultiSchedulerPool, SimCluster};
use dreamvm_core_heap::{AllocCategory, Processes, RegionOwner};
use dreamvm_core_word::{ATOM_ERROR, ATOM_OK, AtomTable, RawWord};

static ORIGIN_LOCK: Mutex<()> = Mutex::new(());

// ----------------------------------------------------------------------------
// Home 2 Fixture: Strongly-Typed Rust `GenServer` (`ServiceHome`)
// ----------------------------------------------------------------------------
struct CounterService {
    total: i64,
    deferred_caller: Option<GenCallFrom>,
}

impl TypedGenServer for CounterService {
    type CallReq = (RawWord, i64);
    type CallReply = (RawWord, i64);
    type CastMsg = i64;

    fn handle_call(
        &mut self,
        from: &GenCallFrom,
        req: Self::CallReq,
        _ctx: &mut ServiceCtx<'_>,
    ) -> CallAction<Self::CallReply> {
        let (_tag, delta) = req;
        if delta == -999 {
            // Defer reply until a subsequent `$gen_cast` arrives!
            self.deferred_caller = Some(from.clone());
            return CallAction::Defer;
        }
        self.total += delta;
        CallAction::Reply((RawWord::atom(ATOM_OK), self.total))
    }

    fn handle_cast(&mut self, bonus: Self::CastMsg, ctx: &mut ServiceCtx<'_>) -> CastAction {
        self.total += bonus;
        if let Some(waiter) = self.deferred_caller.take() {
            ctx.reply(&waiter, &(RawWord::atom(ATOM_OK), self.total));
        }
        CastAction::Continue
    }
}

// ----------------------------------------------------------------------------
// Home 3 Fixture: Scheduler-Pinned Yielding `FiberHome` With GC-Relocated Roots
// ----------------------------------------------------------------------------
struct RootedAccumulatorFiber {
    stage: u8,
    roots: [RawWord; 2],
    beam_sum: i64,
}

impl FiberCoroutine for RootedAccumulatorFiber {
    fn resume(&mut self, ctx: &mut FiberCtx<'_>) -> FiberStep {
        match self.stage {
            0 => {
                // Allocate a 2-tuple `{40, 60}` on `Young` and hold it in `self.roots[0]` across yields + Minor GC!
                let pair = (40_i64, 60_i64).encode_to_owner(ctx.heap);
                self.roots[0] = pair;
                self.stage = 1;
                FiberStep::Yield
            }
            1 => {
                // Force churn on `Young` + explicit Minor GC to relocate `self.roots[0]`!
                for k in 0..40_i64 {
                    let _garbage = (k, k + 1, k + 2).encode_to_owner(ctx.heap);
                }
                let _stats = ctx.heap.collect_minor(&mut self.roots, None);
                // Invoke a real `.beam` function on our SAME `Pid` (`ActivationStack`)!
                let (a, b): (i64, i64) = decode_from_owner(ctx.heap, self.roots[0]).unwrap();
                self.stage = 2;
                FiberStep::ApplyBeam {
                    mod_name: "c12_poly_peer".to_owned(),
                    fun_name: "beam_self_and_calc".to_owned(),
                    args: vec![RawWord::small(a + b)],
                    catch_exceptions: false,
                }
            }
            2 => {
                if let Some(BoundaryOutcome::Returned(ret_w)) = ctx.apply_outcome {
                    let (called_pid, doubled): (RawWord, i64) =
                        decode_from_owner(ctx.heap, ret_w).unwrap();
                    // Same-pid `ActivationStack`: `self()` inside `.beam` MUST equal `ctx.self_pid`!
                    assert_eq!(called_pid, ctx.self_pid);
                    self.beam_sum = doubled;
                }
                self.stage = 3;
                FiberStep::Done(RawWord::small(self.beam_sum))
            }
            _ => FiberStep::Done(RawWord::small(self.beam_sum)),
        }
    }

    fn pinned_roots_mut(&mut self) -> &mut [RawWord] {
        &mut self.roots
    }
}

/// Encodes `value` as a detached message payload.
fn detached<T: BeamEncode>(value: &T) -> DetachedTerm {
    let mut heap = RegionOwner::with_capacity(64, 64);
    let word = value.encode_to_owner(&mut heap);
    DetachedTerm::from_owner(&mut heap, word)
}

/// Polls an external home's body on this thread, parking between wakes, as a
/// caller's executor would.
fn block_on_external<F: Future>(handle: &AsyncHandle, body: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut body = std::pin::pin!(body);
    loop {
        handle.set_external_waker(&waker);
        if let Poll::Ready(out) = body.as_mut().poll(&mut cx) {
            return out;
        }
        std::thread::park();
    }
}

#[test]
fn all_five_polyglot_rust_homes_pending_request_cancel_same_pid_apply_and_flight_ring() {
    let _serial = ORIGIN_LOCK.lock().unwrap();
    assert_eq!(ACTOR_HOT_BYTE_SIZE, 128);
    assert_eq!(core::mem::size_of::<FlightEvent>(), 32);

    let scratch_dir =
        std::env::temp_dir().join(format!("dreamvm_micro_core_c12_{}", std::process::id()));
    std::fs::create_dir_all(&scratch_dir).unwrap();

    let erl_src = r#"-module(c12_poly_peer).
-export([
    beam_self_and_calc/1,
    beam_may_crash/1,
    slow_gen_server_loop/0,
    call_rust_service/2,
    echo_back_to_pid/2,
    crash_receiver_loop/1
]).

%% Returns `{self(), X * 3 + 7}` to prove same-pid Rust -> BEAM continuation preserves `self()`!
beam_self_and_calc(X) ->
    {self(), X * 3 + 7}.

beam_may_crash(0) ->
    erlang:error(zero_forbidden);
beam_may_crash(X) ->
    X * 10.

%% Deliberately replies AFTER receiving an explicit `release_reply` trigger so the test can
%% deterministically drop `PendingRequest` BEFORE the late alias reply is sent!
reply({_To, [alias | Alias] = Tag}, Reply) when is_reference(Alias) ->
    Alias ! {Tag, Reply};
reply({To, Tag}, Reply) ->
    To ! {Tag, Reply}.

slow_gen_server_loop() ->
    receive
        {'$gen_call', From, {slow_op, Val}} ->
            receive
                release_late_reply ->
                    reply(From, {late_reply_should_vanish, Val})
            end,
            slow_gen_server_loop();
        {'$gen_call', From, {fast_op, Val}} ->
            reply(From, {ok, Val + 500}),
            slow_gen_server_loop();
        stop ->
            ok
    end.

%% Real `.beam` caller speaking OTP `$gen_call` + `$gen_cast` to a Rust `ServiceHome`!
call_rust_service(SvcPid, Base) ->
    Alias1 = erlang:alias([reply]),
    SvcPid ! {'$gen_call', {self(), Alias1}, {add, Base}},
    R1 = receive {Alias1, {ok, V1}} -> V1 end,

    %% Deferred call (`-999`) unlocked by `$gen_cast`!
    Alias2 = erlang:alias([reply]),
    SvcPid ! {'$gen_call', {self(), Alias2}, {add, -999}},
    SvcPid ! {'$gen_cast', 25},
    R2 = receive {Alias2, {ok, V2}} -> V2 end,
    R1 * 1000 + R2.

echo_back_to_pid(TargetPid, Multiplier) ->
    receive
        {ping, N} ->
            TargetPid ! {pong, self(), N * Multiplier}
    end.

crash_receiver_loop(0) ->
    erlang:exit(intentional_incident);
crash_receiver_loop(Rem) ->
    receive
        _ -> crash_receiver_loop(Rem - 1)
    end.
"#;

    let erl_path = scratch_dir.join("c12_poly_peer.erl");
    std::fs::write(&erl_path, erl_src).unwrap();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let status = Command::new(erlc)
        .args([
            "-o",
            scratch_dir.to_str().unwrap(),
            erl_path.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "erlc must compile c12_poly_peer.erl");

    let beam_bytes = std::fs::read(scratch_dir.join("c12_poly_peer.beam")).unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&beam_bytes, &atoms).unwrap());
    let cs = Arc::new(cs);

    // ------------------------------------------------------------------------
    // 0. Zero-AST `BeamEncode` / `BeamDecode` + `FlatMapFieldCache` O(1) Slot Hit
    // ------------------------------------------------------------------------
    {
        let mut owner = RegionOwner::with_capacity(64, 64);
        let k_id = atoms.intern("id");
        let k_score = atoms.intern("score");
        let kt = owner.intern_literal_key_tuple(&[RawWord::atom(k_id), RawWord::atom(k_score)]);
        let map_w = owner.intern_literal_flatmap(kt, &[RawWord::small(42), RawWord::small(900)]);

        let cache_score = FlatMapFieldCache::new();
        for _ in 0..3 {
            let decoded_score = owner
                .with_turn_read(map_w, |read, bw| {
                    let f = cache_score.get_atom_field(read, bw, k_score)?;
                    i64::decode_from_turn(read, f)
                })
                .flatten();
            assert_eq!(decoded_score, Some(900));
        }

        let complex: Result<(i64, Vec<u8>), i32> = Ok((777, vec![1, 2, 3, 4, 5]));
        let w = complex.encode_to_owner(&mut owner);
        let roundtrip: Result<(i64, Vec<u8>), i32> = decode_from_owner(&owner, w).unwrap();
        assert_eq!(roundtrip, complex);
    }

    let baseline_proc_bytes = Processes::live_bytes();

    // ------------------------------------------------------------------------
    // Part A: `SimCluster` — Homes 1 (`AsyncFuture`), 2 (`ServiceHome`), 3 (`FiberHome`),
    //         Drop-Safe `PendingRequest` Cancellation, Same-Pid `apply` & `apply_caught`,
    //         and `FlightRing` `IncidentSnapshot`!
    // ------------------------------------------------------------------------
    {
        let mut sim = SimCluster::with_code_and_atoms(
            4,
            0x1234_5678_9ABC_DEF0,
            Arc::clone(&cs),
            Arc::clone(&atoms),
        );
        sim.set_default_gates(gate_bits::FLIGHT_RING);

        // Home 2: Spawn Rust `CounterService` and call it from a real `.beam` actor!
        let svc_pid = sim.spawn_service(CounterService {
            total: 100,
            deferred_caller: None,
        });
        let beam_caller = sim.spawn_beam_mfa(
            "c12_poly_peer",
            "call_rust_service",
            &[
                DetachedTerm::immediate(svc_pid),
                DetachedTerm::immediate(RawWord::small(15)),
            ],
        );

        // Home 3: Spawn scheduler-pinned `RootedAccumulatorFiber` (`pinned_roots` + Minor GC + same-pid `.beam` apply)!
        let fiber_pid = sim.spawn_fiber(RootedAccumulatorFiber {
            stage: 0,
            roots: [RawWord::nil(); 2],
            beam_sum: 0,
        });
        assert_eq!(
            sim.try_migrate_actor(fiber_pid, 3),
            Err(MigrationError::PinnedFiberSystemLimit),
            "scheduler-pinned FiberHome must reject migration with PinnedFiberSystemLimit"
        );

        // Migration moves a runnable between-turns BEAM actor onto the destination
        // shard (route, residency, and run queues), reports a Rust home that keeps
        // its scheduler, and rejects unknown pids.
        let migrant = sim.spawn_beam_mfa("c12_poly_peer", "slow_gen_server_loop", &[]);
        let (src_sched, _, src_slot_idx) = migrant.as_pid().expect("migrant pid");
        assert_eq!(
            sim.try_migrate_actor(migrant, 2),
            Ok(true),
            "runnable BEAM actor must move onto scheduler 2"
        );
        let (route_sched, route_idx) = sim
            .dir
            .slot_for_pid(migrant)
            .map(|slot| slot.route())
            .expect("migrated pid stays routed");
        assert_eq!(route_sched, 2, "migration must republish the pid route");
        assert!(
            sim.shards[2].slots[route_idx as usize].is_some(),
            "migrated actor must reside on the destination shard"
        );
        assert!(
            sim.shards[2].run_queue.contains(&route_idx),
            "migrated runnable actor must join the destination run queue"
        );
        assert!(
            !sim.shards[src_sched as usize]
                .run_queue
                .contains(&src_slot_idx),
            "migrated actor must be scrubbed from the source run queue"
        );
        assert!(
            sim.shards[src_sched as usize]
                .slots
                .iter()
                .all(|s| s.as_ref().is_none_or(|a| a.hot.pid != migrant)),
            "migrated actor must no longer reside on the source shard"
        );
        assert_eq!(
            sim.try_migrate_actor(migrant, 2),
            Ok(true),
            "migrating onto the resident scheduler is already satisfied"
        );
        assert_eq!(
            sim.try_migrate_actor(svc_pid, 2),
            Ok(false),
            "a Rust ServiceHome keeps its scheduler and cannot move now"
        );
        assert_eq!(
            sim.try_migrate_actor(RawWord::small(0xF00D), 2),
            Err(MigrationError::ActorNotFound),
            "an unknown pid must reject migration with ActorNotFound"
        );

        // Home 1: Spawn `AsyncFutureHome` testing:
        //  (a) Drop-cancelled `PendingRequest` retiring alias/monitor BEFORE mailbox reuse!
        //  (b) Successful `PendingRequest` `$gen_call`!
        //  (c) Same-pid `apply_beam` (`self()` == `handle.self_pid()`) & `apply_beam_caught`!
        let slow_srv = sim.spawn_beam_mfa("c12_poly_peer", "slow_gen_server_loop", &[]);
        let atom_add = atoms.intern("slow_op");
        let atom_fast = atoms.intern("fast_op");
        let atom_release = atoms.intern("release_late_reply");
        let atom_stop = atoms.intern("stop");
        let atom_zero_err = atoms.intern("zero_forbidden");

        let async_pid = sim.spawn_async_future(move |handle| async move {
            let my_pid = handle.self_pid();

            // 1. Start a `$gen_call` to `slow_srv`, poll once so `StartCall` is dispatched,
            //    and then DROP `PendingRequest` before `slow_srv` replies!
            {
                let req1 = (RawWord::atom(atom_add), 42_i64).encode_detached();
                let mut pending = Box::pin(handle.call_gen_server(slow_srv, req1));
                // Poll once via `sleep_ms(1)` yield so `StartCall` actually registers & sends!
                let _ = core::future::poll_fn(|cx| {
                    let _ = pending.as_mut().poll(cx);
                    core::task::Poll::Ready(())
                })
                .await;
                handle.sleep_ms(1).await;
                drop(pending); // <--- Drops `PendingRequest` while `ACTIVE`!
            }

            // Trigger `slow_srv` to send its late reply to the now-retired one-shot alias!
            handle.send(
                SentTo::Process(slow_srv),
                DetachedTerm::immediate(RawWord::atom(atom_release)),
            );
            handle.sleep_ms(2).await;

            // Reuse our mailbox immediately for a fresh `$gen_call` AND a direct self-send:
            // the late reply from the dropped `PendingRequest` MUST NOT pollute our mailbox!
            let req2 = (RawWord::atom(atom_fast), 50_i64).encode_detached();
            let fast_reply = handle.call_gen_server(slow_srv, req2).await.unwrap();
            let mut tmp = RegionOwner::with_capacity(16, 8);
            let rw = fast_reply.materialize_into(&mut tmp);
            let (ok_tag, fast_val): (RawWord, i64) = decode_from_owner(&tmp, rw).unwrap();
            assert_eq!(ok_tag, RawWord::atom(ATOM_OK));
            assert_eq!(fast_val, 550);

            handle.send(
                SentTo::Process(my_pid),
                DetachedTerm::immediate(RawWord::small(77)),
            );
            let clean_self_msg = match handle.recv().await {
                DetachedTerm::Immediate(w) => w.as_small().unwrap(),
                other => panic!("mailbox polluted by late alias reply: {other:?}"),
            };
            assert_eq!(clean_self_msg, 77);

            // 2. Same-pid Rust -> BEAM `apply_beam` (`self()` inside `.beam` == `my_pid`!)
            let beam_ret = handle
                .apply_beam(
                    "c12_poly_peer",
                    "beam_self_and_calc",
                    vec![DetachedTerm::immediate(RawWord::small(10))],
                )
                .await;
            let bw = beam_ret.materialize_into(&mut tmp);
            let (beam_seen_pid, calc_val): (RawWord, i64) = decode_from_owner(&tmp, bw).unwrap();
            assert_eq!(beam_seen_pid, my_pid);
            assert_eq!(calc_val, 37);

            // 3. Same-pid Rust -> BEAM `apply_beam_caught` catching `erlang:error(zero_forbidden)`!
            let caught = handle
                .apply_beam_caught(
                    "c12_poly_peer",
                    "beam_may_crash",
                    vec![DetachedTerm::immediate(RawWord::small(0))],
                )
                .await;
            let exc = caught.expect_err("expected caught zero_forbidden");
            assert_eq!(exc.class, RawWord::atom(ATOM_ERROR));
            assert_eq!(exc.reason.as_atom(), Some(atom_zero_err));

            handle.send(
                SentTo::Process(slow_srv),
                DetachedTerm::immediate(RawWord::atom(atom_stop)),
            );
            RawWord::small(fast_val + clean_self_msg + calc_val)
        });

        // Also spawn a `.beam` actor that receives from 2 distinct senders and then crashes,
        // verifying `FlightRing::extract_incident` identifies its recent senders!
        let crash_target = sim.spawn_beam_mfa(
            "c12_poly_peer",
            "crash_receiver_loop",
            &[DetachedTerm::immediate(RawWord::small(1))],
        );
        let sender_actor = sim.spawn_async_future(move |h| async move {
            h.send(
                SentTo::Process(crash_target),
                DetachedTerm::immediate(RawWord::small(999)),
            );
            RawWord::atom(ATOM_OK)
        });

        sim.run_until_quiescent(32, 200_000);

        // Verify Home 2 (`ServiceHome`) result: `R1 = 115`, `R2 = 140` -> `115_140`!
        let caller_ret = match sim
            .completed_record(beam_caller)
            .unwrap()
            .normal_return
            .unwrap()
        {
            DetachedTerm::Immediate(w) => w.as_small().unwrap(),
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(caller_ret, 115_140);

        // Verify Home 3 (`FiberHome`) result: `(40 + 60) * 3 + 7 == 307`!
        let fiber_ret = match sim
            .completed_record(fiber_pid)
            .unwrap()
            .normal_return
            .unwrap()
        {
            DetachedTerm::Immediate(w) => w.as_small().unwrap(),
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(fiber_ret, 307);

        // Verify Home 1 (`AsyncFutureHome`) result: `550 + 77 + 37 == 664`!
        let async_ret = match sim
            .completed_record(async_pid)
            .unwrap()
            .normal_return
            .unwrap()
        {
            DetachedTerm::Immediate(w) => w.as_small().unwrap(),
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(async_ret, 664);

        // Stop `svc_pid` cleanly so all actors exit before leak check.
        sim.exit_external(
            svc_pid,
            DetachedTerm::immediate(RawWord::atom(atoms.intern("kill"))),
        );
        sim.run_until_quiescent(32, 10_000);

        // Verify `32 B` `FlightRing` captured `SchedIn`, `Send`, `BoundaryCross`, `Gc`, `Exit`,
        // AND `extract_incident(crash_target)` pinpointed `sender_actor`!
        let snap = sim.flight_ring.snapshot();
        assert!(!snap.is_empty());
        assert!(snap.iter().any(|e| e.kind == FlightKind::BoundaryCross));
        assert!(snap.iter().any(|e| e.kind == FlightKind::Send));
        assert!(snap.iter().any(|e| e.kind == FlightKind::Exit));

        let incident = sim.flight_ring.extract_incident(crash_target);
        assert!(
            incident.recent_senders.contains(&sender_actor),
            "IncidentSnapshot must identify sender_actor in recent_senders: {incident:?}"
        );
    }
    assert_eq!(
        Processes::live_bytes(),
        baseline_proc_bytes,
        "SimCluster leaked OriginAlloc<Processes> bytes after polyglot homes test"
    );

    // ------------------------------------------------------------------------
    // Part B: `MultiSchedulerPool` — Home 4 (`ThreadHome` + `ThreadTierPool` Ceiling &
    //         `DrainThreadIdle`) and an external async home (`with_process`: a
    //         `!Send` + `!'static` body polled on the caller's thread)!
    // ------------------------------------------------------------------------
    {
        let mut pool = MultiSchedulerPool::new(4, Arc::clone(&cs), Arc::clone(&atoms), 32);
        let tier_pool = ThreadTierPool::new(1); // Strict ceiling = 1 OS thread!

        let atom_ping = atoms.intern("ping");
        let atom_pong = atoms.intern("pong");

        // External async home (`with_process`): its body runs on this thread, so it
        // borrows a `!Send` `Rc<RefCell<Vec<i64>>>` AND a `!'static` `&mut stack_counter`
        // while acting as a real BEAM `Pid`.
        let local_rc: Rc<RefCell<Vec<i64>>> = Rc::new(RefCell::new(Vec::new()));
        let mut stack_counter: i64 = 10;

        let (scoped_pid_observed, handle) = pool.spawn_external();
        block_on_external(&handle, async {
            let my_pid = handle.self_pid();

            // Spawn a `.beam` echo peer targeting the external home's pid.
            let beam_echo = pool.spawn_beam_mfa(
                "c12_poly_peer",
                "echo_back_to_pid",
                &[
                    DetachedTerm::immediate(my_pid),
                    DetachedTerm::immediate(RawWord::small(6)),
                ],
            );
            handle.send(
                SentTo::Process(beam_echo),
                detached(&(RawWord::atom(atom_ping), 7_i64)),
            );

            let mut heap = RegionOwner::with_capacity(64, 64);
            let reply = handle.recv().await;
            let rw = reply.materialize_into(&mut heap);
            let (tag, from_peer, prod): (RawWord, RawWord, i64) =
                decode_from_owner(&heap, rw).unwrap();
            assert_eq!(tag, RawWord::atom(atom_pong));
            assert_eq!(from_peer, beam_echo);
            assert_eq!(prod, 42);

            // Mutate `!Send` `Rc<RefCell<...>>` and `!'static` `&mut stack_counter`!
            local_rc.borrow_mut().push(prod);
            stack_counter += prod;

            // Home 4 (`ThreadHome`): spawn dedicated OS thread under `ThreadTierPool(1)`
            // exchanging `SPACE_DETACHED` messages with the external home.
            let (thread_pid, thread_join, thread_bridge) = pool
                .spawn_thread(&tier_pool, Duration::from_secs(2), move |tctx| {
                    let msg = tctx
                        .recv_timeout(Duration::from_secs(2))
                        .expect("ThreadHome must receive message on its Pid");
                    let w = msg.materialize_into(&mut tctx.local_heap);
                    let v: i64 = decode_from_owner(&tctx.local_heap, w).unwrap();
                    tctx.send_encoded(my_pid, &(v + 1000));
                    Ok(DetachedTerm::immediate(RawWord::small(v + 1000)))
                })
                .expect("ThreadTierPool(1) must grant first permit");

            handle.send(SentTo::Process(thread_pid), detached(&234_i64));
            let thread_ans = handle.recv().await;
            let tw = thread_ans.materialize_into(&mut heap);
            let tv: i64 = decode_from_owner(&heap, tw).unwrap();
            assert_eq!(tv, 1234);

            thread_join.join().unwrap();
            assert!(
                thread_bridge
                    .drain_idle_completed
                    .load(core::sync::atomic::Ordering::Acquire),
                "ThreadHome must complete DrainThreadIdle before releasing permit"
            );
            assert_eq!(
                tier_pool.active_permits(),
                0,
                "ThreadTierPool permit must return to 0 after DrainThreadIdle"
            );

            local_rc.borrow_mut().push(tv);
        });
        handle.finish();

        assert_eq!(&*local_rc.borrow(), &[42, 1234]);
        assert_eq!(stack_counter, 52);

        // Killing the actor behind an external body closes it for the caller.
        let (killed_pid, killed_handle) = pool.spawn_external();
        assert!(pool.exit_external(
            killed_pid,
            DetachedTerm::immediate(RawWord::atom(atoms.intern("kill")))
        ));
        block_on_external(
            &killed_handle,
            core::future::poll_fn(|_cx| {
                if killed_handle.is_closed() {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            }),
        );

        assert!(
            pool.wait_until_idle(Duration::from_secs(5)),
            "pool must drain both finished and killed external homes"
        );
        assert!(!pool.dir.is_alive(scoped_pid_observed));
        assert!(!pool.dir.is_alive(killed_pid));
        assert_eq!(
            pool.completed_record(killed_pid)
                .unwrap()
                .exit_reason
                .as_atom(),
            Some(atoms.intern("killed"))
        );

        pool.clear_completed_records();
        pool.shutdown_and_join();
    }
    assert_eq!(
        Processes::live_bytes(),
        baseline_proc_bytes,
        "MultiSchedulerPool leaked OriginAlloc<Processes> bytes after ThreadHome + external home"
    );

    let _ = std::fs::remove_dir_all(&scratch_dir);
}

#[test]
fn sim_try_migrate_actor_requires_runnable_and_scrubs_source_run_queue() {
    let scratch_dir = std::env::temp_dir().join(format!(
        "dreamvm_c12_migrate_runnable_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch_dir);
    std::fs::create_dir_all(&scratch_dir).unwrap();
    let erl_path = scratch_dir.join("sim_migrate_probe.erl");
    std::fs::write(
        &erl_path,
        "-module(sim_migrate_probe).\n-export([wait/0]).\nwait() -> receive stop -> ok end.\n",
    )
    .unwrap();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let status = Command::new(erlc)
        .args([
            "-o",
            scratch_dir.to_str().unwrap(),
            erl_path.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "erlc must compile sim_migrate_probe.erl");
    let beam_bytes = std::fs::read(scratch_dir.join("sim_migrate_probe.beam")).unwrap();

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    let code_mod = load_beam_module(&beam_bytes, &atoms).expect("load sim_migrate_probe.beam");
    cs.register_module(code_mod);
    let cs = Arc::new(cs);

    let mut sim =
        SimCluster::with_code_and_atoms(3, 0xCAFE_BABE, Arc::clone(&cs), Arc::clone(&atoms));

    // 1. A waiting (non-runnable) actor must be declined with `Ok(false)`.
    let waiting = sim.spawn_beam_mfa("sim_migrate_probe", "wait", &[]);
    sim.run_until_quiescent(1_000, 100);
    let (wait_sched, wait_idx) = sim.dir.slot_for_pid(waiting).unwrap().route();
    let dest = (wait_sched + 1) % 3;
    assert_eq!(
        sim.try_migrate_actor(waiting, dest),
        Ok(false),
        "non-runnable WaitingRecv actor must not migrate"
    );
    assert_eq!(
        sim.dir.slot_for_pid(waiting).unwrap().route(),
        (wait_sched, wait_idx),
        "declined migration must keep route and residency on source shard"
    );

    // 2. A fresh runnable actor migrates cleanly, leaving the source run queue empty of it.
    let runner = sim.spawn_beam_mfa("sim_migrate_probe", "wait", &[]);
    let (src_sched, _, src_idx) = runner.as_pid().unwrap();
    let dst_sched = (src_sched + 1) % 3;
    assert_eq!(sim.try_migrate_actor(runner, dst_sched), Ok(true));
    let (new_sched, new_idx) = sim.dir.slot_for_pid(runner).unwrap().route();
    assert_eq!(new_sched, dst_sched);
    assert!(
        !sim.shards[src_sched as usize].run_queue.contains(&src_idx),
        "source scheduler run queue must be scrubbed of the migrated slot"
    );
    assert!(
        sim.shards[dst_sched as usize].run_queue.contains(&new_idx),
        "destination scheduler run queue must contain the migrated slot"
    );

    let _ = std::fs::remove_dir_all(&scratch_dir);
}
