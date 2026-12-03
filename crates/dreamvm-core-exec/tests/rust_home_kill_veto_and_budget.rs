#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! **CR-7 (`rust_home_kill_veto_and_budget`)**
//!
//! 1. Direct `exit(Pid, kill)` (`is_untrappable_kill` / `SLOT_KILLED_BIT`) queued alongside a
//!    normal message terminates a parked `NativeAsync` (`AsyncFutureHome` & `AsyncActorBody`)
//!    and `NativeCoroutine` (`FiberCoroutine`) Rust home with `killed` without executing
//!    post-kill continuation code: in both orders on the deterministic cluster, and with the
//!    kill first across scheduler threads, where a message sent first may legitimately run.
//! 2. Message-processing and reduction-bound turns yield fairly at the `2,000`-reduction budget
//!    boundary across sibling BEAM and Rust actors.

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_core_actor::{
    AsyncActorBody, AsyncPoll, AsyncTurnCtx, DetachedTerm, FiberCoroutine, FiberCtx, FiberStep,
};
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::{MultiSchedulerPool, SimCluster};
use dreamvm_core_heap::{AllocCategory, Processes};
use dreamvm_core_word::{AtomTable, RawWord};

static TEST_SERIAL: Mutex<()> = Mutex::new(());

struct ParkedAsyncBody {
    parked: Arc<AtomicBool>,
    post_kill_resumed: Arc<AtomicBool>,
}

impl AsyncActorBody for ParkedAsyncBody {
    fn poll_turn(&mut self, ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        if let Some(_msg) = ctx.recv_pop() {
            self.post_kill_resumed.store(true, Ordering::SeqCst);
            return AsyncPoll::Ready(RawWord::small(999));
        }
        self.parked.store(true, Ordering::SeqCst);
        AsyncPoll::WaitRecv
    }
}

struct ParkedFiberBody {
    parked: Arc<AtomicBool>,
    post_kill_resumed: Arc<AtomicBool>,
}

impl FiberCoroutine for ParkedFiberBody {
    fn resume(&mut self, ctx: &mut FiberCtx<'_>) -> FiberStep {
        if let Some(_msg) = ctx.try_pop_message() {
            self.post_kill_resumed.store(true, Ordering::SeqCst);
            return FiberStep::Done(RawWord::small(888));
        }
        self.parked.store(true, Ordering::SeqCst);
        FiberStep::WaitRecv
    }
}

#[test]
fn cr7_direct_kill_vetoes_parked_native_async_and_fiber_without_resuming_continuation() {
    let _serial = TEST_SERIAL.lock().unwrap();
    let baseline = Processes::live_bytes();

    for msg_first in [true, false] {
        // 1. Deterministic `SimCluster` test across `AsyncActorBody`, `AsyncFutureHome`, and `FiberCoroutine`.
        let mut sim = SimCluster::new(1, 0x7777_1111_2222_3333);
        let atom_kill = sim.dir.atom_kill;
        let atom_killed = sim.dir.atom_killed;

        let async_parked = Arc::new(AtomicBool::new(false));
        let async_resumed = Arc::new(AtomicBool::new(false));
        let p_async = sim.spawn_rust_async(Box::new(ParkedAsyncBody {
            parked: Arc::clone(&async_parked),
            post_kill_resumed: Arc::clone(&async_resumed),
        }));

        let future_parked = Arc::new(AtomicBool::new(false));
        let future_resumed = Arc::new(AtomicBool::new(false));
        let fp = Arc::clone(&future_parked);
        let fr = Arc::clone(&future_resumed);
        let p_future = sim.spawn_async_future(move |handle| async move {
            fp.store(true, Ordering::SeqCst);
            let _ = handle.recv().await;
            fr.store(true, Ordering::SeqCst);
            RawWord::small(777)
        });

        let fiber_parked = Arc::new(AtomicBool::new(false));
        let fiber_resumed = Arc::new(AtomicBool::new(false));
        let p_fiber = sim.spawn_fiber(ParkedFiberBody {
            parked: Arc::clone(&fiber_parked),
            post_kill_resumed: Arc::clone(&fiber_resumed),
        });

        // Step until all three Rust homes park on `WaitingRecv`.
        sim.run_until_quiescent(2_000, 64);
        assert!(async_parked.load(Ordering::SeqCst));
        assert!(future_parked.load(Ordering::SeqCst));
        assert!(fiber_parked.load(Ordering::SeqCst));
        assert!(!async_resumed.load(Ordering::SeqCst));
        assert!(!future_resumed.load(Ordering::SeqCst));
        assert!(!fiber_resumed.load(Ordering::SeqCst));

        for pid in [p_async, p_future, p_fiber] {
            if msg_first {
                assert!(sim.send_external(pid, DetachedTerm::immediate(RawWord::small(42))));
                assert!(sim.exit_external(pid, DetachedTerm::immediate(RawWord::atom(atom_kill))));
            } else {
                assert!(sim.exit_external(pid, DetachedTerm::immediate(RawWord::atom(atom_kill))));
                let _ = sim.send_external(pid, DetachedTerm::immediate(RawWord::small(42)));
            }
        }

        sim.run_until_quiescent(2_000, 128);

        assert!(
            !async_resumed.load(Ordering::SeqCst),
            "post-kill AsyncActorBody continuation must NEVER run (msg_first={msg_first})"
        );
        assert!(
            !future_resumed.load(Ordering::SeqCst),
            "post-kill AsyncFutureHome continuation must NEVER run (msg_first={msg_first})"
        );
        assert!(
            !fiber_resumed.load(Ordering::SeqCst),
            "post-kill FiberCoroutine continuation must NEVER run (msg_first={msg_first})"
        );

        for pid in [p_async, p_future, p_fiber] {
            assert!(!sim.dir.is_alive(pid));
            let rec = sim
                .completed_record(pid)
                .expect("killed Rust home must have completion record");
            assert!(rec.normal_return.is_none());
            assert_eq!(rec.exit_reason.as_atom(), Some(atom_killed));
        }
    }

    // 2. Multi-threaded `MultiSchedulerPool` test verifying `exit(Pid, kill)` vetoes parked
    //    `AsyncFutureHome` + `FiberCoroutine` across 4 OS scheduler threads.
    {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let cs = Arc::new(CodeServer::new());
        let mut pool = MultiSchedulerPool::new(4, Arc::clone(&cs), Arc::clone(&atoms), 2_000);
        let atom_kill = pool.dir.atom_kill;
        let atom_killed = pool.dir.atom_killed;

        let fib_parked = Arc::new(AtomicBool::new(false));
        let fib_resumed = Arc::new(AtomicBool::new(false));
        let p_fib = pool
            .spawn_fiber(ParkedFiberBody {
                parked: Arc::clone(&fib_parked),
                post_kill_resumed: Arc::clone(&fib_resumed),
            })
            .expect("below the process limit");

        let fut_parked = Arc::new(AtomicBool::new(false));
        let fut_resumed = Arc::new(AtomicBool::new(false));
        let fp = Arc::clone(&fut_parked);
        let fr = Arc::clone(&fut_resumed);
        let p_fut = pool
            .spawn_async_future(move |handle| async move {
                fp.store(true, Ordering::SeqCst);
                let _ = handle.recv().await;
                fr.store(true, Ordering::SeqCst);
                RawWord::small(123)
            })
            .expect("below the process limit");

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !(fib_parked.load(Ordering::Acquire) && fut_parked.load(Ordering::Acquire))
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(fib_parked.load(Ordering::Acquire) && fut_parked.load(Ordering::Acquire));

        // The kill goes first. A message sent before it may wake the target on its
        // own scheduler thread, and OTP lets the target run between two signals'
        // arrivals ("Signals" in the Erlang reference manual orders them, it does not
        // make them atomic), so resuming on that message would be BEAM-conformant.
        // The deterministic cluster above covers message-then-kill, where nothing
        // runs between the two.
        assert!(pool.exit_external(p_fib, DetachedTerm::immediate(RawWord::atom(atom_kill))));
        let _ = pool.send_external(p_fib, DetachedTerm::immediate(RawWord::small(7)));
        assert!(pool.exit_external(p_fut, DetachedTerm::immediate(RawWord::atom(atom_kill))));
        let _ = pool.send_external(p_fut, DetachedTerm::immediate(RawWord::small(8)));

        assert!(pool.wait_until_idle(Duration::from_secs(5)));
        assert!(!fib_resumed.load(Ordering::SeqCst));
        assert!(!fut_resumed.load(Ordering::SeqCst));
        assert_eq!(
            pool.completed_record(p_fib).unwrap().exit_reason.as_atom(),
            Some(atom_killed)
        );
        assert_eq!(
            pool.completed_record(p_fut).unwrap().exit_reason.as_atom(),
            Some(atom_killed)
        );
        pool.shutdown_and_join();
    }

    assert_eq!(
        Processes::live_bytes(),
        baseline,
        "kill veto test must not leak OriginAlloc<Processes> bytes"
    );
}

struct BudgetMsgWorker {
    remaining: usize,
    received: usize,
    sum: i64,
    yield_log: Arc<Mutex<Vec<u8>>>,
    tag: u8,
}

impl FiberCoroutine for BudgetMsgWorker {
    fn resume(&mut self, ctx: &mut FiberCtx<'_>) -> FiberStep {
        // Simulate 2 reductions per message step (1_000 messages = 2_000-reduction budget turn).
        if let Some(w) = ctx.try_pop_message() {
            let v = w.as_small().unwrap();
            assert_eq!(v, self.received as i64);
            self.sum += v;
            self.received += 1;
            self.remaining -= 1;
            if self.remaining == 0 {
                self.yield_log.lock().unwrap().push(self.tag);
                return FiberStep::Done(RawWord::small(self.sum));
            }
            if self.received.is_multiple_of(1_000) {
                self.yield_log.lock().unwrap().push(self.tag);
                return FiberStep::Yield;
            }
            FiberStep::Yield
        } else {
            FiberStep::WaitRecv
        }
    }
}

#[test]
fn cr7_message_turns_yield_fairly_at_2000_reduction_budget_across_siblings() {
    let _serial = TEST_SERIAL.lock().unwrap();
    let scratch_dir =
        std::env::temp_dir().join(format!("dreamvm_micro_core_cr7_{}", std::process::id()));
    std::fs::create_dir_all(&scratch_dir).unwrap();

    let erl_src = r#"-module(cr7_budget).
-export([recv_sum/2, quick_sibling/1]).

recv_sum(0, Acc) ->
    Acc;
recv_sum(N, Acc) ->
    receive
        V -> recv_sum(N - 1, Acc + V)
    end.

quick_sibling(X) ->
    X * 10 + 7.
"#;
    let erl_path = scratch_dir.join("cr7_budget.erl");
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
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());

    let beam_bytes = std::fs::read(scratch_dir.join("cr7_budget.beam")).unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&beam_bytes, &atoms).unwrap());
    let cs = Arc::new(cs);

    // 1. Single-scheduler `SimCluster`: spawn heavy `.beam` actor consuming 2,050 messages
    //    under a `2,000`-reduction budget, plus a sibling `.beam` actor spawned right behind it.
    //    Fair budget yielding MUST let `sibling` finish BEFORE `heavy` completes!
    let mut sim = SimCluster::with_code_and_atoms(1, 0xCAFE_0007, cs, atoms);
    const N_MSGS: usize = 2_050;
    let heavy = sim.spawn_beam_mfa(
        "cr7_budget",
        "recv_sum",
        &[
            DetachedTerm::immediate(RawWord::small(N_MSGS as i64)),
            DetachedTerm::immediate(RawWord::small(0)),
        ],
    );
    let sibling = sim.spawn_beam_mfa(
        "cr7_budget",
        "quick_sibling",
        &[DetachedTerm::immediate(RawWord::small(42))],
    );
    for i in 0..N_MSGS {
        assert!(sim.send_external(heavy, DetachedTerm::immediate(RawWord::small(i as i64))));
    }

    // Drain spawn queue onto shard 0 run_queue, then run 1 turn with `2,000` reduction budget!
    sim.shards[0].step_one_turn(2_000);
    assert!(
        sim.completed_record(heavy).is_none(),
        "heavy 2,050-message actor MUST yield at the 2,000-reduction boundary without starving sibling"
    );
    assert!(
        sim.completed_record(sibling).is_none(),
        "sibling has not run yet (only 1 turn executed)"
    );

    // Next turn on shard 0 executes `sibling` (fairly scheduled ahead of heavy's re-queued turn)!
    sim.shards[0].step_one_turn(2_000);
    let sib_rec = sim
        .completed_record(sibling)
        .expect("sibling MUST complete on turn 2 before heavy finishes!");
    assert_eq!(sib_rec.normal_return.unwrap().as_atom(), None);
    match sim
        .completed_record(sibling)
        .unwrap()
        .normal_return
        .unwrap()
    {
        DetachedTerm::Immediate(w) => assert_eq!(w.as_small(), Some(427)),
        other => panic!("unexpected sibling return: {other:?}"),
    }

    // Finish remaining turns for `heavy` and verify exact arithmetic sum `0..2050`.
    sim.run_until_quiescent(2_000, 1_000);
    let heavy_rec = sim.completed_record(heavy).unwrap();
    let expected_sum = ((N_MSGS as i64) * ((N_MSGS as i64) - 1)) / 2;
    match heavy_rec.normal_return.unwrap() {
        DetachedTerm::Immediate(w) => assert_eq!(w.as_small(), Some(expected_sum)),
        other => panic!("unexpected heavy return: {other:?}"),
    }
    assert!(
        heavy_rec.total_reds > 2_000,
        "heavy actor consumed > 2,000 total reductions across multiple fair turns"
    );

    // 2. Sibling `RustFiber` actors yielding at budget checkpoints interleave fairly in `SimCluster`!
    let log = Arc::new(Mutex::new(Vec::new()));
    let f1 = sim.spawn_fiber(BudgetMsgWorker {
        remaining: 2_050,
        received: 0,
        sum: 0,
        yield_log: Arc::clone(&log),
        tag: b'A',
    });
    let f2 = sim.spawn_fiber(BudgetMsgWorker {
        remaining: 2_050,
        received: 0,
        sum: 0,
        yield_log: Arc::clone(&log),
        tag: b'B',
    });
    for i in 0..2_050i64 {
        assert!(sim.send_external(f1, DetachedTerm::immediate(RawWord::small(i))));
        assert!(sim.send_external(f2, DetachedTerm::immediate(RawWord::small(i))));
    }
    sim.run_until_quiescent(2_000, 20_000);
    match sim.completed_record(f1).unwrap().normal_return.unwrap() {
        DetachedTerm::Immediate(w) => assert_eq!(w.as_small(), Some(expected_sum)),
        other => panic!("unexpected fiber A return: {other:?}"),
    }
    match sim.completed_record(f2).unwrap().normal_return.unwrap() {
        DetachedTerm::Immediate(w) => assert_eq!(w.as_small(), Some(expected_sum)),
        other => panic!("unexpected fiber B return: {other:?}"),
    }
    let trace = log.lock().unwrap();
    assert_eq!(trace.len(), 6);
    assert!(
        trace.windows(2).any(|w| w[0] != w[1]),
        "sibling fibers must interleave"
    );

    let _ = std::fs::remove_dir_all(&scratch_dir);
}
