//! Source guards for exact-owner JIT material binding.

fn section<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    source
        .split(start)
        .nth(1)
        .and_then(|tail| tail.split(end).next())
        .expect("the guarded production section remains present")
}

#[test]
fn compile_execute_and_frame_paths_retain_the_exact_activated_owner() {
    let compiler = include_str!("../src/compiler.rs");
    let frame = include_str!("../src/frame.rs");
    let compile = section(
        compiler,
        "pub fn compile_function(",
        "pub fn compile_function_with_diagnostics(",
    );
    let execute = section(
        compiler,
        "pub fn run_or_interpret(",
        "impl LeafJitHook for CraneliftLeafJit",
    );

    for body in [compile, execute] {
        assert!(body.contains("owner: &Arc<ActivatedExecutionModule>"));
        assert!(body.contains("let module = owner.module();"));
    }
    assert!(execute.contains("compiler.compile_function(owner"));
    assert!(execute.contains("call_function(owner"));
    assert!(frame.contains("*const dreamvm_code_server::ActivatedExecutionModule"));
    assert!(!compiler.contains("ActivatedExecutionModule::new"));
    assert!(!compiler.contains("Arc::new(ActivatedExecutionModule"));
}

#[test]
fn portable_artifacts_retain_coordinates_without_value_or_owner_snapshots() {
    let material = include_str!("../src/artifact_material.rs");
    let native_manifest = include_str!("../../dreamvm-native-code/src/manifest.rs");
    let coordinate = section(
        material,
        "pub(crate) fn module_value_coordinate(",
        "pub(crate) fn module_select_cases(",
    );
    let cases = section(
        material,
        "pub(crate) fn module_select_cases(",
        "pub(crate) fn operand_encoding(",
    );

    assert!(native_manifest.contains("ModuleValueCoordinate = 5"));
    assert!(native_manifest.contains("ModuleSelectCases = 6"));
    for body in [coordinate, cases] {
        assert!(body.contains("module: &DreamModule"));
        assert!(!body.contains("OffHeapTerm"));
        assert!(!body.contains("ActivatedExecutionModule"));
    }
    assert!(coordinate.contains("ForeignModuleValueCoordinate"));
    assert!(cases.contains("encode_module_value(module"));
    assert!(material.contains("fn encode_module_value("));
    assert!(
        material.contains(".ok_or(ArtifactMaterialEncodingError::ForeignModuleValueCoordinate)")
    );
    assert!(material.contains("DecodedArtifactModuleValue::Image"));
    assert!(material.contains("DecodedArtifactModuleValue::Atom"));
}

#[test]
fn online_binding_reserves_and_resolves_before_publication() {
    let context = include_str!("../src/context.rs");
    let compiler = include_str!("../src/compiler.rs");
    let catalog = include_str!("../src/static_catalog.rs");
    let binding = section(
        context,
        "pub(crate) fn bind_module_values(",
        "pub(crate) fn pin_encodings(",
    );

    assert!(binding.contains("owner: &ActivatedExecutionModule"));
    assert!(binding.contains("with_default_operand"));
    assert!(binding.contains("try_reserve_exact"));
    let reserve = binding
        .find("self.literals\n                .try_reserve_exact")
        .unwrap();
    let mutate = binding.find("self.literals.push").unwrap();
    assert!(reserve < mutate, "binding reserves before store mutation");
    let cases_reserve = binding
        .find("self.cases\n                .try_reserve_exact")
        .unwrap();
    let cases_mutate = binding.find("self.cases.push").unwrap();
    assert!(
        cases_reserve < cases_mutate,
        "case binding reserves before store mutation"
    );
    assert!(binding.contains("self.module_literals.clear();"));
    assert!(binding.contains("self.module_cases.clear();"));

    assert_eq!(
        compiler
            .matches("bind_materials(state.materials, owner)?")
            .count(),
        5
    );
    assert!(compiler.contains("bind_materials(body_state.materials, owner)?"));
    for (start, end) in [
        ("fn compile_process_one(", "fn compile_one_ext("),
        ("fn compile_one_ext(", "fn compile_scc("),
        ("fn compile_scc(", "fn fused_tail_cycle_admitted("),
        (
            "fn compile_fused_non_tail_direct_scc(",
            "fn compile_fused_non_tail_shared_scc(",
        ),
        (
            "fn compile_fused_non_tail_shared_scc(",
            "fn canonical_fused_body_identity(",
        ),
        ("fn compile_fused_tail_scc(", "fn fused_tail_body_inputs("),
    ] {
        let body = section(compiler, start, end);
        let bind = body.find("bind_materials(").expect("body binds materials");
        let binding = body
            .find("CodeBinding::batch")
            .expect("body constructs a code binding");
        let publication = body
            .find("publish_compiled")
            .expect("body publishes compiled code");
        assert!(bind < binding, "material binding precedes CodeBinding");
        assert!(binding < publication, "CodeBinding precedes publication");
    }
    assert!(catalog.contains("materialize_definition(artifact, *identity, owner)"));
    assert!(catalog.contains("store.bind_module_values(owner)"));
}

#[test]
fn retired_image_rejection_and_owning_fallbacks_cannot_reappear() {
    let compiler = include_str!("../src/compiler.rs");
    let portable_sources = [
        include_str!("../src/artifact_material.rs"),
        include_str!("../src/context.rs"),
        include_str!("../src/safe_artifact_loader.rs"),
        include_str!("../src/static_catalog.rs"),
    ];

    for retired in [
        "body_has_module_image",
        "reject_body_module_images",
        "ModuleValue::as_term",
    ] {
        assert!(!compiler.contains(retired));
    }
    for source in portable_sources {
        assert!(!source.contains("Vec<Box<OffHeapTerm>>"));
        assert!(!source.contains("Arc<DreamModule>"));
    }
}

#[test]
fn standalone_benchmarks_use_portable_coordinates_and_exact_activated_owners() {
    let benches = [
        include_str!("../benches/arith_jit.rs"),
        include_str!("../benches/live_jit.rs"),
        include_str!("../benches/s3a_region.rs"),
        include_str!("../benches/s3d_region.rs"),
        include_str!("../benches/s3d_budget_ab.rs"),
    ];
    let support = include_str!("../benches/support/mod.rs");

    for bench in benches {
        assert!(bench.contains("ActivatedExecutionModule"));
        assert!(!bench.contains("Arc<DreamModule>"));
        assert!(!bench.contains("std::sync::Arc<DreamModule>"));
    }
    assert!(support.contains("activate_default_direct"));
    assert!(support.contains("PortableModuleAtomImage::deduplicated"));
    assert!(!support.contains("ActivatedExecutionModule::new"));
}

#[test]
fn optional_observation_consumers_use_exact_activated_owners() {
    let consumers = [
        include_str!("code_observation.rs"),
        include_str!("native_boundary_observability.rs"),
        include_str!("register_storage_tournament.rs"),
        include_str!("../examples/bitmatch_walk_probe.rs"),
        include_str!("../examples/register_storage_tournament_packet.rs"),
    ];

    for consumer in consumers {
        assert!(!consumer.contains("Arc<DreamModule>"));
        assert!(!consumer.contains(".name.atom()"));
        assert!(
            consumer.contains("ActivatedExecutionModule") || consumer.contains("support::activate")
        );
    }
}

#[test]
fn lowering_selected_boundary_and_raw_execution_stay_fail_closed() {
    let compiler = include_str!("../src/compiler.rs");
    let context = include_str!("../src/context.rs");
    let dimensions = section(
        compiler,
        "fn current_static_artifact_dimensions(",
        "fn static_artifact_abi_requirements(",
    );
    let execute = section(compiler, "pub fn execute_jit(", "fn execute_jit_in_epoch(");

    assert!(dimensions.contains("ARTIFACT_MANIFEST_ENCODING_VERSION,\n            3,"));
    assert!(context.contains("return Err(MaterialBindingError::ResidentAuthorityUnavailable);"));
    assert!(execute.contains("registered_code_ctx_for_owner(code_ptr, owner.as_ref())"));
    assert!(execute.contains("return LeafJitOutcome::InterpreterOnly;"));
}
