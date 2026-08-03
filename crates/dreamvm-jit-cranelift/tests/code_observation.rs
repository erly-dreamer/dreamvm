//! Current-mechanism JIT code observation at an isolated process boundary.

#![cfg(feature = "test-observability")]

use std::sync::{Arc, Mutex};

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets};
#[cfg(feature = "unsafe-jit")]
use dreamvm_jit_cranelift::leaf_jit_factory;
use dreamvm_jit_cranelift::{JitCodeObservation, JitCompiler};
use dreamvm_term::AtomIndex;
#[cfg(feature = "unsafe-jit")]
use dreamvm_term::Term;

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn test_module(name: &str) -> (DreamModule, AtomIndex) {
    let module = AtomIndex::pack(name.parse().expect("module atom"), 1, 0);
    let function = AtomIndex::pack("run".parse().expect("function atom"), 2, 0);
    let mut offsets = LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    (
        DreamModule::with_defaults(
            module.clone(),
            vec![FunctionIr {
                name: function.clone(),
                arity: 0,
                entry: Label(2),
            }],
            vec![
                Instruction::Label { n: 1 },
                Instruction::FuncInfo {
                    module,
                    function: function.clone(),
                    arity: 0,
                },
                Instruction::Label { n: 2 },
                Instruction::Return,
            ],
            offsets,
        ),
        function,
    )
}

#[test]
fn observer_counts_exact_emitted_text_and_compiler_lifetime() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let observation = JitCodeObservation::install().expect("observation slot");
    let (module, function) = test_module("observed_compile");
    let compiler = {
        let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("JIT compiler");
        compiler
            .compile_function(&module, function, 0)
            .expect("simple return compiles");
        let snapshot = observation.snapshot();
        assert_eq!(snapshot.direct_compilers_created, 1);
        assert_eq!(snapshot.direct_compile_jobs_started, 1);
        assert_eq!(snapshot.compile_jobs_succeeded, 1);
        assert!(snapshot.emitted_definitions > 0);
        assert!(snapshot.emitted_text_bytes > 0);
        assert_eq!(
            snapshot.emitted_definitions,
            snapshot.compiler_retained_definitions
        );
        assert_eq!(
            snapshot.emitted_text_bytes,
            snapshot.compiler_retained_text_bytes
        );
        assert_eq!(snapshot.sources.len(), 1);
        assert_eq!(snapshot.sources[0].jobs_succeeded, 1);
        compiler
    };
    drop(compiler);
    let snapshot = observation.snapshot();
    assert_eq!(snapshot.live_compilers, 0);
    assert_eq!(snapshot.compiler_retained_definitions, 0);
    assert_eq!(
        snapshot.compiler_reclaimed_definitions,
        snapshot.emitted_definitions
    );
    assert_eq!(
        snapshot.compiler_reclaimed_text_bytes,
        snapshot.emitted_text_bytes
    );
}

#[test]
fn stopped_reset_preserves_live_compiler_and_binding_gauges() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let observation = JitCodeObservation::install().expect("observation slot");
    let (module, function) = test_module("observed_reset");
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("JIT compiler");
    let compiled = compiler
        .compile_function(&module, function, 0)
        .expect("simple return compiles");

    observation.reset();
    let snapshot = observation.snapshot();
    assert_eq!(snapshot.direct_compilers_created, 0);
    assert_eq!(snapshot.binding_groups_created, 0);
    assert_eq!(snapshot.emitted_definitions, 0);
    assert_eq!(snapshot.live_compilers, 1);
    assert!(snapshot.compiler_retained_definitions > 0);
    assert!(snapshot.compiler_retained_text_bytes > 0);
    assert!(snapshot.live_binding_groups > 0);
    assert!(snapshot.live_binding_contexts > 0);

    drop(compiled);
    drop(compiler);
    let snapshot = observation.snapshot();
    assert_eq!(snapshot.live_binding_groups, 0);
    assert_eq!(snapshot.live_compilers, 0);
    assert!(snapshot.binding_groups_reclaimed > 0);
    assert_eq!(snapshot.compilers_dropped, 1);
}

#[cfg(feature = "unsafe-jit")]
#[test]
fn scheduler_hooks_report_duplicate_source_work_and_live_cache_ownership() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let observation = JitCodeObservation::install().expect("observation slot");
    let (module, function) = test_module("observed_scheduler_hook");
    let module = Arc::new(module);
    let bif_table = Arc::new(BifTable::new());
    let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
    let hooks = [leaf_jit_factory(), leaf_jit_factory()];
    let mut x_regs = vec![Term::nil(); 1024];

    for hook in &hooks {
        for call in 0..8 {
            let mut fcalls = 4_000;
            let outcome = hook.try_call(
                module.as_ref(),
                &function,
                0,
                &mut x_regs,
                &bif_table,
                &mut fcalls,
                false,
                Some(&module),
                &epoch,
                None,
            );
            if call < 7 {
                assert!(matches!(
                    outcome,
                    dreamvm_interp::LeafJitOutcome::NotCompiled
                ));
            } else {
                assert!(matches!(
                    outcome,
                    dreamvm_interp::LeafJitOutcome::Ran(Ok(_))
                ));
            }
        }
    }

    let snapshot = observation.snapshot();
    assert_eq!(snapshot.scheduler_compilers_created, 2);
    assert_eq!(snapshot.cold_call_bypasses, 14);
    assert_eq!(snapshot.scheduler_compile_jobs_started, 2);
    assert_eq!(snapshot.compile_jobs_succeeded, 2);
    assert_eq!(snapshot.dynamic_cache_roots, 2);
    assert_eq!(snapshot.retired_cache_roots, 0);
    assert_eq!(snapshot.live_native_entry_bindings, 2);
    assert!(snapshot.live_binding_groups >= 2);
    assert_eq!(snapshot.scheduler_source_pairs, 2);
    assert_eq!(snapshot.cross_scheduler_duplicate_sources, 1);
    assert_eq!(snapshot.cross_scheduler_redundant_source_pairs, 1);

    drop(hooks);
    let snapshot = observation.snapshot();
    assert_eq!(snapshot.live_compilers, 0);
    assert_eq!(snapshot.live_native_entry_bindings, 0);
    assert_eq!(snapshot.live_binding_groups, 0);
    assert_eq!(snapshot.compiler_retained_text_bytes, 0);
}
