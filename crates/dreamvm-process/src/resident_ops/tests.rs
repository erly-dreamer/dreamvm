use super::*;
use dreamvm_atom_table::AtomTable;
use std::sync::atomic::{AtomicUsize, Ordering};

// Addressing counters for `callback_backend_matches_table_addressing_and_semantics`.
//
// These are process-global, and `cargo test` runs a crate's tests as
// threads in ONE process (where `cargo nextest` gives each its own), so any
// other test reaching the counting visitors lands inside this test's
// measurement window. Only the counting callback set below touches them,
// and only that one test installs it; every other test uses the plain
// visitors. Do not widen `counting_table_callbacks` to a second caller.
static PID_READS: AtomicUsize = AtomicUsize::new(0);
static PID_WRITES: AtomicUsize = AtomicUsize::new(0);
static KEY_READS: AtomicUsize = AtomicUsize::new(0);
static KEY_WRITES: AtomicUsize = AtomicUsize::new(0);

fn visit_table_process(
    table: &ProcessTable,
    pid: &Pid,
    visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
) {
    visit(table.get(pid));
}

fn visit_table_process_mut(
    table: &mut ProcessTable,
    pid: &Pid,
    visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
) {
    visit(table.get_mut(pid));
}

fn visit_table_process_by_key(
    table: &ProcessTable,
    key: &LocalPidKey,
    visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
) {
    visit(table.get_by_local_key(key));
}

fn visit_table_process_by_key_mut(
    table: &mut ProcessTable,
    key: &LocalPidKey,
    visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
) {
    visit(table.get_mut_by_local_key(key));
}

fn count_table_process(
    table: &ProcessTable,
    pid: &Pid,
    visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
) {
    PID_READS.fetch_add(1, Ordering::Relaxed);
    visit_table_process(table, pid, visit);
}

fn count_table_process_mut(
    table: &mut ProcessTable,
    pid: &Pid,
    visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
) {
    PID_WRITES.fetch_add(1, Ordering::Relaxed);
    visit_table_process_mut(table, pid, visit);
}

fn count_table_process_by_key(
    table: &ProcessTable,
    key: &LocalPidKey,
    visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
) {
    KEY_READS.fetch_add(1, Ordering::Relaxed);
    visit_table_process_by_key(table, key, visit);
}

fn count_table_process_by_key_mut(
    table: &mut ProcessTable,
    key: &LocalPidKey,
    visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
) {
    KEY_WRITES.fetch_add(1, Ordering::Relaxed);
    visit_table_process_by_key_mut(table, key, visit);
}

/// The counting callback set. Exactly one test installs it; see the
/// counters' own comment for why a second caller would break it.
fn counting_table_callbacks() -> ResidentCallbacks<ProcessTable> {
    let mut callbacks = table_callbacks();
    callbacks.visit_process = count_table_process;
    callbacks.visit_process_mut = count_table_process_mut;
    callbacks.visit_process_by_key = count_table_process_by_key;
    callbacks.visit_process_by_key_mut = count_table_process_by_key_mut;
    callbacks.visit_current = count_table_process_by_key;
    callbacks
}

pub(super) fn table_callbacks() -> ResidentCallbacks<ProcessTable> {
    let callbacks = ResidentCallbacks::new(
        visit_table_process,
        visit_table_process_mut,
        visit_table_process_by_key,
        visit_table_process_by_key_mut,
        visit_table_process_by_key,
        visit_table_process_by_key_mut,
        ProcessTable::identity_domain,
        ProcessTable::atom_table,
        |table| crate::ProcessState::arc_atom_table(table),
        ProcessTable::export_lookup,
        ProcessTable::trace_code_barrier,
        ResidentSemanticCallbacks::for_process_table_test(),
    );
    #[cfg(feature = "test-observability")]
    let callbacks = callbacks.observing_selective_receive(
        ProcessTable::record_selective_receive_scan,
        ProcessTable::record_selective_receive_removal,
    );
    callbacks
}

#[test]
fn callback_backend_matches_table_addressing_and_semantics() {
    let mut table = ProcessTable::new(Arc::new(AtomTable::default()));

    let current = table
        .reserve_direct_process(SpawnOpts::default())
        .expect("reserve current callback fixture")
        .publish(&mut table);

    let peer = table
        .reserve_direct_process(SpawnOpts::default())
        .expect("reserve peer callback fixture")
        .publish(&mut table);
    let current_key = table.local_pid_key(&current).unwrap();
    PID_READS.store(0, Ordering::Relaxed);
    PID_WRITES.store(0, Ordering::Relaxed);
    KEY_READS.store(0, Ordering::Relaxed);
    KEY_WRITES.store(0, Ordering::Relaxed);

    let callbacks = counting_table_callbacks();
    ResidentOps::with_callbacks(
        &mut table,
        &callbacks,
        Some(CurrentResident::new(&current, &current_key)),
        |ops| {
            assert!(ops.set_group_leader(&current, peer.clone()));
            assert_eq!(ops.group_leader(&current), Some(peer.clone()));
            assert!(!ops.is_waiting(&peer));
            assert_eq!(ops.set_trap_exit(&peer, true), Some(false));
            assert_eq!(ops.process_limit(), ProcessTable::DEFAULT_MAX_PROCESSES);
        },
    );

    assert_eq!(KEY_WRITES.load(Ordering::Relaxed), 1);
    assert_eq!(
        KEY_READS.load(Ordering::Relaxed),
        2,
        "one key read validates the scope and one serves the owned read"
    );
    assert_eq!(PID_READS.load(Ordering::Relaxed), 1);
    assert_eq!(PID_WRITES.load(Ordering::Relaxed), 1);
    assert!(table.get(&peer).unwrap().flags.trap_exit);
}

#[test]
fn current_binding_rejects_a_valid_peer_of_the_executing_resident() {
    let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
    let current = table
        .reserve_direct_process(SpawnOpts::default())
        .expect("reserve current")
        .publish(&mut table);
    let peer = table
        .reserve_direct_process(SpawnOpts::default())
        .expect("reserve peer")
        .publish(&mut table);
    let peer_key = table.local_pid_key(&peer).expect("peer key");
    let mut callbacks = table_callbacks();
    // Model a scheduler projection which always returns its actual leased
    // process, even when supplied a valid key for another seated resident.
    callbacks.visit_current = |table, _key, visit| {
        let pid = table
            .iter_pids()
            .min_by_key(Pid::id)
            .expect("current resident");
        visit(table.get(&pid));
    };
    assert!(current.id() < peer.id());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ResidentOps::with_callbacks(
            &mut table,
            &callbacks,
            Some(CurrentResident::new(&peer, &peer_key)),
            |_| panic!("an invalid binding must not enter the operation body"),
        );
    }));
    let panic = result.expect_err("a peer cannot bind a different current projection");
    let message = panic
        .downcast_ref::<String>()
        .expect("binding assertion diagnostic");
    assert!(message.contains("backend's current process"));
}

#[test]
fn current_mailbox_observations_do_not_use_generic_addressing() {
    let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
    let current = table
        .reserve_direct_process(SpawnOpts::default())
        .expect("reserve current")
        .publish(&mut table);
    let key = table.local_pid_key(&current).expect("current key");
    let mut callbacks = table_callbacks();
    callbacks.visit_process = |_, _, _| panic!("current operation cannot use pid lookup");
    callbacks.visit_process_mut = |_, _, _| panic!("current operation cannot use pid lookup");
    callbacks.visit_process_by_key =
        |_, _, _| panic!("current operation cannot use generic key lookup");
    callbacks.visit_process_by_key_mut =
        |_, _, _| panic!("current operation cannot use generic key lookup");
    ResidentOps::with_callbacks(
        &mut table,
        &callbacks,
        Some(CurrentResident::new(&current, &key)),
        |ops| {
            assert!(!ops.exact_current_has_pending_signal());
            assert!(!ops.exact_current_has_unscanned_message());
            assert!(ops.reserve_exact_current_recv_marker().is_none());
            ops.bind_exact_current_recv_marker(0, None);
            assert!(!ops.use_exact_current_recv_marker(None));
            ops.clear_exact_current_recv_marker(None, Some(0));
        },
    );
}
