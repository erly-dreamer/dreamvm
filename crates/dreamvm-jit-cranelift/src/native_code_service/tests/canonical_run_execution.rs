//! Real callback and linked child under the direct canonical run feature.

use super::*;
use crate::execution_word_lowering::canonical_run_invocation::observation;
use dreamvm_sched::{
    RunResult, SchedulerExitReason, SelectedNativeServiceBackendFactory,
    SelectedNativeServiceConstruction, SelectedNativeServiceFactory,
};
use erly_etf::Term;

struct ObservedFactory(Arc<Mutex<Option<Weak<NativeCodeService>>>>);
impl SelectedNativeServiceBackendFactory for ObservedFactory {
    fn build(&self, plan: VmNativeTextPlan) -> SelectedNativeServiceConstruction {
        let (construction, service) = execution_word_invocation::build_selected(plan);
        *lock(&self.0) = Some(service);
        construction
    }
}

fn run_fixture(force_minor: bool) {
    let steps = if force_minor { 2000 } else { 7 };
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let mut paths = otp.ebin_dirs().expect("OTP ebin");
    let fixture = dreamvm_test_fixtures::fixture_path("native_canonical_run");
    let fixture_dir = fixture.parent().expect("fixture directory");
    paths.insert(0, fixture_dir.to_owned());
    let oracle = std::process::Command::new("timeout")
        .arg("30s")
        .arg(otp.root().join("bin/erl"))
        .args(["+S", "1:1", "-noshell", "-pz"])
        .arg(fixture_dir)
        .arg("-eval")
        .arg(format!(
            "io:format(\"~w\", [native_canonical_run:run(10,{steps})]), halt()."
        ))
        .output()
        .expect("OTP oracle starts");
    assert!(
        oracle.status.success(),
        "OTP oracle failed: {}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    assert_eq!(
        oracle.stdout,
        format!("{{{{11,[12,13]}},{steps}}}").as_bytes()
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let _entered = runtime.enter();
    let bifs = dreamvm::build_bif_table();
    let module = lowered_fixture_module("native_canonical_run", &bifs);
    let find_function = |name: &str, arity: u32| {
        module
            .functions
            .iter()
            .find(|function| {
                function.arity == arity
                    && module
                        .atom(function.name)
                        .is_some_and(|atom| atom.as_str() == name)
            })
            .expect("fixture function")
    };
    let child_plan =
        dreamvm_native_statepoint::prepare_transaction_plan(&module, find_function("child", 1))
            .expect("child source plan");
    let parent_fingerprint = *dreamvm_native_statepoint::prepare_transaction_plan(
        &module,
        find_function("handle_call", 3),
    )
    .expect("callback source plan")
    .fingerprint();
    let child_fingerprint = *child_plan.fingerprint();
    let loop_fingerprint = *dreamvm_native_statepoint::prepare_transaction_plan(
        &module,
        find_function("child_loop", 2),
    )
    .expect("child loop source plan")
    .fingerprint();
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
    let slot = Arc::new(Mutex::new(None));
    let mut vm = dreamvm::Vm::new();
    vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(paths));
    vm.configure_native_code_service(
        input,
        SelectedNativeServiceFactory::new(ObservedFactory(Arc::clone(&slot))),
    );
    let mut scheduler = vm.build_persistent_scheduler().expect("real scheduler");
    let service = lock(&slot)
        .as_ref()
        .and_then(Weak::upgrade)
        .expect("native service");
    let declaration = service
        .inner
        .plan
        .limits()
        .artifact()
        .prebuild_declaration();
    for (name, arity) in [("handle_call", 3), ("child", 1), ("child_loop", 2)] {
        let function = find_function(name, arity);
        let ip = *module
            .label_offsets
            .get(&function.entry)
            .expect("function entry");
        match service.request_canonical_run_head(&module, ip, arity, &bifs, declaration) {
            NativeTextRequest::Owned => {}
            NativeTextRequest::Pending(waiter) => assert_eq!(
                await_terminal(&waiter),
                NativeTextTerminal::Owned,
                "{name} artifact"
            ),
            NativeTextRequest::Bypass(reason) => panic!("{name} artifact refused: {reason:?}"),
        }
    }
    drop(service);
    let source_module = Arc::clone(&module);
    let owner = scheduler
        .activate_portable_module(module)
        .expect("fixture activation");
    let run = scheduler.atom_table().intern("run").expect("run atom");
    let entry = scheduler
        .prepare_selected_direct_entry(run, &[Term::Integer(10), Term::Integer(steps)])
        .expect("entry");
    let pid = scheduler
        .try_spawn_activated_boot_driver(owner, entry)
        .expect("driver");
    observation::begin(parent_fingerprint, child_fingerprint, loop_fingerprint);
    dreamvm_gc::reset_gc_observation();
    if force_minor {
        observation::force_minor_once();
    }
    let mut forced_slot_end = false;
    let mut forced_minor_completed = false;
    let mut forced_gc_observation = None;
    let mut forced_run = None;
    let mut forced_pressure_after_slot = None;
    let result = (0..1_000_000)
        .find_map(|_| {
            let was_forced = observation::snapshot().forced_minor;
            let run = scheduler.run_one();
            if !was_forced && observation::snapshot().forced_minor {
                let child_pid = observation::child_pid().expect("forced child identity");
                forced_slot_end = matches!(&run, RunResult::Yielded(owner) if owner == &child_pid);
                let gc = dreamvm_gc::take_gc_observation();
                forced_minor_completed = gc.minor_passes > 0;
                forced_gc_observation = Some(gc);
                forced_run = Some(format!("{run:?}"));
                forced_pressure_after_slot = Some(dreamvm_gc::young_alloc_pressure());
            }
            match run {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    Some(dreamvm_etf::owned_to_etf(value).expect("result"))
                }
                RunResult::Exception(owner, error) => panic!("{owner:?}: {error:?}"),
                RunResult::Drained => {
                    std::thread::yield_now();
                    None
                }
                _ => None,
            }
        })
        .expect("fixture completes");
    let Term::Tuple(ref result) = result else {
        panic!("fixture returns a tuple")
    };
    assert_eq!(result.len(), 2);
    assert!(
        matches!(result[1], Term::Integer(value) if value == steps)
            || matches!(result[1], Term::SmallInteger(value) if i32::from(value) == steps)
    );
    let Term::Tuple(ref held) = result[0] else {
        panic!("held value is a tuple")
    };
    assert_eq!(held.len(), 2);
    assert!(matches!(
        held[0],
        Term::Integer(11) | Term::SmallInteger(11)
    ));
    let Term::List {
        ref elements,
        ref tail,
    } = held[1]
    else {
        panic!("held value contains a list")
    };
    assert_eq!(elements.len(), 2);
    assert!(matches!(
        elements[0],
        Term::Integer(12) | Term::SmallInteger(12)
    ));
    assert!(matches!(
        elements[1],
        Term::Integer(13) | Term::SmallInteger(13)
    ));
    assert!(matches!(**tail, Term::Nil));
    let counts = observation::snapshot();
    if force_minor {
        assert!(
            counts.forced_minor,
            "the actual linked child reached the forced pressure boundary: {counts:?}"
        );
        assert_eq!(
            counts.root_inventory,
            Some((0, 1, 0, false, true)),
            "the Young tuple has exactly one canonical Y root and no retained workspace"
        );
        assert!(
            forced_slot_end,
            "the exact child pressure ended its scheduler slot"
        );
        assert!(
            forced_minor_completed,
            "the actual child slot completed a Minor pass: gc={forced_gc_observation:?}, run={forced_run:?}, pressure_after_slot={forced_pressure_after_slot:?}, counts={counts:?}"
        );
    }
    let before = counts
        .parent_before_source
        .and_then(|ip| source_module.instructions.get(ip as usize));
    let last = counts
        .parent_last_before_source
        .and_then(|ip| source_module.instructions.get(ip as usize));
    assert!(
        counts.linked_child_steps > 0,
        "the actual child executes under a waiting machine caller: {counts:?}, first parent refusal: {before:?}, last: {last:?}"
    );
    if !force_minor {
        assert!(
            counts.pair_completed > 0 && counts.pair_escapes == 0,
            "the exact parent-child call completes without a machine-boundary escape: {counts:?}"
        );
        assert!(
            counts.restored_calls > 0,
            "the real canonical caller frame is restored: {counts:?}"
        );
        assert!(
            counts.tail_transfers > 0,
            "the actual child crosses its canonical tail edge: {counts:?}"
        );
    }
}

#[test]
fn real_callback_enters_linked_child_and_restores_caller() {
    run_fixture(false);
}

#[test]
fn real_linked_child_preserves_only_parent_y_across_minor_and_slot_end() {
    run_fixture(true);
}

#[test]
fn verifier_snapshot_is_charged_to_the_real_product_transient_limit() {
    use crate::compiler::canonical_run_text_provider::PreparedCanonicalRunTextArtifactBuild;
    let bifs = dreamvm::build_bif_table();
    let module = lowered_fixture_module("g1_counter", &bifs);
    let head = module
        .functions
        .iter()
        .find(|function| {
            function.arity == 3
                && module
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == "handle_call")
        })
        .expect("counter callback");
    let plan = production_plan(&bifs);
    let limits = plan.limits();
    let declaration = limits.artifact().prebuild_declaration();
    let prepare = || {
        PreparedCanonicalRunTextArtifactBuild::prepare(
            &module,
            head,
            &bifs,
            plan.runtime().clone(),
            declaration.metadata_bytes().get(),
        )
        .expect("real callback source")
    };
    let verification_bytes = prepare()
        .emit(declaration.object_bytes().get() as usize)
        .expect("verified callback object")
        .verification_bytes;
    assert!(verification_bytes > 0);
    let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
        panic!("fixture has a real source identity");
    };
    let service = NativeCodeService::new_with_limits(Arc::clone(&plan), limits);
    let (product, _) = build_product(
        WorkerBuild::CanonicalRunProduction {
            source,
            prepared: prepare(),
        },
        declaration,
        &Arc::downgrade(&service.inner),
        source,
    )
    .expect("real selected callback product");
    let actual = product.actual;
    let uncharged = actual
        .transient_build_bytes
        .checked_sub(verification_bytes)
        .expect("the product includes the verifier allocation");
    assert!(uncharged >= actual.object_bytes);
    let tight = VmNativeTextArtifactLimits::new(
        NonZeroU64::new(actual.object_bytes).unwrap(),
        declaration.text_mapped_bytes(),
        declaration.material_mapped_bytes(),
        declaration.metadata_bytes(),
        declaration.retained_requested_bytes(),
        NonZeroU64::new(uncharged).unwrap(),
    )
    .expect("coherent transient limit")
    .prebuild_declaration();
    assert!(actual_fits(
        tight,
        BuildActual {
            transient_build_bytes: uncharged,
            ..actual
        }
    ));
    assert!(
        !actual_fits(tight, actual),
        "the real verifier allocation exceeds the declared transient limit"
    );
}
