//! Multi-scheduler real-thread stress test (multi-scheduler R6).
//!
//! The highest-risk seam of the R6 cardinality flip is cross-thread signal
//! delivery: a process on scheduler A sends to a pid owned by scheduler B, the
//! send routes onto B's cross-scheduler inbox, and B drains + delivers it under
//! its own Store-backed resident callback across a real OS-thread boundary. This test
//! exercises that path with `N` real threads driving `N` real `Scheduler`s
//! built by [`SchedulerSet`], asserting the BEAM-compat invariants the design
//! names (multi-scheduler-runtime.md "Acceptance"):
//!
//! - **No loss.** Every routed message reaches its target's mailbox.
//! - **No duplication.** No message is delivered twice.
//! - **Per-sender FIFO.** Messages from one sender to one receiver arrive in
//!   send order (the inbox `Channel` is FIFO per sender).
//! - **No deadlock.** All threads make progress and join.
//!
//! It complements the loom harnesses in `dreamvm-resources` (which model the
//! transport's interleavings exhaustively but cannot build `dreamvm-sched` --
//! the crate transitively depends on `tokio::net`, `#![cfg(not(loom))]`). This
//! is the integration proof: real `Scheduler`s, real threads, the actual
//! `SchedulerSet` wiring (outbox install + `home_index` routing + the
//! per-scheduler inbox drain inside `run_one`).
//!
//! # Why this drives the transport directly rather than bytecode
//!
//! The cross-thread *delivery mechanism* is independent of what bytecode a
//! process runs: the inbox carries a `CrossSchedSignal::Send`, the drain applies
//! callback-backed resident delivery and queues a wakeup. We seed parked
//! receiver processes (a real `recv`-loop fixture so they are genuine Store
//! residents with mailboxes) and
//! route sends to them across schedulers; the assertion is on mailbox contents
//! after each owning scheduler drains. This isolates the R6 seam (cross-thread
//! routing + drain) from interpreter semantics, which the existing single-
//! scheduler `.beam` suite already covers.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage,
};
use dreamvm_process::ExitReason;
use dreamvm_sched::{CrossSchedSignal, EntryPoint, RunResult, Scheduler, SchedulerSet, SpawnOpts};
use dreamvm_term::{Pid as DreamPid, Term};

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}

/// A module whose single 0-arity function blocks forever in `receive` -- a
/// genuine parked receiver with a real mailbox. We never need it to *run* the
/// receive clause; we only need a live resident that cross-scheduler `Send`
/// signals deliver into. The `Wait` opcode parks the process.
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    use dreamvm_ir::Register;

    let module_atom: erly_symbols::Atom =
        format!("recv_loop_{suffix}").parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "loop".parse().expect("function atom");
    let atom_image =
        PortableModuleAtomImage::deduplicated([module_atom.clone(), function_atom.clone()])
            .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let func_name = atoms.intern("loop").expect("intern function name");
    // A receive that never removes a message: LoopRec with no match path that
    // returns -> Wait -> back to LoopRec. The process parks Waiting on first
    // entry (empty mailbox) and stays a live resident with a mailbox that
    // cross-scheduler `Send` signals accumulate into. We never assert it runs
    // the receive clause; the test reads the mailbox directly.
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        // If a message ever matched we would remove + loop; for this fixture we
        // just loop back to Wait without removing (the receiver never consumes).
        Instruction::Wait { start: Label(2) },
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }
    let module = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

/// Spawn `count` receiver processes on `sched` and drive each until it parks
/// (status Waiting). Returns the spawned pids.
fn spawn_parked_receivers(sched: &mut Scheduler, suffix: &str, count: usize) -> Vec<DreamPid> {
    let mut pids = Vec::with_capacity(count);
    for i in 0..count {
        let (module, func) = recv_loop_module(sched.atom_table(), &format!("{suffix}_{i}"));
        let module = sched
            .activate_portable_module(std::sync::Arc::new(module))
            .expect("activate stress receiver module");
        let pid = sched.spawn_activated_module(
            module,
            EntryPoint {
                function: func,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        pids.push(pid);
    }
    // Drive until the run queue drains (every receiver has parked in Wait).
    for _ in 0..(count * 8 + 16) {
        if let RunResult::Drained = sched.run_one() {
            break;
        }
    }
    pids
}

/// N real threads, each driving one scheduler, routing cross-scheduler sends.
///
/// Topology: `N` schedulers, each owning `RECEIVERS_PER_SCHED` parked receivers.
/// Every scheduler sends `MSGS_PER_PAIR` messages to *every* receiver owned by a
/// *different* scheduler. After all sends are routed and every scheduler has
/// drained its inbox, each receiver's mailbox must hold exactly
/// `(N - 1) * MSGS_PER_PAIR` messages (one batch from each sibling), with no
/// loss and no duplication, and the per-sender batches must be FIFO-ordered.
#[test]
fn n_schedulers_cross_thread_delivery_loses_nothing_and_duplicates_nothing() {
    const N: usize = 4;
    const RECEIVERS_PER_SCHED: usize = 6;
    const MSGS_PER_PAIR: usize = 50;

    // A placement directory mapping each receiver pid to the 0-based index of the
    // scheduler that actually owns it. The shared `Arc<PidGenerator>` mints pids
    // sequentially across all N tables, so a process spawned on scheduler k does
    // NOT have `id % N == k` in general; the home resolver must reflect *actual*
    // placement, not the arithmetic default. We seed this map as we spawn and
    // install a resolver that reads it -- the same explicit-resolver shape the R2
    // unit test used, here driven across real threads. (The production `id % N`
    // resolver pairs with home-by-pid-id placement, the documented follow-on;
    // this test isolates the cross-thread transport, which is the new R6 code.)
    let placement: Arc<std::sync::Mutex<std::collections::HashMap<LocalPidKey, usize>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));

    // Build the N-scheduler set over one shared Arc<Environment>, with the
    // placement-directory resolver. The closure reads the map at route time, so
    // it is correct as long as the map is populated before any send is routed
    // (it is: we seed receivers fully before spawning the producer threads).
    let placement_for_resolver = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let identity_domain = primary.vm_identity_domain().clone();
    // Fixed admission placement isolates the cross-scheduler transport: a
    // receiver spawned on scheduler k stays there, so a sibling's send always
    // takes the cross-scheduler arm.
    let set = SchedulerSet::build_with_home_of(
        primary,
        N,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            *placement_for_resolver
                .lock()
                .expect("placement map poisoned")
                .get(&local_pid_key(pid, &identity_domain))
                // A pid not in the map is self-owned by definition (it is one of
                // the never-routed-to placeholder/AC pids); home it on 0 so it
                // never takes the cross-sched arm in this test.
                .unwrap_or(&0)
        }),
    );
    assert_eq!(set.len(), N);

    // Move every unclaimed scheduler first. Each owner then admits and parks
    // its own receivers, publishes their exact placement, and waits until all
    // siblings have done the same before any producer starts routing.
    let schedulers = set.into_schedulers();
    let receivers_by_sched = Arc::new(std::sync::Mutex::new(vec![Vec::new(); N]));
    let receivers_ready = Arc::new(std::sync::Barrier::new(N));

    // Barrier-free producer/consumer: each thread runs a loop that (a) routes
    // its remaining sends to sibling-owned receivers and (b) drains its own
    // inbox via run_one, until ALL N threads have finished producing AND this
    // thread's inbox has been empty for a stable streak. The done-COUNTER (not a
    // single flag) is the fix for the termination race: a consumer must not stop
    // draining until every producer has finished routing to it, so it waits for
    // `producers_done == N`, not "some thread finished."
    let producers_done = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::with_capacity(N);
    for (home, mut sched) in schedulers.into_iter().enumerate() {
        let placement = Arc::clone(&placement);
        let receivers_by_sched = Arc::clone(&receivers_by_sched);
        let receivers_ready = Arc::clone(&receivers_ready);
        let producers_done = Arc::clone(&producers_done);
        let handle = std::thread::Builder::new()
            .name(format!("stress-sched-{home}"))
            .spawn(move || {
                let resident_baseline = sched.test_resident_count();
                let local_receivers =
                    spawn_parked_receivers(&mut sched, &format!("s{home}"), RECEIVERS_PER_SCHED);
                {
                    let mut map = placement.lock().expect("placement map poisoned");
                    for pid in &local_receivers {
                        map.insert(local_pid_key(pid, sched.vm_identity_domain()), home);
                    }
                }
                receivers_by_sched.lock().expect("receiver map poisoned")[home] =
                    local_receivers.clone();
                receivers_ready.wait();
                let targets: Vec<(usize, DreamPid)> = receivers_by_sched
                    .lock()
                    .expect("receiver map poisoned")
                    .iter()
                    .enumerate()
                    .flat_map(|(owner, pids)| pids.iter().map(move |pid| (owner, pid.clone())))
                    .collect();

                // Producer: route MSGS_PER_PAIR sends to every receiver NOT owned
                // by this scheduler. The message payload encodes (home, seq) so
                // the consumer can verify per-sender FIFO. We route via the
                // scheduler's exact cross-scheduler route (the bif_send sibling arm).
                for (target_home, target) in &targets {
                    if *target_home == home {
                        continue; // skip self-owned receivers
                    }
                    for seq in 0..MSGS_PER_PAIR {
                        // payload = home * 1_000_000 + seq, decodable by the
                        // consumer for FIFO + provenance checks.
                        let payload = (home as i64) * 1_000_000 + seq as i64;
                        let routed = sched.test_try_route_cross_sched(CrossSchedSignal::Send {
                            target: target.clone(),
                            msg: dreamvm_term::OffHeapTerm::detach(&Term::from(payload)),
                            token: dreamvm_sched::StagedToken::Preserve,
                            priority: false,
                        });
                        assert!(routed, "a sibling-owned send must route through the inbox");
                    }
                    // Interleave drains so our own inbox does not grow unbounded
                    // while we produce (other threads are routing to us).
                    let _ = sched.run_one();
                }

                // Signal we are done producing (increment the shared counter).
                producers_done.fetch_add(1, Ordering::AcqRel);

                // Consumer settle: keep draining our inbox until ALL producers
                // are done AND a stable run of empty inbox checks confirms
                // everything routed to us has been drained.
                let mut empty_streak = 0;
                loop {
                    let before = inbox_backlog(&sched);
                    let _ = sched.run_one();
                    let after = inbox_backlog(&sched);
                    if before == 0 && after == 0 {
                        empty_streak += 1;
                    } else {
                        empty_streak = 0;
                    }
                    if producers_done.load(Ordering::Acquire) == N && empty_streak >= 64 {
                        break;
                    }
                }
                // Snapshot owned mailbox values, then destroy the claimed
                // scheduler on the same thread that drove it.
                let snapshots = local_receivers
                    .iter()
                    .map(|pid| {
                        let messages = sched
                            .test_with_resident(pid, |process| process.inbox.peek_all())
                            .expect("receiver still lives on its scheduler");
                        let payloads = messages
                            .into_iter()
                            .map(|message| match message.view() {
                                dreamvm_term::ReprView::Int(value) => value,
                                other => {
                                    panic!("mailbox payload must be an integer, got {other:?}")
                                }
                            })
                            .collect();
                        (pid.clone(), payloads)
                    })
                    .collect::<Vec<_>>();
                for pid in &local_receivers {
                    sched.terminate_process(pid, ExitReason::Kill);
                    assert!(!sched.test_contains_resident(pid));
                    assert_eq!(sched.migration_override().get(pid), None);
                }
                assert_eq!(sched.test_resident_count(), resident_baseline);
                {
                    let mut map = placement.lock().expect("placement map poisoned");
                    for pid in &local_receivers {
                        assert_eq!(
                            map.remove(&local_pid_key(pid, sched.vm_identity_domain())),
                            Some(home),
                            "the test resolver retires each exact local row"
                        );
                    }
                }
                drop(sched);
                snapshots
            })
            .expect("spawn stress scheduler thread");
        handles.push(handle);
    }

    // Join all threads -- this is the no-deadlock assertion (a hung thread never
    // joins and the test times out).
    let snapshots_by_sched: Vec<Vec<(DreamPid, Vec<i64>)>> = handles
        .into_iter()
        .map(|h| h.join().expect("stress scheduler thread panicked"))
        .collect();

    // Verify: every receiver's mailbox holds exactly (N-1)*MSGS_PER_PAIR
    // messages, with no loss and no duplication, and each sibling sender's batch
    // is FIFO-ordered within the mailbox. Fixed residency keeps each receiver on
    // the scheduler that spawned it.
    let expected_per_receiver = (N - 1) * MSGS_PER_PAIR;
    let mut total_delivered = 0usize;
    for (k, snapshots) in snapshots_by_sched.iter().enumerate() {
        for (pid, msgs) in snapshots {
            assert_eq!(
                msgs.len(),
                expected_per_receiver,
                "receiver {pid:?} on scheduler {k} must hold exactly \
                 {expected_per_receiver} messages (no loss / no dup); got {}",
                msgs.len()
            );
            total_delivered += msgs.len();

            // Per-sender FIFO: group payloads by sender home (payload / 1_000_000)
            // and assert each group's sequence numbers are strictly increasing in
            // arrival order, the BEAM message-order invariant under concurrency.
            let mut last_seq_by_sender: std::collections::HashMap<i64, i64> =
                std::collections::HashMap::new();
            for payload in msgs {
                let sender = payload / 1_000_000;
                let seq = payload % 1_000_000;
                if let Some(prev) = last_seq_by_sender.insert(sender, seq) {
                    assert!(
                        seq > prev,
                        "per-sender FIFO violated: sender {sender} delivered seq \
                         {seq} after {prev} to {pid:?}"
                    );
                }
            }
        }
    }

    let expected_total = N * RECEIVERS_PER_SCHED * expected_per_receiver;
    assert_eq!(
        total_delivered, expected_total,
        "total delivered messages must equal total routed (no loss/dup across \
         {N} threads): expected {expected_total}, got {total_delivered}"
    );
    assert!(
        placement.lock().expect("placement map poisoned").is_empty(),
        "every detached fixture placement row retires with its resident"
    );
}

/// Backlog probe: how many signals are queued in this scheduler's cross-sched
/// inbox right now. Used only by the settle loop to detect quiescence; reads the
/// public inbox-empty accessor.
fn inbox_backlog(sched: &Scheduler) -> usize {
    if sched.cross_sched_inbox_is_empty() {
        0
    } else {
        1
    }
}
