#![cfg(feature = "beam")]

//! Queries follow the exact owner of a pending BEAM child before placement.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_node_substrate::SubstrateQuery;
use dreamvm_process::{SpawnIntent, SpawnOpts};
use dreamvm_sched::{Scheduler, SchedulerSet, home_index};
use dreamvm_term::Pid;
use std::sync::Arc;

fn pending_child_with_base_home(
    owner: &mut Scheduler,
    wanted_home: usize,
    scheduler_count: usize,
) -> Pid {
    let module = owner
        .atom_table()
        .intern("trace_events")
        .expect("intern trace_events");
    let function = owner
        .atom_table()
        .intern("ip_tracer_owner")
        .expect("intern receiver");
    let domain = owner.vm_identity_domain().clone();

    for _ in 0..=scheduler_count {
        let pid = owner
            .test_admit_pending_beam(
                SpawnOpts::default(),
                SpawnIntent::Mfa {
                    module: module.clone(),
                    function: function.clone(),
                    args: Vec::new(),
                },
            )
            .expect("pending BEAM child admission");
        if home_index(&pid, &domain, scheduler_count) == Some(wanted_home) {
            return pid;
        }
    }

    panic!("PID allocation must visit every base home");
}

#[test]
fn pending_non_base_queries_follow_exact_owner_before_static_placement() {
    const SCHEDULER_COUNT: usize = 2;
    let bif_table = BifTable::new();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("trace_events"))
        .expect("real receiver fixture");
    let module = dreamvm_ir::lower(&repr, &bif_table).expect("lower receiver fixture");
    let mut primary =
        Scheduler::new(AtomTable::default(), bif_table).expect("qualified test VM clock");
    primary
        .activate_portable_module(Arc::new(module))
        .expect("activate receiver fixture");
    let mut schedulers = SchedulerSet::build(primary, SCHEDULER_COUNT).into_schedulers();
    let mut owner = schedulers.remove(0);
    let mut pure_home = schedulers.remove(0);
    let target = pending_child_with_base_home(&mut owner, 1, SCHEDULER_COUNT);
    assert!(owner.test_contains_resident(&target));
    assert!(!pure_home.test_contains_resident(&target));
    assert_eq!(owner.migration_override().get(&target), None);

    let (alive_tx, alive_rx) = std::sync::mpsc::channel();
    let (summary_tx, summary_rx) = std::sync::mpsc::channel();
    let sender = pure_home.substrate_query_sender();
    let query_target = target.clone();
    let (queued_tx, queued_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        sender
            .send(SubstrateQuery::IsProcessAlive {
                pid: query_target.clone(),
                reply: alive_tx,
            })
            .expect("pure-home query lane remains open");
        sender
            .send(SubstrateQuery::ProcessSummary {
                pid: query_target.clone(),
                reply: summary_tx.into(),
            })
            .expect("pure-home query lane remains open");
        queued_tx.send(()).expect("query coordination remains live");
        let _ = pure_home.run_one();
        assert!(!pure_home.test_contains_resident(&query_target));
        done_tx
            .send(())
            .expect("completion coordination remains live");
    });
    queued_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("sibling queued its exact-owner queries");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut forwarding_done = false;
    let mut alive = None;
    let mut summary = None;
    loop {
        let _ = owner.run_one();
        forwarding_done |= done_rx.try_recv().is_ok();
        if alive.is_none() {
            alive = alive_rx.try_recv().ok();
        }
        if summary.is_none() {
            summary = summary_rx.try_recv().ok();
        }
        // Completing the sibling turn only forwards the queries. Keep the
        // actual owner running until both original reply channels settle.
        if forwarding_done && alive.is_some() && summary.is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sibling query service did not complete while its owner was driven"
        );
        std::thread::yield_now();
    }
    worker.join().expect("pure-home scheduler joins");
    assert!(alive.expect("the exact owner answers liveness"));
    let summary = summary
        .expect("the exact owner answers summary")
        .expect("the live pending child has an owner-side summary");
    assert_eq!(summary.pid, target.to_erly());
    owner.terminate_process(&target, dreamvm_process::ExitReason::Kill);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while owner.test_contains_resident(&target) {
        let _ = owner.run_one();
        assert!(
            std::time::Instant::now() < deadline,
            "the exact owner did not finish the selected target exit"
        );
    }
    assert!(!owner.test_contains_resident(&target));
    assert_eq!(
        owner.migration_override().get(&target),
        None,
        "exit retires temporary placement"
    );
}
