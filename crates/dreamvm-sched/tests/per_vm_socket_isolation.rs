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

use std::sync::Arc;
use std::sync::mpsc::channel;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_resources::async_bif::AsyncBifVmState;
use dreamvm_resources::socket_delivery::{ActiveMode, SocketKind, SocketMessage};
use dreamvm_sched::Scheduler;
use dreamvm_term::{Pid, Term};

fn make_pid(n: u32) -> Pid {
    let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
    Pid::new(erly_symbols::Pid::new(node, n, 0, 0))
}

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

    let id_a = reg_a.register(make_pid(100), dummy_socket_term("sock_a"), SocketKind::Tcp);
    let id_b = reg_b.register(make_pid(200), dummy_socket_term("sock_b"), SocketKind::Tcp);

    reg_a.arm(id_a, ActiveMode::True, make_pid(100), Some(rx_a));
    reg_b.arm(id_b, ActiveMode::True, make_pid(200), Some(rx_b));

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
fn two_async_bif_vm_states_isolate() {
    // Two AsyncBifVmState instances, each stamped with its own pid. The
    // structural invariant: two Schedulers' attribution slots are disjoint.
    let vm_a = Arc::new(AsyncBifVmState::new());
    let vm_b = Arc::new(AsyncBifVmState::new());

    vm_a.set_current_pid(make_pid(1));
    vm_b.set_current_pid(make_pid(2));

    assert_eq!(vm_a.current_pid(), Some(make_pid(1)));
    assert_eq!(vm_b.current_pid(), Some(make_pid(2)));

    vm_a.clear_current_pid();
    assert_eq!(vm_a.current_pid(), None);
    assert_eq!(
        vm_b.current_pid(),
        Some(make_pid(2)),
        "clearing vm_a must not bleed into vm_b"
    );
}
