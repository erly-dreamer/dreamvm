#![cfg(not(feature = "term-heap-kernel-migration"))]

//! Raw scheduler control follows the exact owner of a pending BEAM child.

use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_node_substrate::SubstrateQuery;
use dreamvm_process::{ProcessStatus, SpawnIntent, SpawnOpts};
use dreamvm_resources::cross_sched::{IntrospectItems, IntrospectReply};
use dreamvm_sched::{CrossSchedSignal, Scheduler, SchedulerSet, home_index};
use dreamvm_term::{OffHeapTerm, Pid, Term};

fn pending_child_with_base_home(
    owner: &mut Scheduler,
    wanted_home: usize,
    scheduler_count: usize,
) -> Pid {
    let module = owner.atom_table().intern("erlang").expect("intern erlang");
    let function = owner.atom_table().intern("node").expect("intern node");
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
fn pending_non_base_introspection_forwards_to_exact_owner_before_static_placement() {
    const OWNER_HOME: usize = 0;
    const PURE_HOME: usize = 1;
    const SCHEDULER_COUNT: usize = 2;

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let mut schedulers = SchedulerSet::build(primary, SCHEDULER_COUNT).into_schedulers();
    let mut owner = schedulers.remove(OWNER_HOME);
    let mut pure_home = schedulers.remove(0);

    // Keep the reply recipient at home 0 so a false reply produced by home 1
    // is observable after one owner slot.
    let requester = pending_child_with_base_home(&mut owner, OWNER_HOME, SCHEDULER_COUNT);
    let target = pending_child_with_base_home(&mut owner, PURE_HOME, SCHEDULER_COUNT);
    assert!(owner.test_contains_resident(&target));
    assert!(!pure_home.test_contains_resident(&target));
    assert_eq!(
        owner.migration_override().get(&target),
        None,
        "the slot-tail static placement publication has not happened yet"
    );

    let request_ref = owner
        .vm_identity_domain()
        .mint_ref([73_001, 0, 0])
        .expect("valid introspection request ref");
    let reply_slot: Arc<Mutex<Option<OffHeapTerm>>> = Arc::new(Mutex::new(None));
    owner
        .test_with_resident_mut_preserving_membership(&requester, |process| {
            process
                .rare_mut()
                .introspect_reply_waiters
                .insert(request_ref.clone(), Arc::clone(&reply_slot));
        })
        .expect("requester remains pending on its owner");

    // Exercise the callback-backed ResidentOwner predicate independently of
    // the outer Scheduler forwarding guard. The target is physically resident
    // on owner 0 while its base placement is 1. A reply emitted on scheduler 1
    // must follow the exact PendingSpawn route and must not fill the local
    // fallback cell there.
    let routed_ref = owner
        .vm_identity_domain()
        .mint_ref([73_002, 0, 0])
        .expect("valid callback-backed reply ref");
    let routed_slot: Arc<Mutex<Option<OffHeapTerm>>> = Arc::new(Mutex::new(None));
    owner
        .test_with_resident_mut_preserving_membership(&target, |process| {
            process
                .rare_mut()
                .introspect_reply_waiters
                .insert(routed_ref.clone(), Arc::clone(&routed_slot));
        })
        .expect("target remains pending on its exact owner");
    let fallback = IntrospectReply::new();
    let fallback_observation = fallback.clone();
    let routed_value = Term::int(73_002);
    let reply_target = target.clone();
    let reply_ref = routed_ref.clone();
    let reply_value = OffHeapTerm::detach(&routed_value);

    let (alive_tx, alive_rx) = std::sync::mpsc::channel();
    let (summary_tx, summary_rx) = std::sync::mpsc::channel();
    let query_sender = pure_home.substrate_query_sender();

    let signal = CrossSchedSignal::IntrospectRequest {
        target: target.clone(),
        requester,
        req_ref: request_ref,
        items: IntrospectItems::CurrentFunction,
    };
    let worker = std::thread::spawn(move || {
        pure_home.test_with_resident_ops(|residents| {
            let reply_value = reply_value.into_term();
            residents.route_or_deliver_introspect_reply(
                &reply_target,
                &reply_ref,
                reply_value,
                &fallback,
            );
        });
        query_sender
            .send(SubstrateQuery::IsProcessAlive {
                pid: target.clone(),
                reply: alive_tx,
            })
            .expect("pure-home query lane remains open");
        query_sender
            .send(SubstrateQuery::ProcessSummary {
                pid: target.clone(),
                reply: summary_tx.into(),
            })
            .expect("pure-home query lane remains open");
        pure_home.cross_sched_inbox_sender().send(signal);
        let _ = pure_home.run_one();
        let absent = !pure_home.test_contains_resident(&target);
        drop(pure_home);
        (absent, target)
    });
    let (pure_home_absent, target) = worker.join().expect("pure-home scheduler joins");
    assert!(pure_home_absent);
    assert!(
        fallback_observation.take().is_none(),
        "a callback-backed sibling reply must not use its local fallback cell"
    );
    assert_eq!(
        owner.migration_override().get(&target),
        None,
        "forwarding the request cannot publish placement"
    );

    // The owner receives the forwarded request while the target is still
    // Created/PendingSpawn. It parks the request, then activates the child at
    // the slot tail. A wrong-home application would instead have answered
    // `undefined` against home 1's absent local record and filled this slot.
    let _ = owner.run_one();
    assert_eq!(
        routed_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .map(OffHeapTerm::into_term),
        Some(routed_value),
        "the callback-backed reply must reach the exact PendingSpawn owner"
    );
    assert!(
        reply_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none(),
        "the pure-home sibling must not emit a false dead-target reply"
    );
    assert!(
        alive_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("the exact owner answers the liveness query"),
        "a live PendingSpawn child must not look dead on its pure-home sibling"
    );
    let summary = summary_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("the exact owner answers the summary query")
        .expect("the live PendingSpawn child has an owner-side summary");
    assert_eq!(summary.pid, target.to_erly());
    assert!(pure_home_absent);
    let (status, pending_introspect) = owner
        .test_with_resident(&target, |process| {
            (
                process.status.clone(),
                !process.pending_introspect_is_empty(),
            )
        })
        .expect("the target remains on its admitting owner");
    assert_eq!(status, ProcessStatus::Runnable);
    assert!(
        pending_introspect,
        "the exact owner retains introspection until the new task can serve it"
    );
    assert_eq!(owner.migration_override().get(&target), Some(OWNER_HOME));
}
