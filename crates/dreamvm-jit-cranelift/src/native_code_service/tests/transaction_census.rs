//! Untimed real-workload observations under the ordinary selected policy.
//!
//! The existing minimal test runtime identity differs from the CLI bundle.
//! This records dynamic evidence, not release performance or CLI identity.

use super::*;
use dreamvm_native_code::{
    NativeBoundaryProbe, NativeBoundarySelector, NativeFunctionIdentity, NativeFunctionRole,
    NativeSourceLocation, SharedNativeDefinitionIdentity,
};
use dreamvm_sched::{
    RunResult, SchedulerExitReason, SelectedNativeServiceBackendFactory,
    SelectedNativeServiceConstruction, SelectedNativeServiceFactory,
};
use erly_etf::Term;

/// Delegate the production construction unchanged and observe its existing owner.
struct ObservedFactory(Arc<Mutex<Option<Weak<NativeCodeService>>>>);

impl SelectedNativeServiceBackendFactory for ObservedFactory {
    fn build(&self, plan: VmNativeTextPlan) -> SelectedNativeServiceConstruction {
        let (construction, service) = execution_word_invocation::build_selected(plan);
        assert!(lock(&self.0).replace(service).is_none());
        construction
    }
}

fn source(module: &DreamModule) -> RawBeamSha256 {
    match module.metadata.source_identity {
        BeamSourceIdentity::RawBeam(source) => source,
        BeamSourceIdentity::Synthetic => panic!("the workload must retain its BEAM source"),
    }
}

fn cold_policy(policy: ColdEntryPolicy) -> &'static str {
    match policy {
        ColdEntryPolicy::Observing => "observing",
        ColdEntryPolicy::UnsupportedHead => "unsupported-head",
        ColdEntryPolicy::Pending => "pending",
        ColdEntryPolicy::InterpreterOnly => "interpreter-only",
        ColdEntryPolicy::NoDefinitions => "no-definitions",
    }
}

fn ping_callsite(module: &DreamModule) -> NativeBoundarySelector {
    let head = module
        .functions
        .iter()
        .find(|function| {
            function.arity == 2
                && module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "loop")
        })
        .expect("the real transaction loop exists");
    let offset = module
        .instructions
        .iter()
        .enumerate()
        .find_map(|(ip, instruction)| {
            (module.function_at_ip(ip) == Some(head)
                && matches!(instruction, dreamvm_ir::Instruction::CallExt { dest, .. }
                if module.atom(dest.module).is_some_and(|name| name.as_str() == "g1_counter")
                    && module.atom(dest.function).is_some_and(|name| name.as_str() == "increment")
                    && dest.arity == 1))
            .then_some(ip)
        })
        .expect("the real increment callsite exists");
    NativeBoundarySelector::new(
        SharedNativeDefinitionIdentity::new(
            module.metadata.source_identity,
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::Entry),
        ),
        NativeSourceLocation::BeamInstruction {
            offset: offset as u64,
        },
        "g1_counter",
        "increment",
        1,
    )
}

#[test]
#[ignore = "untimed native transaction diagnostic; run explicitly"]
fn default_policy_native_transaction_census() {
    assert!(
        !cfg!(feature = "scoped-term-control-jit"),
        "observe the default product"
    );
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let mut paths = otp.ebin_dirs().expect("pinned OTP ebin directories");
    let fixture_path = dreamvm_test_fixtures::fixture_path("ring");
    paths.insert(
        0,
        fixture_path.parent().expect("fixture directory").to_owned(),
    );
    let gen_path = paths
        .iter()
        .map(|path| path.join("gen.beam"))
        .find(|path| path.is_file())
        .expect("pinned gen module");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();

    // Each run starts a fresh VM and performs the actual transaction once.
    // The repeated ping workload is observed once per source identity because
    // the existing invocation observer intentionally selects only one source.
    for (driver, watched, function, arity, args, expected) in [
        (
            "ring",
            "ring",
            "loop",
            3,
            vec![Term::Integer(4), Term::Integer(128)],
            32,
        ),
        (
            "ping_pong_bench",
            "ping_pong_bench",
            "loop",
            2,
            vec![Term::Integer(32)],
            32,
        ),
        (
            "ping_pong_bench",
            "g1_counter",
            "handle_call",
            3,
            vec![Term::Integer(32)],
            32,
        ),
        (
            "ping_pong_bench",
            "gen",
            "do_call",
            4,
            vec![Term::Integer(32)],
            32,
        ),
        ("fib", "fib", "fib", 1, vec![Term::Integer(24)], 46368),
    ] {
        let bifs = dreamvm::build_bif_table();
        let watched_module = if watched == "gen" {
            let repr = parse_beam(&std::fs::read(&gen_path).unwrap()).unwrap();
            Arc::new(lower(&repr, &bifs).unwrap())
        } else {
            lowered_fixture_module(watched, &bifs)
        };
        let source = source(&watched_module);
        let head_ip = watched_module
            .resolve_function(&Atom::known(function), arity)
            .expect("original watched function exists");
        let probe = if watched == "ping_pong_bench" {
            Some(NativeBoundaryProbe::install(ping_callsite(&watched_module)).unwrap())
        } else {
            None
        };
        let identity = RuntimeIdentity {
            otp_release: dreamvm_interp::pinned_otp_version().to_owned(),
            runtime_profile: "minimal".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: Fingerprint::new(*bifs.abi_fingerprint().unwrap().as_bytes()),
        };
        let input = VmNativeTextPlanExpectation::new(identity, BTreeSet::new()).bind_runtime(
            dreamvm_interp::pinned_otp_version(),
            "minimal",
            BTreeMap::new(),
        );
        let retained = Arc::new(Mutex::new(None));
        let mut vm = dreamvm::Vm::new();
        vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(paths.clone()));
        vm.configure_native_code_service(
            input,
            SelectedNativeServiceFactory::new(ObservedFactory(Arc::clone(&retained))),
        );
        let mut scheduler = vm.build_persistent_scheduler().expect("real scheduler");
        let driver_module = scheduler
            .activate_portable_module(lowered_fixture_module(driver, &bifs))
            .unwrap();
        let entry_function = scheduler
            .atom_table()
            .intern(if driver == "fib" { "fib" } else { "run" })
            .unwrap();
        let entry = scheduler
            .prepare_selected_direct_entry(entry_function, &args)
            .unwrap();
        let pid = scheduler
            .try_spawn_activated_boot_driver(driver_module, entry)
            .unwrap();
        let service = lock(&retained)
            .as_ref()
            .and_then(Weak::upgrade)
            .expect("original service");
        let before = service.snapshot();
        let cold_before = {
            let state = lock(&service.inner.state);
            state
                .cold_entries
                .iter()
                .flatten()
                .filter(|row| row.source == source && row.entry_ip == head_ip && row.arity == arity)
                .map(|row| (row.count, cold_policy(row.policy)))
                .collect::<Vec<_>>()
        };
        execution_word_invocation::observation::begin(source, 256);
        execution_word_invocation::deep_external_observation::begin([source, source]);
        let mut actual = None;
        for _ in 0..250_000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    actual = Some(dreamvm_etf::owned_to_etf(value).unwrap());
                    break;
                }
                RunResult::Exception(owner, error) => panic!("{owner:?}: {error:?}"),
                RunResult::Drained => std::thread::yield_now(),
                _ => {}
            }
        }
        let actual = match actual {
            Some(Term::SmallInteger(value)) => i32::from(value),
            Some(Term::Integer(value)) => value,
            other => panic!("the original workload must return an integer: {other:?}"),
        };
        assert_eq!(actual, expected, "the original workload completes");
        let invocations = execution_word_invocation::observation::snapshot();
        let nominations = execution_word_invocation::deep_external_observation::finish();
        let after = service.snapshot();
        let cold = {
            let state = lock(&service.inner.state);
            state
                .cold_entries
                .iter()
                .flatten()
                .filter(|row| row.source == source && row.entry_ip == head_ip && row.arity == arity)
                .map(|row| (row.count, cold_policy(row.policy)))
                .collect::<Vec<_>>()
        };
        let head_status = scheduler
            .code_server()
            .admit_current_module(&Atom::known(watched))
            .map(|callable| {
                let module = callable.module().module();
                assert_eq!(
                    module.metadata.source_identity,
                    watched_module.metadata.source_identity
                );
                (
                    module.jit_skip_get(head_ip),
                    service.integer_entry_ready(&callable, head_ip, arity),
                )
            });
        if watched == "fib" {
            assert!(
                nominations.integer_nominations > 0,
                "control reached natural nomination policy check"
            );
        }
        // Service values are momentary because a native build may still run.
        let service_before = (
            before.counters.requests,
            before.counters.build_successes,
            before.counters.build_rejections,
            before.building_entries,
            before.owned_entries,
        );
        let service_after = (
            after.counters.requests,
            after.counters.build_successes,
            after.counters.build_rejections,
            after.building_entries,
            after.owned_entries,
        );
        eprintln!(
            "{watched}:{function}/{arity} source_native_calls={} source_native_resumes={} source_scoped_entries={} source_quiet_refills={} source_nomination_policy_checks={} source_external_control_resumes={} head_cold_before={cold_before:?} head_cold_after_momentary={cold:?} head_status_skip_ready_momentary={head_status:?} vm_service_requests_successes_rejections_building_owned_before={service_before:?} vm_service_requests_successes_rejections_building_owned_after_momentary={service_after:?}",
            invocations.calls,
            invocations.resumes,
            invocations.scoped_entries,
            invocations.quiet_refills,
            nominations.integer_nominations,
            nominations.resumed,
        );
        if let Some(probe) = probe {
            eprintln!(
                "ping loop increment interpreter_callsite_hits={}",
                probe.snapshot().interpreter_callsite_hits
            );
        }
    }
}
