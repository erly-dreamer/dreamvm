//! Regression test for trace pattern reduction explosion and slow call execution.
//!
//! Verifies that:
//! 1. A background `{'_', '_', '_'}` local session does not cause reduction charges
//!    to scale quadratically across single-MFA `trace_pattern` updates.
//! 2. Untraced processes take the lock-free fast path in `selected_call_trace_is_idle`
//!    and `selected_native_local_call_requires_nomination`, executing rapidly even
//!    with the background wildcard session present and many patterns installed.
//! 3. `sessions_with_meta_patterns` and `sessions_with_patterns` counters correctly
//!    reflect active session patterns.

use std::sync::Arc;
use std::time::Instant;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_erlang::trace::{
    SelectedTraceCallPatternOptions, SelectedTraceCallPatternPreparation,
    SelectedTracePatternPublication, publish_selected_call_pattern_options_if_generation,
    selected_trace_pattern_generation,
};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_trace::registry::MfaKey;
use erly_etf::Term;
use erly_symbols::Atom;

#[allow(clippy::too_many_arguments)]
fn prepare_and_publish(
    vm: &dreamvm_bif_erlang::VmRegistries,
    generation: u64,
    session_id: u64,
    mfa: (Atom, Atom, u32),
    key: MfaKey,
    options: SelectedTraceCallPatternOptions,
    publication: SelectedTracePatternPublication,
    mut charge: impl FnMut(usize),
) -> u64 {
    let mut preparation = SelectedTraceCallPatternPreparation::default();
    assert!(
        preparation
            .resume(&[mfa], 64, |_| {})
            .expect("preparation failed")
    );
    let (next_gen, _) = publish_selected_call_pattern_options_if_generation(
        vm,
        generation,
        session_id,
        (key, options, None),
        &mut preparation,
        publication,
        &mut charge,
    )
    .unwrap_or_else(|_| panic!("conflict"));
    next_gen
}

#[test]
fn background_wildcard_session_avoids_reduction_explosion_on_updates() {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let sched = Scheduler::new(atom_table, bif_table).expect("scheduler");
    let vm = sched.vm_registries();

    // 1. Install background `{'_', '_', '_'}` local pattern in session 0.
    let generation = selected_trace_pattern_generation(&vm);
    let all_atom = Atom::known("$all$");
    let mut background_charge = 0;
    let next_generation = prepare_and_publish(
        &vm,
        generation,
        0,
        (all_atom.clone(), all_atom.clone(), u32::MAX),
        MfaKey {
            module: "$all$".to_string(),
            function: "$all$".to_string(),
            arity: u32::MAX,
        },
        SelectedTraceCallPatternOptions {
            local: true,
            ..Default::default()
        },
        SelectedTracePatternPublication::Enable,
        |c| background_charge += c,
    );

    assert!(background_charge > 0, "background pattern charges work");
    assert_eq!(
        vm.sessions_with_patterns
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        vm.sessions_with_meta_patterns
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );

    // 2. Perform 100 single-MFA updates and verify charges stay bounded and constant per call.
    let mut current_gen = next_generation;
    let mut expected_charge = None;
    let mod_atom = Atom::known("my_module");
    for i in 0..100 {
        let mut call_charge = 0;
        let fun_atom = Atom::known(format!("fun_{i}").as_str());
        current_gen = prepare_and_publish(
            &vm,
            current_gen,
            0,
            (mod_atom.clone(), fun_atom, 1),
            MfaKey {
                module: "my_module".to_string(),
                function: format!("fun_{i}"),
                arity: 1,
            },
            SelectedTraceCallPatternOptions {
                local: true,
                ..Default::default()
            },
            SelectedTracePatternPublication::Enable,
            |c| call_charge += c,
        );

        if let Some(expected) = expected_charge {
            assert_eq!(
                call_charge, expected,
                "each single-MFA update must charge a constant bounded amount, not scaling with registry size (got {call_charge} vs expected {expected} at iter {i})"
            );
        } else {
            expected_charge = Some(call_charge);
        }
    }

    assert_eq!(
        vm.sessions_with_patterns
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        vm.sessions_with_meta_patterns
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

#[test]
fn background_wildcard_session_does_not_slow_untraced_calls() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("trace_pattern_count");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table).expect("scheduler");

    for name in ["otp/erlang", "otp/erts_internal"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse dependency");
        let m = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower dependency");
        sched
            .activate_portable_module(Arc::new(m))
            .expect("activate dependency");
    }
    let activated = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate fixture");

    // Install background `{'_', '_', '_'}` local wildcard in session 0.
    let vm = sched.vm_registries();
    let generation = selected_trace_pattern_generation(&vm);
    let all_atom = Atom::known("$all$");
    let mut current_gen = prepare_and_publish(
        &vm,
        generation,
        0,
        (all_atom.clone(), all_atom.clone(), u32::MAX),
        MfaKey {
            module: "$all$".to_string(),
            function: "$all$".to_string(),
            arity: u32::MAX,
        },
        SelectedTraceCallPatternOptions {
            local: true,
            ..Default::default()
        },
        SelectedTracePatternPublication::Enable,
        |_| {},
    );

    // Also install 100 single-MFA patterns to simulate a populated pattern registry.
    let unrelated_mod = Atom::known("unrelated");
    for i in 0..100 {
        let item_fun = Atom::known(format!("item_{i}").as_str());
        current_gen = prepare_and_publish(
            &vm,
            current_gen,
            0,
            (unrelated_mod.clone(), item_fun, 1),
            MfaKey {
                module: "unrelated".to_string(),
                function: format!("item_{i}"),
                arity: 1,
            },
            SelectedTraceCallPatternOptions {
                local: true,
                ..Default::default()
            },
            SelectedTracePatternPublication::Enable,
            |_| {},
        );
    }

    // Spawn an untraced worker running run/0.
    // The worker process has trace_flags == 0, so it must take the lock-free fast path.
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let start = Instant::now();
    let entry = sched.spawn_activated_module(
        activated,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut result: Option<Term> = None;
    for _ in 0..1_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                result = Some(dreamvm_etf::owned_to_etf(value).expect("project owned counts"));
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("run/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("run/0 failed: {err:?}");
            }
            RunResult::Drained => {
                sched.park_for_io_public(1);
            }
            _ => {}
        }
    }

    let value = result.expect("run/0 must complete");
    assert!(
        matches!(value, Term::Tuple(_)),
        "run/0 must return counts tuple"
    );
    assert!(
        start.elapsed().as_secs() < 5,
        "untraced worker calls must execute quickly without lock contention"
    );
}
