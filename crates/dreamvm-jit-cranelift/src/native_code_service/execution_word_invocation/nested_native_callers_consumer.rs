//! Fixed-work real-BEAM consumer for nested selected-native external callers.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::DreamModule;
use dreamvm_native_code::{
    Fingerprint, RuntimeIdentity, VmNativeTextPlan, VmNativeTextPlanExpectation,
};
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;

use super::super::*;

const RUN_REPETITIONS: usize = 128;
const BUILD_DEADLINE: Duration = Duration::from_secs(30);
const RUN_TURN_LIMIT: usize = 10_000;

/// Run one fixed nested-external-caller row through the ordinary scheduler.
///
/// The caller supplies the committed BEAM bytes so this private consumer does
/// not depend on the fixture-registry crate or compile test observers into its
/// ordinary binary. It prepares the two actual cross-module native artifacts,
/// repeats the real driver entry, checks every returned depth, and verifies
/// artifact retirement before printing one stable digest and elapsed-time
/// field.
///
/// # Panics
///
/// Panics if JIT execution is unavailable, fixture preparation or publication
/// fails, or an invocation exceeds the scheduler bound or violates its result
/// and lifecycle assertions.
pub fn run_nested_native_callers_benchmark(
    first_bytes: &[u8],
    second_bytes: &[u8],
    driver_bytes: &[u8],
    depth: u8,
) {
    assert!(crate::execution_word_jit_is_compiled());

    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let plan = production_plan(&bifs);
    let first = lower_fixture(first_bytes, &bifs);
    let second = lower_fixture(second_bytes, &bifs);
    let driver = lower_fixture(driver_bytes, &bifs);
    let (construction, provider) = super::build_selected((*plan).clone());
    let service = provider.upgrade().expect("original service owner");
    prepare_module(&service, &first, &bifs, &plan);
    prepare_module(&service, &second, &bifs, &plan);
    drop(service);

    let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
        std::iter::empty::<(String, String)>(),
    ));
    let mut scheduler = Scheduler::with_environment_and_native_code_service(
        dreamvm_atom_table::AtomTable::default(),
        bifs,
        environment,
        construction,
    )
    .expect("ordinary scheduler construction");
    scheduler
        .activate_portable_module(first)
        .expect("first native callee publication");
    scheduler
        .activate_portable_module(second)
        .expect("second native callee publication");
    let driver = scheduler
        .activate_portable_module(driver)
        .expect("BEAM driver publication");
    let function = scheduler
        .atom_table()
        .intern("entry")
        .expect("driver entry atom");

    let started = Instant::now();
    let mut digest = 0xcbf2_9ce4_8422_2325_u64;
    for _ in 0..RUN_REPETITIONS {
        let entry = scheduler
            .prepare_selected_direct_entry(function.clone(), &[Term::Integer(i32::from(depth))])
            .expect("real driver entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(Arc::clone(&driver), entry)
            .expect("ordinary fixture process");
        let mut finished = false;
        for _ in 0..RUN_TURN_LIMIT {
            match scheduler.run_one() {
                RunResult::Exited(owner, reason, value) if owner == pid => {
                    assert!(matches!(reason, SchedulerExitReason::Normal));
                    let expected = Term::SmallInteger(depth);
                    let actual = dreamvm_etf::owned_to_etf(value).expect("actual return");
                    assert_eq!(actual, expected, "every invocation returns its depth");
                    digest ^= u64::from(depth);
                    digest = digest.wrapping_mul(0x100_0000_01b3);
                    finished = true;
                    break;
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("nested fixture raised: {error:?}");
                }
                RunResult::Exited(owner, reason, _) if owner != pid => {
                    panic!("unexpected process exit {owner:?}: {reason:?}");
                }
                RunResult::Exception(owner, error) => {
                    panic!("unexpected process exception {owner:?}: {error:?}");
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("nested fixture stopped the VM");
                }
                _ => {}
            }
        }
        assert!(finished, "nested fixture exceeded scheduler turn bound");
        assert!(!scheduler.has_task(&pid));
        assert!(!scheduler.is_alive(&pid));
    }
    assert_eq!(
        scheduler.process_count(),
        0,
        "all nested driver tasks retired"
    );
    let elapsed_ns = started.elapsed().as_nanos();

    let service = provider.upgrade().expect("original live service");
    let binding_witnesses: Vec<_> = lock(&service.inner.state)
        .bindings
        .iter()
        .filter_map(|slot| match slot {
            BindingSlot::Owned(binding) => Some(Arc::downgrade(binding)),
            _ => None,
        })
        .collect();
    assert!(
        !binding_witnesses.is_empty(),
        "selected native artifacts remain bound"
    );
    service.close();
    let close_deadline = Instant::now() + BUILD_DEADLINE;
    while lock(&service.inner.state).lifecycle != ServiceLifecycle::Closed
        && Instant::now() < close_deadline
    {
        std::thread::yield_now();
    }
    assert_eq!(
        lock(&service.inner.state).lifecycle,
        ServiceLifecycle::Closed
    );
    assert!(
        binding_witnesses
            .iter()
            .all(|binding| binding.upgrade().is_none()),
        "completed callers released their generated bindings"
    );

    println!(
        "depth={depth} repetitions={RUN_REPETITIONS} work_digest={digest} elapsed_ns={elapsed_ns}"
    );
}

fn production_plan(bif_table: &BifTable) -> Arc<VmNativeTextPlan> {
    let bif_abi = bif_table
        .abi_fingerprint()
        .expect("BIF inventory has a dense ABI");
    let runtime = RuntimeIdentity {
        otp_release: "29.0.5".to_owned(),
        runtime_profile: "p3-production-test".to_owned(),
        runtime_archives: BTreeMap::new(),
        features: BTreeSet::new(),
        capabilities: BTreeSet::new(),
        helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
        bif_abi: Fingerprint::new(*bif_abi.as_bytes()),
    };
    Arc::new(
        VmNativeTextPlanExpectation::new(runtime.clone(), BTreeSet::new())
            .bind_runtime("29.0.5", "p3-production-test", BTreeMap::new())
            .finalize(BTreeSet::new(), runtime.helper_abi, runtime.bif_abi)
            .expect("exact runtime produces the native-text plan"),
    )
}

fn lower_fixture(bytes: &[u8], bif_table: &BifTable) -> Arc<DreamModule> {
    let parsed = dreamvm_loader::parse_beam(bytes).expect("committed fixture parses");
    Arc::new(dreamvm_ir::lower(&parsed, bif_table).expect("committed fixture lowers"))
}

fn prepare_module(
    service: &NativeCodeService,
    module: &DreamModule,
    bifs: &BifTable,
    plan: &VmNativeTextPlan,
) {
    let request = service.request_module(
        module,
        bifs,
        plan.limits().artifact().prebuild_declaration(),
    );
    let terminal = match request {
        NativeTextRequest::Owned => NativeTextTerminal::Owned,
        NativeTextRequest::Pending(waiter) => {
            let deadline = Instant::now() + BUILD_DEADLINE;
            loop {
                match waiter.resolution() {
                    WaitResolution::Terminal(terminal) => break terminal,
                    WaitResolution::Pending if Instant::now() < deadline => {
                        std::thread::yield_now();
                    }
                    WaitResolution::Pending => panic!("native artifact build deadline"),
                }
            }
        }
        NativeTextRequest::Bypass(terminal) => {
            panic!("nested fixture did not select native artifacts: {terminal:?}");
        }
    };
    assert_eq!(terminal, NativeTextTerminal::Owned);
}
