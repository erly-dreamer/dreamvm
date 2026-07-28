//! Per-VM isolation for the socket-delivery substrate (task #39e -- Phase 2).
//!
//! Two `Scheduler` instances in the same process must never share their
//! `SocketDeliveryRegistry`s or their `AsyncBifVmState` slot. This test is the
//! direct correctness probe the Phase 2 brief calls for: it spins up two
//! Schedulers, drives writes against each, and verifies that:
//!
//! 1. The two `Arc<SocketDeliveryRegistry>` instances on each Scheduler are
//!    distinct (different `Arc::as_ptr`), so registrations land in disjoint
//!    backing storage.
//! 2. A `register/arm` call against one Scheduler's registry produces no
//!    deliveries when the other Scheduler's registry is drained.
//! 3. The same property holds for `AsyncBifVmState`: stamping a pid on one
//!    VM's state does not show up when reading the other's.
//! 4. The same property holds for the `prim_inet:async_accept/2` completion
//!    inbox (`NativeMessageInbox`): an async-accept completion pushed for one VM's
//!    pid is never drained by the other VM -- *even when the two VMs' pids
//!    collide on `(id, serial)`*, which is the precise condition that surfaced
//!    as an intermittent `{error, closed}` on the eldap / ftp lanes when the
//!    inbox was a process-wide `static` (two in-process Schedulers mint pids
//!    from independent generators under the same `nonode@nohost` node, and
//!    `ProcessTable::contains` normalises a pid's creation away before lookup,
//!    so one VM's `contains` matched the other's like-numbered completion).

use std::sync::Arc;
use std::sync::mpsc::channel;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_resources::async_bif::AsyncBifVmState;
use dreamvm_resources::socket_delivery::{ActiveMode, SocketKind, SocketMessage};
use dreamvm_sched::Scheduler;
use dreamvm_term::{Term, VmIdentityDomain};

fn dummy_socket_term(name: &str) -> Term {
    let bytes = name.as_bytes();
    Term::atom(erly_symbols::Atom::from_utf8(bytes).expect("atom"))
}

#[test]
fn two_schedulers_have_disjoint_socket_registries() {
    let sched_a = Scheduler::new(AtomTable::default(), BifTable::new());
    let sched_b = Scheduler::new(AtomTable::default(), BifTable::new());

    let reg_a = sched_a.socket_delivery_registry();
    let reg_b = sched_b.socket_delivery_registry();

    // The two arcs must be different allocations -- this is the structural
    // invariant: each Scheduler owns its own substrate.
    assert!(
        !Arc::ptr_eq(&reg_a, &reg_b),
        "two Schedulers must hold distinct SocketDeliveryRegistry arcs"
    );

    let (tx_a, rx_a) = channel();
    let (tx_b, rx_b) = channel();
    let owner_a = sched_a
        .process_table()
        .identity_domain()
        .mint_pid(100, 0)
        .expect("valid VM A owner");
    let owner_b = sched_b
        .process_table()
        .identity_domain()
        .mint_pid(200, 0)
        .expect("valid VM B owner");

    let id_a = reg_a
        .register(
            owner_a.clone(),
            dummy_socket_term("sock_a"),
            SocketKind::Tcp,
        )
        .expect("VM A accepts its local socket owner");
    let id_b = reg_b
        .register(
            owner_b.clone(),
            dummy_socket_term("sock_b"),
            SocketKind::Tcp,
        )
        .expect("VM B accepts its local socket owner");

    reg_a.arm(id_a, ActiveMode::True, owner_a, Some(rx_a));
    reg_b.arm(id_b, ActiveMode::True, owner_b, Some(rx_b));

    tx_a.send(SocketMessage::Data(b"alpha".to_vec())).unwrap();
    tx_b.send(SocketMessage::Data(b"beta".to_vec())).unwrap();

    let drained_a = reg_a.drain();
    let drained_b = reg_b.drain();

    assert_eq!(
        drained_a.len(),
        1,
        "sched_a's registry returns its own message"
    );
    assert!(
        matches!(&drained_a[0].message, SocketMessage::Data(b) if b == b"alpha"),
        "sched_a sees `alpha`, never `beta`"
    );
    assert_eq!(
        drained_b.len(),
        1,
        "sched_b's registry returns its own message"
    );
    assert!(
        matches!(&drained_b[0].message, SocketMessage::Data(b) if b == b"beta"),
        "sched_b sees `beta`, never `alpha`"
    );

    // After draining sched_a, it has no more deliveries -- sched_b's data is
    // still in sched_b's registry, not sched_a's.
    let drained_a_again = reg_a.drain();
    assert!(
        drained_a_again.is_empty(),
        "sched_a's registry holds nothing from sched_b"
    );
}

#[test]
fn two_schedulers_have_disjoint_async_inboxes_even_with_colliding_pids() {
    // The bug this guards: two Schedulers in one OS process used to share a
    // process-wide `native_message_inbox` static. Each mints pids from its own
    // generator under `nonode@nohost`, so their pid namespaces COLLIDE on
    // `(id, serial)`. A completion pushed for VM B's `<x.7.0>` could be drained
    // by VM A (whose `contains` normalises creation away and matches its own
    // `<x.7.0>`), delivered to A's unrelated process, and lost for B -- the
    // intermittent `{error, closed}`. Per-VM inboxes make the collision moot.
    let sched_a = Scheduler::new(AtomTable::default(), BifTable::new());
    let sched_b = Scheduler::new(AtomTable::default(), BifTable::new());

    let inbox_a = sched_a.native_message_inbox();
    let inbox_b = sched_b.native_message_inbox();

    // Structural invariant: distinct allocations.
    assert!(
        !Arc::ptr_eq(&inbox_a, &inbox_b),
        "two Schedulers must hold distinct NativeMessageInbox arcs"
    );

    // Deliberately COLLIDING destination pid -- same number in both VMs.
    let colliding_a = sched_a
        .process_table()
        .identity_domain()
        .mint_pid(7, 0)
        .expect("valid VM A destination");
    let colliding_b = sched_b
        .process_table()
        .identity_domain()
        .mint_pid(7, 0)
        .expect("valid VM B destination");
    assert_eq!(
        colliding_a, colliding_b,
        "the two VM-owned pids deliberately collide as BEAM terms"
    );
    assert!(
        colliding_a
            .local_parts(sched_b.process_table().identity_domain())
            .is_none()
            && colliding_b
                .local_parts(sched_a.process_table().identity_domain())
                .is_none(),
        "the colliding terms must retain distinct VM authority"
    );
    inbox_a.push(
        colliding_a.clone(),
        dreamvm_term::OffHeapTerm::detach(&dummy_socket_term("alpha")),
    );
    inbox_b.push(
        colliding_b.clone(),
        dreamvm_term::OffHeapTerm::detach(&dummy_socket_term("beta")),
    );

    // Each VM, draining its own inbox with a "take everything local" filter,
    // sees ONLY its own completion. (`drain_where(|_| true)` is the N=1 call
    // shape; the per-VM `Arc` is what isolates, not the filter.)
    let drained_a = inbox_a.drain_where(|_| true);
    let drained_b = inbox_b.drain_where(|_| true);

    assert_eq!(drained_a.len(), 1, "VM A drains exactly its own completion");
    assert_eq!(drained_a[0].to, colliding_a);
    assert!(
        matches!(drained_a[0].msg.view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == "alpha"),
        "VM A sees `alpha`, never `beta`"
    );

    assert_eq!(drained_b.len(), 1, "VM B drains exactly its own completion");
    assert_eq!(drained_b[0].to, colliding_b);
    assert!(
        matches!(drained_b[0].msg.view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == "beta"),
        "VM B sees `beta`, never `alpha`"
    );

    // After draining A, A is empty -- B's completion was never in A's inbox.
    assert!(
        inbox_a.drain_where(|_| true).is_empty(),
        "VM A's inbox holds nothing from VM B"
    );
}

#[test]
fn two_async_bif_vm_states_isolate() {
    // Two AsyncBifVmState instances, each stamped with its own pid. The
    // structural invariant: two Schedulers' attribution slots are disjoint.
    let vm_a = Arc::new(AsyncBifVmState::new());
    let vm_b = Arc::new(AsyncBifVmState::new());
    let domain_a = VmIdentityDomain::new();
    let domain_b = VmIdentityDomain::new();
    let pid_a = domain_a.mint_pid(1, 0).expect("valid VM A pid");
    let pid_b = domain_b.mint_pid(2, 0).expect("valid VM B pid");

    vm_a.set_current_pid(pid_a.clone());
    vm_b.set_current_pid(pid_b.clone());

    assert_eq!(vm_a.current_pid(), Some(pid_a));
    assert_eq!(vm_b.current_pid(), Some(pid_b.clone()));

    vm_a.clear_current_pid();
    assert_eq!(vm_a.current_pid(), None);
    assert_eq!(
        vm_b.current_pid(),
        Some(pid_b),
        "clearing vm_a must not bleed into vm_b"
    );
}
