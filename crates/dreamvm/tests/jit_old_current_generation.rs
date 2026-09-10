//! Old and current module generations must not share a JIT body.
//!
//! The committed fixtures declare the same module and `version/0` MFA but
//! return different constants. Processes spawned before a reload retain the
//! old module, while processes spawned afterward run current code. Both sets
//! first execute after the reload, under one code-load epoch, and cross the JIT
//! hotness threshold. This is the exact collision an MFA-only cache key caused.

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::{ReprView, Term};

fn lower_fixture(_scheduler: &Scheduler, name: &str) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
        .unwrap_or_else(|error| panic!("parse {name}: {error}"));
    lower(&repr, &dreamvm::build_bif_table())
        .unwrap_or_else(|error| panic!("lower {name}: {error}"))
}

fn int_value(term: &Term) -> i64 {
    match term.view() {
        ReprView::Int(value) => value,
        other => panic!("expected integer result, got {other:?}"),
    }
}

#[test]
fn old_and_current_processes_use_their_exact_native_generation() {
    #[cfg(feature = "unsafe-jit")]
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    #[cfg(feature = "unsafe-jit")]
    let insertions_before = dreamvm_jit_cranelift::jit_cache_insertions();

    let mut scheduler = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    let old = lower_fixture(&scheduler, "delete_reload_target");
    let current = lower_fixture(&scheduler, "delete_reload_target_v2");
    let run = scheduler.atom_table().intern("run").expect("intern run");
    let identity_domain = scheduler.vm_identity_domain().clone();

    let old = scheduler
        .activate_portable_module(Arc::new(old))
        .expect("old portable generation activates");
    let mut expected: HashMap<(u32, u32), i64> = HashMap::new();
    for _ in 0..12 {
        let pid = scheduler.spawn_activated_module(
            Arc::clone(&old),
            EntryPoint {
                function: run.clone(),
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        let key = pid
            .local_parts(&identity_domain)
            .expect("an old-generation process belongs to this VM");
        expected.insert(key, 1);
    }

    // Reload before either generation runs. Old processes still own `old`,
    // while the live module table now names `current` for external dispatch.
    let current = scheduler
        .activate_portable_module(Arc::new(current))
        .expect("current portable generation activates");
    for _ in 0..12 {
        let pid = scheduler.spawn_activated_module(
            Arc::clone(&current),
            EntryPoint {
                function: run.clone(),
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        let key = pid
            .local_parts(&identity_domain)
            .expect("a current-generation process belongs to this VM");
        expected.insert(key, 2);
    }

    while !expected.is_empty() {
        match scheduler.run_one() {
            RunResult::Exited(pid, _, value) => {
                let key = pid
                    .local_parts(&identity_domain)
                    .expect("an exited process belongs to this VM");
                let wanted = expected.remove(&key).expect("known process exited");
                assert_eq!(
                    int_value(&value),
                    wanted,
                    "wrong module generation for {pid:?}"
                );
            }
            RunResult::Exception(pid, error) => panic!("{pid:?} raised: {error:?}"),
            RunResult::Drained => panic!("scheduler drained with live test processes"),
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            RunResult::HaltRequested(code) => panic!("node halted with status {code}"),
            #[cfg(feature = "term-heap-kernel-migration")]
            RunResult::ResidentActionWait(_) => scheduler.park_for_io_public(10),
            RunResult::Yielded(_) | RunResult::Waiting(_) | RunResult::ProcessCapacityWait(_) => {}
        }
    }

    #[cfg(feature = "unsafe-jit")]
    {
        let insertions_after = dreamvm_jit_cranelift::jit_cache_insertions();
        assert!(
            insertions_after >= insertions_before + 2,
            "both old and current version/0 bodies must have entered the exact-generation JIT cache; before={insertions_before}, after={insertions_after}",
        );
    }
}
