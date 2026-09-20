//! Selected stable port-exit route and lexical self-drain evidence.

#![cfg(feature = "term-heap-kernel-migration")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_process::{
    PreparedResidentPortExit, PreparedResidentPortExitReason, ProcessTable, RoutedPidSignal,
    SpawnOpts, commit_prepared_resident_port_exit,
};
use dreamvm_resources::cross_sched::{Channel, CrossSchedSignal, Receiver};
use dreamvm_term::OwnedTerm;

fn install_stable_routes(
    table: &mut ProcessTable,
) -> (Receiver<CrossSchedSignal>, Receiver<RoutedPidSignal>) {
    let (raw_sender, raw_receiver) = Channel::<CrossSchedSignal>::new();
    table.install_cross_sched_outbox(0, vec![raw_sender], Box::new(|_| 0));
    let (routed_sender, routed_receiver) = Channel::<RoutedPidSignal>::new();
    table.install_routed_cross_sched_outbox(vec![routed_sender], Box::new(|_| Some(0)));
    let directory = table.pid_directory_handle().enable_inbox_routes();
    table.install_inbox_directory(directory);
    (raw_receiver, routed_receiver)
}

#[test]
fn selected_standalone_live_target_uses_owner_local_scalar_route() {
    let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
    let reserved = table
        .reserve_direct_process(SpawnOpts::default())
        .expect("fixture process reservation");
    let target = reserved.pid().clone();
    reserved.publish(&mut table);
    let port = table
        .identity_domain()
        .mint_port(17)
        .expect("fixture port identity");

    let PreparedResidentPortExit::Ready(prepared) = table.prepare_resident_port_exit(
        &target,
        &target,
        &port,
        PreparedResidentPortExitReason::Normal,
    ) else {
        panic!("a standalone live target prepares its owner-local route")
    };
    let committed = commit_prepared_resident_port_exit(&mut table, prepared)
        .expect("one owner-local port exit commits without routed lanes");
    assert!(committed.published());
    assert!(committed.must_drain_self());
}

#[test]
fn selected_missing_route_preserves_the_exact_abnormal_reason() {
    let table = ProcessTable::new(Arc::new(AtomTable::default()));
    let sender = table
        .identity_domain()
        .mint_pid(1, 0)
        .expect("fixture sender identity");
    let missing = table
        .identity_domain()
        .mint_pid(2, 0)
        .expect("fixture missing identity");
    let port = table
        .identity_domain()
        .mint_port(19)
        .expect("fixture port identity");
    let reason_atom = erly_symbols::Atom::known("boom");
    let reason = OwnedTerm::portable_atom(reason_atom.clone());

    let PreparedResidentPortExit::Missing = table.prepare_resident_port_exit(
        &missing,
        &sender,
        &port,
        PreparedResidentPortExitReason::Abnormal(&reason),
    ) else {
        panic!("a missing route leaves the exact reason at source")
    };
    assert_eq!(reason.as_portable_atom(), Some(&reason_atom));
}

#[test]
fn selected_self_route_publishes_then_requires_owner_local_drain() {
    let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
    let (_raw_receiver, _routed_receiver) = install_stable_routes(&mut table);
    let reserved = table
        .reserve_direct_process(SpawnOpts::default())
        .expect("fixture process reservation");
    let target = reserved.pid().clone();
    reserved.publish(&mut table);
    let port = table
        .identity_domain()
        .mint_port(23)
        .expect("fixture port identity");

    let PreparedResidentPortExit::Ready(prepared) = table.prepare_resident_port_exit(
        &target,
        &target,
        &port,
        PreparedResidentPortExitReason::Normal,
    ) else {
        panic!("the live target has one prepared stable route")
    };
    let commit = commit_prepared_resident_port_exit(&mut table, prepared)
        .expect("stable local publication remains contained");
    assert!(commit.published());
    assert!(commit.must_drain_self());
}

#[test]
fn selected_other_route_publishes_without_arming_self_drain() {
    let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
    let (_raw_receiver, _routed_receiver) = install_stable_routes(&mut table);
    let target_reservation = table
        .reserve_direct_process(SpawnOpts::default())
        .expect("target reservation");
    let target = target_reservation.pid().clone();
    target_reservation.publish(&mut table);
    let sender_reservation = table
        .reserve_direct_process(SpawnOpts::default())
        .expect("sender reservation");
    let sender = sender_reservation.pid().clone();
    sender_reservation.publish(&mut table);
    let port = table
        .identity_domain()
        .mint_port(29)
        .expect("fixture port identity");
    let reason_atom = erly_symbols::Atom::known("boom");
    let reason = OwnedTerm::portable_atom(reason_atom.clone());

    let PreparedResidentPortExit::Ready(prepared) = table.prepare_resident_port_exit(
        &target,
        &sender,
        &port,
        PreparedResidentPortExitReason::Abnormal(&reason),
    ) else {
        panic!("the live target has one prepared stable route")
    };
    let commit = commit_prepared_resident_port_exit(&mut table, prepared)
        .expect("stable sibling publication remains contained");
    assert!(commit.published());
    assert!(!commit.must_drain_self());
    assert_eq!(reason.as_portable_atom(), Some(&reason_atom));
}
