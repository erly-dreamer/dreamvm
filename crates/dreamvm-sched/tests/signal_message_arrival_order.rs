//! Arrival order between a linked EXIT and a later ordinary message.
//!
//! Both arrive while the real BEAM receiver is Runnable and has never run.
//! Its sibling scheduler completes the linked worker's terminal publication
//! before the later message is admitted. The receive must fold the EXIT at
//! its original arrival slot, ahead of the later message, matching OTP's
//! `erl_proc_sig_queue.c::convert_to_msg` in-place replacement.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use erly_etf::Term;

/// Lower the committed BEAM receiver without running it before signal arrival.
fn receive_return_module(atom_table: &AtomTable) -> (DreamModule, dreamvm_term::AtomIndex) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "selected_send_destinations",
    ))
    .expect("parse real receiver");
    let module = lower(&repr, &BifTable::new()).expect("lower real receiver");
    (
        module,
        atom_table.intern("receive_one").expect("receiver entry"),
    )
}

// ---------------------------------------------------------------------------
// Non-parked target: deferred link-EXIT must be seen BEFORE a later message.
// ---------------------------------------------------------------------------
#[test]
fn nonparked_link_exit_before_later_message() {
    let primary = make_scheduler();
    let placements = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let resolver = std::sync::Arc::clone(&placements);
    let domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        2,
        std::sync::Arc::new(move |pid| {
            let key = pid.local_parts(&domain).expect("same VM placement");
            *resolver
                .lock()
                .expect("placement lock")
                .get(&key)
                .unwrap_or(&0)
        }),
    );
    let mut schedulers = set.into_schedulers();
    let mut receiver = schedulers.pop().expect("receiver home");
    let mut sched = schedulers.pop().expect("worker home");
    let (t_module, run_idx) = receive_return_module(receiver.atom_table());
    let (w_module, _) = receive_return_module(sched.atom_table());
    let worker_run_idx = sched
        .atom_table()
        .intern("link_and_wait")
        .expect("worker entry");

    // T: the trapping target. Spawned FIRST so it is the run-queue head, but
    // NOT run yet, it must be non-parked (Runnable) when W dies.
    let t_module = receiver
        .activate_portable_module(std::sync::Arc::new(t_module))
        .expect("activate trapping target module");
    let t = receiver.spawn_activated_module(
        t_module,
        EntryPoint {
            function: run_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // W: the linked process that will die.
    let w_module = sched
        .activate_portable_module(std::sync::Arc::new(w_module))
        .expect("activate linked worker module");
    let worker_entry = sched
        .prepare_selected_direct_entry(worker_run_idx, &[Term::Pid(t.to_erly())])
        .expect("prepare exact receiver PID for real link call");
    let w = sched.spawn_activated_module(w_module, worker_entry, SpawnOpts::default());

    placements
        .lock()
        .expect("placement lock")
        .insert(t.local_parts(receiver.vm_identity_domain()).unwrap(), 1);
    placements
        .lock()
        .expect("placement lock")
        .insert(w.local_parts(sched.vm_identity_domain()).unwrap(), 0);
    // T traps exits, is linked to W, and is explicitly Runnable (non-parked).
    receiver
        .test_with_resident_mut_preserving_membership(&t, |process| {
            process.flags.trap_exit = true;
        })
        .expect("T is resident");
    // The worker executes the real link BIF and parks on its own home.
    // The receiver remains unexecuted while its incoming link is pending.
    for _ in 0..64 {
        if sched
            .test_with_resident(&w, |process| {
                process.status == dreamvm_process::ProcessStatus::Waiting
                    && process
                        .rare_opt()
                        .is_some_and(|rare| rare.links.iter().any(|peer| *peer == t))
            })
            .unwrap_or(false)
        {
            break;
        }
        let _ = sched.run_one();
    }
    assert!(
        sched
            .test_with_resident(&w, |process| {
                process.status == dreamvm_process::ProcessStatus::Waiting
                    && process
                        .rare_opt()
                        .is_some_and(|rare| rare.links.iter().any(|peer| *peer == t))
            })
            .unwrap_or(false),
        "the real worker link is installed and the worker is parked before termination"
    );

    // Drive the worker's terminal transaction while the receiver stays Runnable.
    // This canonical scalar abnormal terminal needs no fabricated resident root.
    sched.terminate_process(&w, ExitReason::SystemLimit);

    for _ in 0..64 {
        if !sched.test_contains_resident(&w) {
            break;
        }
        let _ = sched.run_one();
    }
    assert!(
        !sched.test_contains_resident(&w),
        "worker terminal completes before late publication"
    );
    assert_eq!(
        receiver.test_with_resident(&t, |p| p.status.clone()),
        Some(dreamvm_process::ProcessStatus::Runnable)
    );
    // Sibling publication first reaches the scheduler ingress lane. Admit it
    // through the production owner intake without executing the receiver.
    assert!(
        !receiver.cross_sched_inbox_is_empty(),
        "linked terminal publication reaches the receiver's ingress lane"
    );
    for _ in 0..64 {
        if receiver.cross_sched_inbox_is_empty() {
            break;
        }
        assert!(receiver.test_drain_scheduler_inbox());
    }
    assert!(
        receiver.cross_sched_inbox_is_empty(),
        "all earlier sibling notices are admitted before late publication"
    );
    assert_eq!(
        receiver.test_with_resident(&t, |p| p.status.clone()),
        Some(dreamvm_process::ProcessStatus::Runnable)
    );
    assert!(
        receiver
            .test_with_resident(&t, |p| p.has_staged_arrival())
            .unwrap(),
        "the receiver claims earlier accepted ingress before the late message"
    );

    // Step 2: publish the later atom through the selected owned ingress.
    let receiver_entry = receiver
        .atom_table()
        .intern("receive_one")
        .expect("entry atom");
    let mut message_cohort = receiver
        .prepare_selected_direct_entry(
            receiver_entry,
            &[Term::Atom("late_msg".parse().expect("late atom"))],
        )
        .expect("prepare exact owned message cohort");
    let late = message_cohort.args.pop().expect("one owned message");
    assert!(receiver.test_deliver_owned_message(&t, late));

    // Step 3 (T runs): the drain folds the EXIT into the message queue at its
    // arrival slot (ahead of M), then matches the head. The first message T
    // consumes is the Exited return value.
    let first = run_until_exit(&mut receiver, &t);

    // OTP: the link-EXIT arrived first, so the first message is
    // `{'EXIT', W, system_limit}`, and DREAM now matches (it returned `late_msg`
    // before the fix).
    assert_eq!(
        first,
        Term::Tuple(vec![
            Term::Atom("EXIT".parse().expect("EXIT atom")),
            Term::Pid(w.to_erly()),
            Term::Atom("system_limit".parse().expect("reason atom")),
        ]),
        "the earlier linked exit must precede late_msg",
    );
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_scheduler() -> Scheduler {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    Scheduler::new(atom_table, bif_table).expect("qualified test VM clock")
}

/// Run slots until `pid` exits; return its `X[0]` return value.
fn run_until_exit(sched: &mut Scheduler, pid: &dreamvm_term::Pid) -> Term {
    for _ in 0..64 {
        match sched.run_one() {
            RunResult::Exited(p, _, value) if &p == pid => {
                return dreamvm_etf::owned_to_etf(value).expect("project first received message");
            }
            RunResult::Drained => panic!("scheduler drained before {pid:?} exited"),
            _ => {}
        }
    }
    panic!("{pid:?} did not exit within the slot budget");
}
