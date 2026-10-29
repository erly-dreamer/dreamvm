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

fn visit_table_process(
    table: &ProcessTable,
    _current: Option<&Process>,
    pid: &Pid,
    visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
) {
    visit(table.get(pid));
}

fn visit_table_process_mut(
    table: &mut ProcessTable,
    _current: Option<&mut Process>,
    pid: &Pid,
    visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
) {
    visit(table.get_mut(pid));
}

fn count_table_process(
    table: &ProcessTable,
    current: Option<&Process>,
    pid: &Pid,
    visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
) {
    PID_READS.fetch_add(1, Ordering::Relaxed);
    visit_table_process(table, current, pid, visit);
}

fn count_table_process_mut(
    table: &mut ProcessTable,
    current: Option<&mut Process>,
    pid: &Pid,
    visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
) {
    PID_WRITES.fetch_add(1, Ordering::Relaxed);
    visit_table_process_mut(table, current, pid, visit);
}

/// The counting callback set. Exactly one test installs it; see the
/// counters' own comment for why a second caller would break it.
fn counting_table_callbacks() -> ResidentCallbacks<ProcessTable> {
    let mut callbacks = table_callbacks();
    callbacks.visit_process = count_table_process;
    callbacks.visit_process_mut = count_table_process_mut;
    callbacks
}

pub(super) fn table_callbacks() -> ResidentCallbacks<ProcessTable> {
    let callbacks = ResidentCallbacks::new(
        visit_table_process,
        visit_table_process_mut,
        |_, _| false,
        |_, _, _, _, _, _| false,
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

// The standalone process laws lend an explicit Process and heap, without
// asserting that the unrelated unleased table owns that Process. Scheduler
// lease tests exercise the separate physical binding check.
pub(super) fn with_detached_lender<'owner, R>(
    table: &mut ProcessTable,
    callbacks: &ResidentCallbacks<ProcessTable>,
    current: CurrentResident<'owner>,
    run: impl for<'scope> FnOnce(&mut ResidentOps<'scope, 'owner>) -> R,
) -> R {
    let mut backend = CallbackBackend {
        context: table,
        callbacks,
        fitting_effect: None,
    };
    let mut residents = ResidentOps {
        backend: &mut backend,
        current: Some(current),
        current_heap: None,
        native_mailbox_detach_retirement: None,
        slot_requests: SlotRequestBinding::Owned(ResidentSlotRequests::new()),
        _thread_bound: PhantomData,
    };
    run(&mut residents)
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
    PID_READS.store(0, Ordering::Relaxed);
    PID_WRITES.store(0, Ordering::Relaxed);

    let callbacks = counting_table_callbacks();
    ResidentOps::with_callbacks(&mut table, &callbacks, None, |ops| {
        assert!(ops.set_group_leader(&current, peer.clone()));
        assert_eq!(ops.group_leader(&current), Some(peer.clone()));
        assert!(!ops.is_waiting(&peer));
        assert_eq!(ops.set_trap_exit(&peer, true), Some(false));
        assert_eq!(ops.process_limit(), ProcessTable::DEFAULT_MAX_PROCESSES);
    });

    assert_eq!(PID_READS.load(Ordering::Relaxed), 2);
    assert_eq!(PID_WRITES.load(Ordering::Relaxed), 2);
    assert!(table.get(&peer).unwrap().flags.trap_exit);
}

#[test]
fn current_lender_rejects_wrong_identity_and_restores_after_unwind() {
    let (mut process, _heap, mut table) = super::native_mailbox_tests::fixture_process();
    let pid = process.pid.clone();
    let key = table.local_pid_key(&pid).expect("current key");
    let domain = table.identity_domain().clone();
    let peer = domain
        .mint_pid(pid.id() + 1, pid.serial())
        .expect("peer pid");
    let peer_key = table.local_pid_key(&peer).expect("peer key");
    let foreign_domain = VmIdentityDomain::new();
    let foreign_pid = foreign_domain
        .mint_pid(pid.id(), pid.serial())
        .expect("foreign pid");

    for (supplied_pid, supplied_key, supplied_domain) in [
        (&pid, &peer_key, &domain),
        (&peer, &peer_key, &domain),
        (&foreign_pid, &key, &domain),
        (&pid, &key, &foreign_domain),
    ] {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _binding =
                CurrentResident::new(supplied_pid, supplied_key, supplied_domain, &mut process);
        }));
        assert!(result.is_err(), "a mismatched binding is rejected");
    }

    let current = CurrentResident::new(&pid, &key, &domain, &mut process);
    let callbacks = table_callbacks();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_detached_lender(&mut table, &callbacks, current, |ops| {
            ops.write_current_process(|process| {
                process.unwrap().flags.trap_exit = true;
                panic!("interrupt the loan");
            });
        });
    }));
    assert!(result.is_err());
    let current = CurrentResident::new(&pid, &key, &domain, &mut process);
    with_detached_lender(&mut table, &callbacks, current, |ops| {
        assert!(ops.read_current_process(|process| process.unwrap().flags.trap_exit));
    });
}

#[test]
fn current_mailbox_observations_do_not_use_generic_addressing() {
    let (mut process, _heap, mut table) = super::native_mailbox_tests::fixture_process();
    let current = process.pid.clone();
    let key = table.local_pid_key(&current).expect("current key");
    let domain = table.identity_domain().clone();
    let lender = CurrentResident::new(&current, &key, &domain, &mut process);
    let mut callbacks = table_callbacks();
    callbacks.visit_process = |_, _, _, _| panic!("current operation cannot use pid lookup");
    callbacks.visit_process_mut = |_, _, _, _| panic!("current operation cannot use pid lookup");
    with_detached_lender(&mut table, &callbacks, lender, |ops| {
        assert!(!ops.exact_current_has_pending_signal());
        assert!(!ops.exact_current_has_unscanned_message());
        assert!(!ops.is_waiting(&current));
        assert_eq!(ops.set_trap_exit(&current, true), Some(false));
        assert!(ops.reserve_exact_current_recv_marker().is_none());
        ops.bind_exact_current_recv_marker(0, None);
        assert!(!ops.use_exact_current_recv_marker(None));
        ops.clear_exact_current_recv_marker(None, Some(0));
    });
}
