//! Failure evidence for a staged selected Rustler init send.

#![cfg(feature = "fault-inject")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use erly_symbols::Atom;

const FIXTURE: &str = "apply_intercept_dispatch_test";
const DRIVE_BUDGET: usize = 100_000;
static CALLBACKS: AtomicUsize = AtomicUsize::new(0);

struct AbortedInitResource;

#[rustler::resource_impl(name = "selected-load-nif-abort-resource")]
impl rustler::Resource for AbortedInitResource {}

fn load(env: rustler::Env<'_>, load_info: rustler::Term<'_>) -> bool {
    CALLBACKS.fetch_add(1, Ordering::SeqCst);
    let caller = env.pid();
    load_info.decode::<rustler::Atom>().is_ok()
        && env.register::<AbortedInitResource>().is_ok()
        && env.send(&caller, 73_i64).is_ok()
}

rustler::init!("apply_intercept_dispatch_test", load = load);

#[test]
fn staged_send_fatal_aborts_holder_resources_and_exact_module_attempt() {
    CALLBACKS.store(0, Ordering::SeqCst);
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse selected load_nif fixture");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower load_nif fixture");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let clock = scheduler.enable_virtual_clock();
    clock.freeze();
    scheduler.refuse_next_nif_init_cursor_reservation_for_test();
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate selected load_nif fixture");
    let function = scheduler
        .atom_table()
        .intern("direct_load_nif_missing_class")
        .expect("intern load_nif entry");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );

    let mut refused = false;
    for _ in 0..DRIVE_BUDGET {
        let result = scheduler.run_one();
        if !scheduler.nif_init_cursor_reservation_fault_pending_for_test() {
            assert!(matches!(result, RunResult::Waiting(pid) if pid == entry));
            refused = true;
            break;
        }
    }
    assert!(refused, "the real load-info cursor must request capacity");
    assert_eq!(CALLBACKS.load(Ordering::SeqCst), 0);
    assert!(matches!(scheduler.run_one(), RunResult::Drained));
    // General service attempt 1 uses 1 << min(attempt, 10) milliseconds.
    clock.advance(Duration::from_millis(1_u64 << 1));

    for _ in 0..DRIVE_BUDGET {
        let result = scheduler.run_one();
        assert!(
            !matches!(result, RunResult::Exited(pid, ..) | RunResult::Exception(pid, ..) if pid == entry),
            "the callback must stage its send before the caller terminates",
        );
        if CALLBACKS.load(Ordering::SeqCst) == 1 {
            break;
        }
    }
    assert_eq!(CALLBACKS.load(Ordering::SeqCst), 1);
    let module = Atom::from_utf8(FIXTURE.as_bytes()).expect("fixture module atom");
    assert_eq!(
        scheduler
            .code_server()
            .module_nif_interception_ready(&module),
        Some(false),
        "the callback cannot publish resources before every staged effect commits",
    );

    scheduler.poison_code_server_for_nif_init_test();
    scheduler.clear_nif_init_send_registry_authority_for_test();
    // Removing VM authority is framework corruption, not an Erlang failure.
    // The exact holder must abort before the scheduler reports that invariant.
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for _ in 0..DRIVE_BUDGET {
            scheduler.run_one();
        }
    }))
    .expect_err("missing VM authority must report a framework invariant");
    let message = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .expect("the framework diagnostic carries text");
    assert!(message.contains("SelectedSendFailed(ProgramGeneration)"));
    assert_eq!(CALLBACKS.load(Ordering::SeqCst), 1);
    let code_server = scheduler.code_server();
    assert_eq!(
        code_server.module_nif_interception_ready(&module),
        Some(false)
    );
    assert!(
        code_server
            .admit_current_module(&module)
            .is_some_and(|owner| code_server.module_nif_resources(owner.module()).is_none()),
        "the aborted callback cannot publish its staged resource generation",
    );
}
