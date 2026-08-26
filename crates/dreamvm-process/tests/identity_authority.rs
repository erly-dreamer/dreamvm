//! Cross-VM process-table identity-authority regressions.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_process::{
    CompletionSender, DistSpawnCleanupState, OffVmRemoteAction, OffVmRemoteChannelTarget,
    PendingOffVmRemoteChannelMonitor, ProcessTable, SpawnOpts,
};
use dreamvm_term::{OffHeapTerm, Pid, Term, VmIdentityDomain};
use erly_symbols::{Atom, NodeName, Pid as ErlPid, Ref as ErlRef};

fn table_in(domain: VmIdentityDomain) -> ProcessTable {
    ProcessTable::new_in_domain(Arc::new(AtomTable::default()), domain)
}

fn remote_pid() -> Pid {
    Pid::external(ErlPid::new(
        Atom::from_utf8(b"peer@host").expect("valid peer atom"),
        7,
        0,
        1,
    ))
}

#[test]
fn cached_local_pid_key_cannot_cross_vm_read_mutate_cancel_or_ingest() {
    let mut first = table_in(VmIdentityDomain::new());
    let mut second = table_in(VmIdentityDomain::new());
    let first_pid = first.spawn(SpawnOpts::default());
    let second_pid = second.spawn(SpawnOpts::default());
    assert_eq!(
        (first_pid.id(), first_pid.serial()),
        (second_pid.id(), second_pid.serial()),
        "independent tables should exercise a real packed-key collision"
    );

    let first_key = first
        .local_pid_key(&first_pid)
        .expect("first pid belongs to its table");
    assert_eq!(
        first.resident_pid_by_local_key(&first_key),
        Some(first_pid.clone())
    );
    assert!(first.get_by_local_key(&first_key).is_some());
    assert!(second.resident_pid_by_local_key(&first_key).is_none());
    assert!(second.get_by_local_key(&first_key).is_none());
    assert!(second.get_mut_by_local_key(&first_key).is_none());

    second.arm_receive_timer(&second_pid, 100, 7);
    second
        .get(&second_pid)
        .expect("second pid remains resident")
        .inbox
        .producer()
        .stage_message(Term::int(42), None);
    assert_eq!(
        second
            .get(&second_pid)
            .expect("second pid remains resident")
            .inbox
            .pending_message_len(),
        1
    );

    second.cancel_receive_timer_by_local_key(&first_key);
    second.ingest_by_local_key(&first_key);
    assert!(
        !second.ingest_by_local_key_and_check(&first_key),
        "foreign cached key must report no pending signal work"
    );
    assert!(
        second
            .get(&second_pid)
            .expect("foreign key must not mutate the colliding process")
            .receive_timer
            .is_some()
    );
    assert_eq!(
        second
            .get(&second_pid)
            .expect("foreign key must not ingest the colliding process")
            .inbox
            .message_len(),
        0
    );
    assert_eq!(
        second
            .get(&second_pid)
            .expect("staged work remains pending")
            .inbox
            .pending_message_len(),
        1
    );
}

#[test]
fn reference_registries_canonicalize_padding_and_reject_foreign_authority() {
    let first_domain = VmIdentityDomain::new();
    let second_domain = VmIdentityDomain::new();
    let mut first = table_in(first_domain.clone());
    let requester = first
        .identity_domain()
        .mint_pid(11, 0)
        .expect("valid requester");
    let short_wire = ErlRef::new(first_domain.wire_identity().atom().clone(), 0, &[17])
        .expect("valid short wire reference");
    let short_ref = first_domain
        .classify_ref(short_wire, None)
        .expect("source-erased short reference belongs to the first domain");
    let padded_ref = first_domain
        .mint_ref([17, 0, 0])
        .expect("valid zero-padded reference");
    let peer = NodeName::parse("peer@host").expect("valid peer node");
    let cleanup = DistSpawnCleanupState {
        peer_node: peer.clone(),
        link: true,
        monitor: true,
        abandoned: true,
        exit_reason: None,
    };

    assert!(first.record_dist_spawn_cleanup(requester.clone(), short_ref.clone(), cleanup.clone()));
    assert!(
        first.has_dist_spawn_cleanup(&requester, &padded_ref),
        "trailing-zero-equivalent refs must select the same registry entry"
    );

    let foreign_requester = second_domain
        .mint_pid(requester.id(), requester.serial())
        .expect("valid colliding foreign requester");
    let foreign_ref = second_domain
        .mint_ref([17, 0, 0])
        .expect("valid colliding foreign reference");
    assert!(
        !first.record_dist_spawn_cleanup(
            foreign_requester.clone(),
            foreign_ref.clone(),
            cleanup.clone()
        ),
        "foreign authority must not enter the cleanup registry"
    );
    assert!(!first.has_dist_spawn_cleanup(&foreign_requester, &foreign_ref));
    assert!(
        first
            .take_dist_spawn_cleanup(&foreign_requester, &foreign_ref)
            .is_none(),
        "foreign authority must not remove the local entry"
    );
    assert!(first.has_dist_spawn_cleanup(&requester, &short_ref));
    assert_eq!(
        first
            .take_dist_spawn_cleanup(&requester, &padded_ref)
            .map(|state| state.peer_node),
        Some(peer)
    );
    assert!(!first.has_dist_spawn_cleanup(&requester, &short_ref));

    let foreign_monitor = PendingOffVmRemoteChannelMonitor {
        ref_: foreign_ref.clone(),
        wire_watcher: foreign_requester.clone(),
        target: OffVmRemoteChannelTarget::Pid(remote_pid()),
        action: OffVmRemoteAction::Call(OffHeapTerm::detach(&Term::int(1))),
    };
    assert!(
        !first.establish_off_vm_remote_channel_monitor(&foreign_monitor),
        "a foreign Internal reference cannot enter this table's channel registry"
    );

    let local_monitor = PendingOffVmRemoteChannelMonitor {
        ref_: short_ref.clone(),
        wire_watcher: requester,
        target: OffVmRemoteChannelTarget::Pid(remote_pid()),
        action: OffVmRemoteAction::Call(OffHeapTerm::detach(&Term::int(2))),
    };
    assert!(first.insert_channel_alias(short_ref.clone(), CompletionSender::new(|_| {})));
    assert!(first.establish_off_vm_remote_channel_monitor(&local_monitor));
    first.forget_established_off_vm_remote_channel_monitor(&foreign_ref);
    assert!(first.take_channel_alias(&short_ref).is_some());
    let pending = first.take_pending_off_vm_remote_channel_demonitors();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].ref_, short_ref,
        "foreign forget must preserve the colliding local established monitor"
    );
}

#[test]
fn inbound_name_monitor_refs_are_scoped_to_the_carrying_peer() {
    let domain = VmIdentityDomain::new();
    let mut table = table_in(domain);
    let first_target = table.spawn(SpawnOpts::default());
    let second_target = table.spawn(SpawnOpts::default());
    let shared_ref = dreamvm_term::Ref::external(
        erly_symbols::Ref::new(
            Atom::from_utf8(b"third@host").expect("valid node atom"),
            9,
            &[73],
        )
        .expect("valid shared reference"),
    );
    let first_peer = NodeName::parse("first@host").expect("valid peer");
    let second_peer = NodeName::parse("second@host").expect("valid peer");

    table.bind_inbound_dist_name_monitor(
        first_peer.clone(),
        shared_ref.clone(),
        first_target.clone(),
    );
    table.bind_inbound_dist_name_monitor(
        second_peer.clone(),
        shared_ref.clone(),
        second_target.clone(),
    );

    assert_eq!(
        table.cancel_inbound_dist_name_monitor(&first_peer, &shared_ref),
        Some(first_target.clone())
    );
    table.bind_inbound_dist_name_monitor(
        first_peer.clone(),
        shared_ref.clone(),
        first_target.clone(),
    );
    assert_eq!(
        table.cancel_inbound_dist_name_monitors_for_peer(&first_peer),
        vec![(shared_ref.clone(), first_target)],
        "peer cleanup must retire only the carrying connection's equal ref"
    );
    assert_eq!(
        table.cancel_inbound_dist_name_monitor(&second_peer, &shared_ref),
        Some(second_target),
        "explicit cancellation and peer cleanup must not consume another peer's equal ref"
    );
}
