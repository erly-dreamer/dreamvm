//! The original ring workload executes its hot loop in the canonical run.

use super::*;
use crate::execution_word_lowering::canonical_run_invocation::observation;
use dreamvm_sched::{RunResult, SchedulerExitReason};
use erly_etf::Term;

#[test]
fn original_ring_executes_canonical_hot_loop() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let mut paths = otp.ebin_dirs().expect("OTP ebin");
    let fixture = dreamvm_test_fixtures::fixture_path("ring");
    let fixture_dir = fixture.parent().expect("fixture directory");
    paths.insert(0, fixture_dir.to_owned());
    let oracle = std::process::Command::new("timeout")
        .arg("30s")
        .arg(otp.root().join("bin/erl"))
        .args(["+S", "1:1", "-noshell", "-pz"])
        .arg(fixture_dir)
        .arg("-eval")
        .arg("io:format(\"~w\", [ring:run(1000,750000)]), halt().")
        .output()
        .expect("OTP oracle starts");
    assert!(
        oracle.status.success(),
        "OTP oracle failed: {}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    assert_eq!(oracle.stdout, b"750");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let _entered = runtime.enter();
    let bifs = dreamvm::build_bif_table();
    let module = lowered_fixture_module("ring", &bifs);
    let function = module
        .functions
        .iter()
        .find(|function| {
            function.arity == 3
                && module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "loop")
        })
        .expect("original ring loop");
    let plan = dreamvm_native_statepoint::prepare_transaction_plan(&module, function)
        .expect("original ring source plan");
    let fingerprint = *plan.fingerprint();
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
    let mut vm = dreamvm::Vm::new();
    vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(paths));
    vm.configure_native_code_service(
        input,
        execution_word_invocation::selected_native_code_service_factory(),
    );
    let mut scheduler = vm.build_persistent_scheduler().expect("real scheduler");
    let owner = scheduler
        .activate_portable_module(module)
        .expect("ring publication");
    let run = scheduler.atom_table().intern("run").expect("run atom");
    let entry = scheduler
        .prepare_selected_direct_entry(run, &[Term::Integer(1000), Term::Integer(750000)])
        .expect("entry");
    let pid = scheduler
        .try_spawn_activated_boot_driver(owner, entry)
        .expect("driver");
    observation::begin_ring(fingerprint);
    let result = (0..1_000_000)
        .find_map(|_| match scheduler.run_one() {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                Some(dreamvm_etf::owned_to_etf(value).expect("result"))
            }
            RunResult::Exception(owner, error) => panic!("{owner:?}: {error:?}"),
            RunResult::Drained => {
                std::thread::yield_now();
                None
            }
            _ => None,
        })
        .expect("original ring completes");
    assert_eq!(result, Term::Integer(750));
    let counts = observation::snapshot();
    assert!(
        counts.ring_steps > 0,
        "original ring loop must execute native helpers: {counts:?}"
    );
    assert!(
        counts.ring_scalar_publications > 0,
        "original ring loop must publish generated arithmetic: {counts:?}"
    );
}
