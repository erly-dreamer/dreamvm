//! Actual finite receive timeout and source-entry control.

use super::*;
use dreamvm_sched::{
    RunResult, SchedulerExitReason, SelectedNativeServiceBackendFactory,
    SelectedNativeServiceConstruction, SelectedNativeServiceFactory,
};
use erly_etf::Term;
use std::sync::{Mutex, Weak};

struct TimeoutFactory(Arc<Mutex<Option<Weak<NativeCodeService>>>>);
impl SelectedNativeServiceBackendFactory for TimeoutFactory {
    fn build(&self, plan: VmNativeTextPlan) -> SelectedNativeServiceConstruction {
        let (construction, provider) = execution_word_invocation::build_selected(plan);
        *self.0.lock().expect("test factory lock") = Some(provider);
        construction
    }
}

#[test]
fn expired_receive_enters_original_timeout_successor() {
    use crate::execution_word_lowering::term_invocation::transaction_observation;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let _entered = runtime.enter();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let mut paths = otp.ebin_dirs().expect("pinned OTP ebin");
    let fixture = dreamvm_test_fixtures::fixture_path("g6_statem_adv_stop_and_reply");
    paths.insert(0, fixture.parent().expect("fixture directory").to_owned());
    let bifs = dreamvm::build_bif_table();
    let module = lowered_fixture_module("g6_statem_adv_stop_and_reply", &bifs);
    let function = module
        .functions
        .iter()
        .find(|function| {
            function.arity == 0
                && module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "collect")
        })
        .expect("real collect function");
    let source_plan = dreamvm_native_statepoint::prepare_transaction_plan(&module, function)
        .expect("real timeout plan");
    let timeout = source_plan
        .sites()
        .iter()
        .find(|site| {
            matches!(
                &module.instructions[site.source.offset.index()],
                dreamvm_ir::Instruction::Timeout
            )
        })
        .expect("real timeout instruction")
        .source;
    let successor = dreamvm_ir::InstructionSource {
        function: timeout.function,
        offset: dreamvm_ir::InstructionOffset::new(timeout.offset.index() + 1),
    };
    let ordinal = source_plan
        .source_entry(successor)
        .expect("timeout successor source qualification");
    let key = (*source_plan.fingerprint(), ordinal);
    let head = source_plan.sites()[source_plan.entry() as usize]
        .source
        .offset
        .index();
    let identity = RuntimeIdentity {
        otp_release: dreamvm_interp::pinned_otp_version().to_owned(),
        runtime_profile: "minimal".to_owned(),
        runtime_archives: BTreeMap::new(),
        features: BTreeSet::new(),
        capabilities: BTreeSet::new(),
        helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
        bif_abi: Fingerprint::new(*bifs.abi_fingerprint().expect("BIF ABI").as_bytes()),
    };
    let input = VmNativeTextPlanExpectation::new(identity, BTreeSet::new()).bind_runtime(
        dreamvm_interp::pinned_otp_version(),
        "minimal",
        BTreeMap::new(),
    );
    let provider_slot = Arc::new(Mutex::new(None));
    let mut vm = dreamvm::Vm::new();
    vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(paths));
    vm.configure_native_code_service(
        input,
        SelectedNativeServiceFactory::new(TimeoutFactory(Arc::clone(&provider_slot))),
    );
    let mut scheduler = vm.build_persistent_scheduler().expect("real scheduler");
    let provider = provider_slot
        .lock()
        .expect("test factory lock")
        .as_ref()
        .expect("service built")
        .upgrade()
        .expect("service owner");
    let declaration = provider
        .inner
        .plan
        .limits()
        .artifact()
        .prebuild_declaration();
    let waiter = pending(provider.request_transaction_head(&module, head, 0, &bifs, declaration));
    assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
    drop(waiter);
    drop(provider);
    let clock = scheduler.enable_virtual_clock();
    let owner = scheduler
        .activate_portable_module(module)
        .expect("fixture publication");
    let run = scheduler.atom_table().intern("run").expect("run atom");
    let entry = scheduler
        .prepare_selected_direct_entry(run, &[])
        .expect("fixture entry");
    let pid = scheduler
        .try_spawn_activated_boot_driver(owner, entry)
        .expect("real actor");
    transaction_observation::clear();
    let mut expired = false;
    for _ in 0..1_000_000 {
        match scheduler.run_one() {
            RunResult::Waiting(owner)
                if owner == pid
                    && !expired
                    && scheduler.test_at_receive_boundary(
                        &pid,
                        "g6_statem_adv_stop_and_reply",
                        "collect",
                        0,
                    ) =>
            {
                let armed = scheduler
                    .test_with_resident(&pid, |process| {
                        (process.receive_timer.is_some(), process.receive_timeout_ip)
                    })
                    .expect("parked resident");
                assert_eq!(
                    armed,
                    (true, Some(timeout.offset.index())),
                    "the original actor owns this exact Timeout instruction"
                );
                clock.freeze();
                let remaining = scheduler
                    .time_until_next_timer()
                    .expect("real receive timer armed");
                assert!(
                    !remaining.is_zero() && remaining <= std::time::Duration::from_millis(100),
                    "the original collect receive timer is armed before its deadline"
                );
                clock.advance(remaining);
                assert!(
                    scheduler
                        .time_until_next_timer()
                        .is_some_and(|time| time.is_zero()),
                    "the original receive timer reached its deadline"
                );
                expired = true;
            }
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                let result = dreamvm_etf::owned_to_etf(value).expect("fixture result");
                assert_eq!(result, Term::Atom(erly_symbols::Atom::known("pass")));
                assert!(expired, "the real receive timer was observed at expiry");
                assert!(
                    transaction_observation::completed_entries()
                        .get(&key)
                        .copied()
                        .unwrap_or(0)
                        > 0,
                    "the exact Timeout successor entered after expiry"
                );
                return;
            }
            RunResult::Exception(owner, error) => panic!("{owner:?}: {error:?}"),
            RunResult::Drained => std::thread::yield_now(),
            _ => {}
        }
    }
    panic!("real timeout workload did not complete");
}
