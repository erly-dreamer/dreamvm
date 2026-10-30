//! M5 integration tests for the additive `max_signal_queue_len` off-heap
//! (in-transit) signal-queue cap.
//!
//! # What these tests cover
//!
//! The DREAM-only hard cap on a process's typed signal queue
//! (`Process::signal_queue` -- the Exit / Down / Monitor / Link / Unlink
//! signals that have arrived but not yet been folded into the mailbox). It is
//! the sibling of the M3 `max_message_queue_len` mailbox cap, for the OUTER
//! (signal) queue instead of the INNER (message) queue.
//!
//! OTP places NO length bound on the in-transit signal queue (`sig_inq` is an
//! unbounded linked list; `erl_message.h`'s `ErtsSignalInQueue` carries no
//! length field, and `erl_proc_sig_queue.c` never rejects an enqueue), so there
//! is no differential oracle for the cap-ARMED behaviour -- it is an additive
//! DREAM correctness bound. The *additive* guarantee is proven by the cap-OFF
//! path: with the default (cap off) the exact same flood drains normally and
//! the process survives, exactly like C BEAM.
//!
//! These tests drive the real resident-store and scheduler signal path: a
//! real BEAM process is spawned, parked in a receive, then flooded through a scoped
//! process projection via `Process::push_signal` (the same process-local
//! funnel every signal-producing BIF uses) and run through
//! `Scheduler::run_one`. No mock.
//!
//! # Enforcement point
//!
//! The cap is checked at SLOT ENTRY, before the dispatcher drains the queue.
//! The dispatcher drains the whole signal queue every slot (at LoopRec and at
//! the reduction-yield boundary, `drain_signals` in dreamvm-interp), so the
//! peak in-transit backlog is observable only at slot entry -- the moment the
//! memory pressure is real. See `dreamvm-sched`'s `run_one` M5 block.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::{ProcessStatus, Signal, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, Pid as DreamPid};
use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// A distinct `Pid` from the nonode@nohost node, for use as a signal sender.
fn sender_pid(n: u32) -> dreamvm_term::Pid {
    let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
    dreamvm_term::Pid::external(erly_symbols::Pid::new(node, n, 0, 0))
}

fn make_scheduler() -> Scheduler {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    Scheduler::new(atom_table, bif_table).expect("qualified test VM clock")
}

/// Spawn a parked receive-any process and return its pid. After this call the
/// process status is `Waiting` (it ran one slot, found no message, parked).
fn spawn_parked(sched: &mut Scheduler) -> DreamPid {
    spawn_parked_with_opts(sched, SpawnOpts::default())
}

fn spawn_parked_with_opts(sched: &mut Scheduler, opts: SpawnOpts) -> DreamPid {
    let repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("signal_drain_sites"))
            .expect("parse real parked receiver");
    let module = dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
        .expect("lower real parked receiver");
    let func_idx = sched
        .atom_table()
        .intern("receive_any")
        .expect("entry atom");
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate parked receiver module");
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        opts,
    );
    let slot1 = sched.run_one();
    assert!(
        matches!(slot1, RunResult::Waiting(ref p) if p == &pid),
        "process must park on empty receive; got {slot1:?}"
    );
    pid
}

/// Push `count` benign `Signal::Link` signals into the target's signal queue.
/// `Link` is the simplest signal that is unconditionally retained until drained
/// (it always inserts into the links set; nothing discards it on subscription
/// state), so it cleanly grows the in-transit queue.
fn flood_link_signals(sched: &mut Scheduler, pid: &DreamPid, count: u32) {
    sched
        .test_with_resident_mut_preserving_membership(pid, |process| {
            for i in 0..count {
                process.push_signal(Signal::link(sender_pid(1000 + i)));
            }
        })
        .expect("target must be resident");
}

/// Assert the result is a 2-tuple `{Atom, Int}` and return `(atom_name, int)`.
fn expect_tagged_int(result: OwnedTerm) -> (String, i64) {
    let result = dreamvm_etf::owned_to_etf(result).expect("project exact exit reason");
    let Term::Tuple(elems) = &result else {
        panic!("expected reason tuple: {result:?}")
    };
    assert_eq!(elems.len(), 2);
    let Term::Atom(tag) = &elems[0] else {
        panic!("expected atom tag")
    };
    let n = match &elems[1] {
        Term::SmallInteger(n) => i64::from(*n),
        Term::Integer(n) => i64::from(*n),
        other => panic!("expected integer cap: {other:?}"),
    };
    (tag.as_str().to_owned(), n)
}

// ---------------------------------------------------------------------------
// Test 1: cap ARMED -> the flooded process is killed with a typed reason.
// ---------------------------------------------------------------------------

#[test]
fn signal_queue_cap_breach_kills_with_typed_reason() {
    let mut sched = make_scheduler();
    sched.set_max_signal_queue_len(10).unwrap();
    assert_eq!(sched.max_signal_queue_len(), 10, "cap wired through");

    let peer = spawn_parked(&mut sched);
    sched
        .test_with_resident_mut_preserving_membership(&peer, |process| {
            process.flags.trap_exit = true;
        })
        .expect("the real link observer remains resident");
    let pid = spawn_parked(&mut sched);

    // Flood 40 signals into a 10-armed queue and wake the target so it gets a
    // slot. The slot-entry M5 check sees the 40-deep backlog and kills.
    flood_link_signals(&mut sched, &pid, 39);
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.push_signal(Signal::link(peer.clone()));
        })
        .expect("the final Link source is a real parked receiver");
    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.inbox.signal_len())
            .unwrap(),
        40,
        "flood must have grown the in-transit signal queue to 40"
    );
    sched.wake_for_signal(pid.clone());

    let first = sched.run_one();
    let mut remaining = 64;
    let slot = match first {
        RunResult::Exited(ref p, _, _) if p == &pid => first,
        RunResult::Waiting(ref p) if p == &pid => {
            assert_eq!(
                sched.test_with_resident(&pid, |process| {
                    process.rare_opt().map_or(0, |rare| rare.links.len())
                }),
                Some(0),
                "overflow terminal nomination must not apply queued Link signals"
            );
            (0..64)
                .find_map(|_| {
                    remaining -= 1;
                    let result = sched.run_one();
                    matches!(&result, RunResult::Exited(p, _, _) if p == &pid).then_some(result)
                })
                .expect("the original overflow terminal must finish its bounded cleanup")
        }
        other => panic!("overflow must select or finish its original terminal: {other:?}"),
    };
    // Settle any original owner fanout or arrival work within the same
    // cleanup budget before observing the real source. An unpublished EXIT
    // cannot hide behind a still-retained terminal or ingress operation.
    let mut drained = false;
    while remaining > 0 {
        remaining -= 1;
        if matches!(sched.run_one(), RunResult::Drained) {
            drained = true;
            break;
        }
    }
    assert!(
        drained,
        "the original overflow cleanup must settle within its bound"
    );
    // Folding the real source's Link would publish EXIT during that cleanup.
    assert_eq!(
        sched.test_with_resident(&peer, |process| {
            (process.inbox.signal_len(), process.inbox.message_len())
        }),
        Some((0, 0)),
        "overflow must not fold the real source's Link before close"
    );
    match slot {
        RunResult::Exited(ref p, SchedulerExitReason::Abnormal(reason), _) if p == &pid => {
            let (tag, n) = expect_tagged_int(reason);
            assert_eq!(
                tag, "signal_queue_overflow",
                "the kill reason must name the signal-queue bound"
            );
            assert_eq!(n, 10, "the reason tuple carries the configured cap N");
        }
        other => panic!(
            "flooded process must be terminated with {{signal_queue_overflow, N}}; got {other:?}"
        ),
    }

    assert!(
        !sched.test_contains_resident(&pid),
        "the overflowed process must be removed from resident storage"
    );
}

// ---------------------------------------------------------------------------
// Test 2: cap OFF (the additive proof) -> the SAME flood drains; no kill.
// ---------------------------------------------------------------------------

#[test]
fn signal_queue_cap_off_is_byte_for_byte_c_beam() {
    let mut sched = make_scheduler();
    assert_eq!(sched.max_signal_queue_len(), 0, "cap defaults OFF");

    let pid = spawn_parked(&mut sched);

    // The same 40-signal flood. With the cap off the process drains every
    // signal at LoopRec and parks again -- it is NOT killed. This is exactly C
    // BEAM behaviour: an unbounded in-transit queue that the receiver drains.
    flood_link_signals(&mut sched, &pid, 40);
    sched.wake_for_signal(pid.clone());

    let slot = sched.run_one();
    assert!(
        matches!(slot, RunResult::Waiting(ref p) if p == &pid),
        "with the cap off the flooded process must drain and re-park, not die; got {slot:?}"
    );

    // The first selected signal boundary nominates owner Service. The next
    // scheduler entry folds that service before any BEAM receive resumes.
    let _ = sched.run_one();

    let (signal_len, links) = sched
        .test_with_resident(&pid, |process| {
            (
                process.inbox.signal_len(),
                process.rare_opt().map_or(0, |rare| rare.links.len()),
            )
        })
        .expect("process must still be alive with the cap off");
    assert_eq!(
        signal_len, 0,
        "every flooded signal must have drained (no drop, no kill)"
    );
    // The 40 Link signals all inserted into the links set -- proof the signals
    // were genuinely processed, not silently discarded.
    assert_eq!(
        links, 40,
        "all 40 Link signals must have been applied to the links set"
    );
}

// ---------------------------------------------------------------------------
// Test 3: cap ARMED but the queue kept under it -> semantics untouched.
// ---------------------------------------------------------------------------

#[test]
fn signal_queue_cap_below_threshold_drains_normally() {
    let mut sched = make_scheduler();
    sched.set_max_signal_queue_len(50).unwrap();

    let pid = spawn_parked(&mut sched);

    // 11 signals, well under the cap of 50: the process must drain them all and
    // survive, proving the cap is a backstop and does not perturb below-cap
    // delivery.
    flood_link_signals(&mut sched, &pid, 11);
    sched.wake_for_signal(pid.clone());

    let slot = sched.run_one();
    assert!(
        matches!(slot, RunResult::Waiting(ref p) if p == &pid),
        "an under-cap signal burst must drain and re-park; got {slot:?}"
    );

    // The first selected signal boundary nominates owner Service. The next
    // scheduler entry folds that service before any BEAM receive resumes.
    let _ = sched.run_one();

    let (signal_len, links) = sched
        .test_with_resident(&pid, |process| {
            (
                process.inbox.signal_len(),
                process.rare_opt().map_or(0, |rare| rare.links.len()),
            )
        })
        .expect("under-cap process must survive");
    assert_eq!(signal_len, 0, "under-cap signals must drain");
    assert_eq!(links, 11, "all 11 under-cap signals applied");
}

// ---------------------------------------------------------------------------
// Test 4: the two caps COMPOSE -- exactly at the cap boundary fires (>= N).
// ---------------------------------------------------------------------------

#[test]
fn signal_queue_cap_fires_exactly_at_boundary() {
    // The cap is an inclusive `>= N` bound (matching M3's mailbox cap). Arm at
    // N, flood EXACTLY N, and assert the kill fires -- the boundary case the
    // `>=` (not `>`) comparison pins.
    let mut sched = make_scheduler();
    sched.set_max_signal_queue_len(16).unwrap();

    let peer = spawn_parked(&mut sched);
    sched
        .test_with_resident_mut_preserving_membership(&peer, |process| {
            process.flags.trap_exit = true;
        })
        .expect("the real link observer remains resident");
    let pid = spawn_parked(&mut sched);
    flood_link_signals(&mut sched, &pid, 15);
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.push_signal(Signal::link(peer.clone()));
        })
        .expect("the final Link source is a real parked receiver");
    sched.wake_for_signal(pid.clone());

    let first = sched.run_one();
    let mut remaining = 64;
    let slot = match first {
        RunResult::Exited(ref p, _, _) if p == &pid => first,
        RunResult::Waiting(ref p) if p == &pid => {
            assert_eq!(
                sched.test_with_resident(&pid, |process| {
                    process.rare_opt().map_or(0, |rare| rare.links.len())
                }),
                Some(0),
                "overflow terminal nomination must not apply queued Link signals"
            );
            (0..64)
                .find_map(|_| {
                    remaining -= 1;
                    let result = sched.run_one();
                    matches!(&result, RunResult::Exited(p, _, _) if p == &pid).then_some(result)
                })
                .expect("the original overflow terminal must finish its bounded cleanup")
        }
        other => panic!("overflow must select or finish its original terminal: {other:?}"),
    };
    // Settle any original owner fanout or arrival work within the same
    // cleanup budget before observing the real source. An unpublished EXIT
    // cannot hide behind a still-retained terminal or ingress operation.
    let mut drained = false;
    while remaining > 0 {
        remaining -= 1;
        if matches!(sched.run_one(), RunResult::Drained) {
            drained = true;
            break;
        }
    }
    assert!(
        drained,
        "the original overflow cleanup must settle within its bound"
    );
    // Folding the real source's Link would publish EXIT during that cleanup.
    assert_eq!(
        sched.test_with_resident(&peer, |process| {
            (process.inbox.signal_len(), process.inbox.message_len())
        }),
        Some((0, 0)),
        "overflow must not fold the real source's Link before close"
    );
    match slot {
        RunResult::Exited(ref p, SchedulerExitReason::Abnormal(reason), _) if p == &pid => {
            let (tag, n) = expect_tagged_int(reason);
            assert_eq!(tag, "signal_queue_overflow");
            assert_eq!(n, 16, "cap N carried in the reason");
        }
        other => panic!("a queue length == cap must trip the bound; got {other:?}"),
    }
    assert!(
        !sched.test_contains_resident(&pid),
        "the overflowed process must be removed from resident storage"
    );
}

// ---------------------------------------------------------------------------
// Test 5: one-under-cap survives (the exclusive lower edge of the `>=` bound).
// ---------------------------------------------------------------------------

#[test]
fn signal_queue_cap_one_under_boundary_survives() {
    let mut sched = make_scheduler();
    sched.set_max_signal_queue_len(16).unwrap();

    let pid = spawn_parked(&mut sched);
    // 15 = cap - 1: must NOT trip; the process drains and survives.
    flood_link_signals(&mut sched, &pid, 15);
    sched.wake_for_signal(pid.clone());

    let slot = sched.run_one();
    assert!(
        matches!(slot, RunResult::Waiting(ref p) if p == &pid),
        "a queue length of cap-1 must survive; got {slot:?}"
    );
    assert!(
        sched.test_contains_resident(&pid),
        "the under-boundary process must remain alive"
    );
    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Waiting,
        "the survivor must have drained and re-parked"
    );
}

#[test]
fn sibling_policy_updates_and_local_signal_limit_apply_at_slot_entry() {
    let mut sched = make_scheduler();
    let sibling = sched.new_sibling(dreamvm_sched::SchedulerId(2));
    sibling.set_max_signal_queue_len(5).unwrap();
    let relaxed = spawn_parked(&mut sched);
    sibling.set_max_signal_queue_len(0).unwrap();
    flood_link_signals(&mut sched, &relaxed, 1);
    sched.wake_for_signal(relaxed.clone());
    assert!(matches!(sched.run_one(), RunResult::Waiting(ref pid) if pid == &relaxed));
    assert!(sched.is_alive(&relaxed));

    let mut sched = make_scheduler();
    let sibling = sched.new_sibling(dreamvm_sched::SchedulerId(2));
    let tightened = spawn_parked(&mut sched);
    sibling.set_max_signal_queue_len(1).unwrap();
    flood_link_signals(&mut sched, &tightened, 1);
    sched.wake_for_signal(tightened.clone());
    for _ in 0..64 {
        let _ = sched.run_one();
        if !sched.is_alive(&tightened) {
            break;
        }
    }
    assert!(
        !sched.is_alive(&tightened),
        "sibling tightening applies at the next slot"
    );

    let mut sched = make_scheduler();
    let sibling = sched.new_sibling(dreamvm_sched::SchedulerId(2));
    sibling.set_max_signal_queue_len(5).unwrap();
    let local = spawn_parked_with_opts(
        &mut sched,
        SpawnOpts {
            pending_work_limits: dreamvm_process::PendingWorkLimits::new()
                .with_pending_signals(dreamvm_process::PendingWorkLimit::new(1).unwrap()),
            ..SpawnOpts::default()
        },
    );
    sibling.set_max_signal_queue_len(0).unwrap();
    flood_link_signals(&mut sched, &local, 1);
    sched.wake_for_signal(local.clone());
    for _ in 0..64 {
        let _ = sched.run_one();
        if !sched.is_alive(&local) {
            break;
        }
    }
    assert!(
        !sched.is_alive(&local),
        "local limit survives relaxed VM defaults"
    );
}
