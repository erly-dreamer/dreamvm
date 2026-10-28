//! Real scheduler completion and fresh transaction entry controls.

use super::*;
use dreamvm_sched::{
    RunResult, SchedulerExitReason, SelectedNativeServiceBackendFactory,
    SelectedNativeServiceConstruction, SelectedNativeServiceFactory,
};
use erly_etf::Term;
use std::collections::HashSet;

struct TransactionFactory;
impl SelectedNativeServiceBackendFactory for TransactionFactory {
    fn build(&self, plan: VmNativeTextPlan) -> SelectedNativeServiceConstruction {
        execution_word_invocation::build_selected(plan).0
    }
}

#[test]
fn parked_server_reenters_at_original_receive_successor() {
    use crate::execution_word_lowering::term_invocation::transaction_observation;
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let mut paths = otp.ebin_dirs().expect("pinned OTP ebin");
    let fixture = dreamvm_test_fixtures::fixture_path("ring");
    paths.insert(0, fixture.parent().expect("fixture directory").to_owned());
    let bifs = dreamvm::build_bif_table();
    let path = paths
        .iter()
        .map(|path| path.join("gen_server.beam"))
        .find(|path| path.is_file())
        .expect("pinned gen_server");
    let bytes = std::fs::read(path).expect("pinned gen_server bytes");
    let beam = parse_beam(&bytes).expect("gen_server parses");
    let server = lower(&beam, &bifs).expect("gen_server lowers");
    let mut receive_entries = Vec::new();
    for function in &server.functions {
        if !matches!(function.arity, 4 | 5)
            || !server
                .atom(function.name)
                .is_some_and(|name| name.as_str() == "loop")
        {
            continue;
        }
        let plan = dreamvm_native_statepoint::prepare_transaction_plan(&server, function)
            .expect("server loop source plan");
        for site in plan.sites() {
            if matches!(
                &server.instructions[site.source.offset.index()],
                dreamvm_ir::Instruction::LoopRec { .. }
            ) {
                let successor = dreamvm_ir::InstructionSource {
                    function: site.source.function,
                    offset: dreamvm_ir::InstructionOffset::new(site.source.offset.index() + 1),
                };
                if let Some(ordinal) = plan.source_entry(successor) {
                    receive_entries.push((*plan.fingerprint(), ordinal));
                }
            }
        }
    }
    assert!(
        !receive_entries.is_empty(),
        "a real server receive successor is source qualified"
    );
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let _entered = runtime.enter();
    let identity = RuntimeIdentity {
        otp_release: dreamvm_interp::pinned_otp_version().to_owned(),
        runtime_profile: "minimal".to_owned(),
        runtime_archives: BTreeMap::new(),
        features: BTreeSet::new(),
        capabilities: BTreeSet::new(),
        helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
        bif_abi: Fingerprint::new(*bifs.abi_fingerprint().expect("BIF ABI").as_bytes()),
    };
    let mut vm = dreamvm::Vm::new();
    vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(paths));
    let input = VmNativeTextPlanExpectation::new(identity, BTreeSet::new()).bind_runtime(
        dreamvm_interp::pinned_otp_version(),
        "minimal",
        BTreeMap::new(),
    );
    vm.configure_native_code_service(input, SelectedNativeServiceFactory::new(TransactionFactory));
    let mut scheduler = vm.build_persistent_scheduler().expect("real scheduler");
    let driver = scheduler
        .activate_portable_module(lowered_fixture_module("ping_pong_bench", &bifs))
        .expect("original request driver");
    let run = scheduler.atom_table().intern("run").expect("run atom");
    let entry = scheduler
        .prepare_selected_direct_entry(run, &[Term::Integer(1024)])
        .expect("request entry");
    let driver_pid = scheduler
        .try_spawn_activated_boot_driver(driver, entry)
        .expect("original request actor");
    transaction_observation::clear();
    let mut parked = HashSet::new();
    let mut confirmed_wake = false;
    for _ in 0..1_000_000 {
        let before = transaction_observation::completed_entries();
        let result = scheduler.run_one();
        let after = transaction_observation::completed_entries();
        let server_entry = receive_entries.iter().any(|key| {
            after.get(key).copied().unwrap_or_default()
                > before.get(key).copied().unwrap_or_default()
        });
        match result {
            RunResult::Waiting(pid) => {
                if server_entry && parked.contains(&pid) {
                    confirmed_wake = true;
                }
                parked.insert(pid);
            }
            RunResult::Yielded(pid) => {
                if server_entry && parked.contains(&pid) {
                    confirmed_wake = true;
                }
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == driver_pid => {
                let value = dreamvm_etf::owned_to_etf(value).expect("request result");
                assert!(matches!(
                    value,
                    Term::SmallInteger(1024) | Term::Integer(1024)
                ));
                assert!(
                    confirmed_wake,
                    "a previously parked server entered its exact receive successor"
                );
                return;
            }
            RunResult::Exception(pid, error) => panic!("{pid:?}: {error:?}"),
            RunResult::Drained => std::thread::yield_now(),
            _ => {}
        }
    }
    panic!("original request workload did not finish");
}
