//! Actual selected bitstring conversion retries lower normalization and
//! destination inventory refusals on its original scheduler continuation.
//! The typed unaligned argument is constructed here; this is not an OTP oracle.

use super::*;
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifStep, YieldingBuildTarget, YieldingResumeContext,
    YieldingResumeDestination, YieldingResumeFailure, YieldingResumeTerminal, YieldingRootId,
};

const ALIAS: &str = "dream_bitstring_window_native";
const LEN: usize = 4097;

thread_local! {
    static PROBE: std::cell::Cell<(bool, usize, usize)> = const {
        std::cell::Cell::new((false, 0, 0))
    };
}
thread_local! {
    static ACC: std::cell::Cell<Option<YieldingRootId>> = const { std::cell::Cell::new(None) };
    static WINDOW: std::cell::Cell<Option<(YieldingRootId, usize, usize)>> = const { std::cell::Cell::new(None) };
}
struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        PROBE.with(|probe| probe.set((false, 0, 0)));
        yielding_plan_refusal::reset();
        ACC.with(|acc| acc.set(None));
        WINDOW.with(|window| window.set(None));
    }
}

pub(super) fn targets_window(destination: &RunningYieldingResumeDestination<'_, '_>) -> bool {
    PROBE.with(|probe| probe.get().0)
        && destination
            .task
            .interp
            .resident_yielding_bif_origin()
            .and_then(|(bif, _)| {
                destination
                    .task
                    .interp
                    .bif_table
                    .as_deref()?
                    .entry_view(bif)
            })
            .is_some_and(|entry| {
                entry.module == ALIAS
                    && entry.function == "bitstring_to_list"
                    && entry.arity == 1
                    && entry.native_impl == "dreamvm-bif-erlang"
            })
}

pub(super) fn observe_plan(
    destination: &RunningYieldingResumeDestination<'_, '_>,
    roots: &[YieldingRootId],
    target: YieldingBuildTarget,
) {
    if !targets_window(destination) {
        return;
    }
    assert_eq!(roots.len(), 1);
    assert_eq!(target, YieldingBuildTarget::Retained(roots[0]));
    ACC.with(|acc| {
        if let Some(original) = acc.get() {
            assert_eq!(original, roots[0]);
        }
        acc.set(Some(roots[0]));
    });
}

pub(super) fn observe_window(
    destination: &RunningYieldingResumeDestination<'_, '_>,
    root: YieldingRootId,
    start: usize,
    len: usize,
) {
    if !targets_window(destination) {
        return;
    }
    WINDOW.with(|window| {
        if let Some((original, _, _)) = window.get() {
            assert_eq!(original, root);
        }
        window.set(Some((root, start, len)));
    });
}

fn roots_snapshot(
    destination: &mut RunningYieldingResumeDestination<'_, '_>,
) -> (u64, u64, usize, u64, u64) {
    let source_id = WINDOW.with(|window| window.get().unwrap().0);
    let accumulator = ACC.with(|acc| acc.get().unwrap());
    let source = destination
        .etf_iovec_binary_source(source_id)
        .unwrap()
        .unwrap();
    (
        destination.root_hash(source_id).unwrap(),
        destination.root_hash(accumulator).unwrap(),
        destination
            .task
            .interp
            .optional_resident_yielding_root_storage_extent(),
        source.bit_position(),
        source.bit_end(),
    )
}

pub(super) fn resume_observing_refusal(
    continuation: &mut dyn YieldingBifContinuation,
    destination: &mut RunningYieldingResumeDestination<'_, '_>,
) -> (
    Result<YieldingBifStep, YieldingResumeFailure>,
    YieldingResumeTerminal,
) {
    let address = core::ptr::from_mut(continuation).cast::<()>() as usize;
    let attempt = PROBE.with(|probe| {
        let (active, attempts, original_address) = probe.get();
        assert!(
            active && attempts < 4,
            "exactly four original continuation slices"
        );
        if attempts != 0 {
            assert_eq!(address, original_address);
        }
        probe.set((active, attempts + 1, address));
        attempts + 1
    });
    let roots = destination
        .task
        .interp
        .resident_yielding_bif_origin()
        .unwrap()
        .1
        .to_vec();
    assert_eq!(
        roots.len(),
        1,
        "original argument is distinct from the two provider seeds"
    );
    let before = (attempt != 1).then(|| roots_snapshot(destination));
    if attempt == 3 {
        yielding_plan_refusal::arm();
    }
    let ((step, terminal), hits) = if attempt == 2 {
        dreamvm_term::with_binary_window_normalization_allocation_failure(|| {
            let mut context = YieldingResumeContext::new(destination);
            let step = continuation.resume(&mut context);
            (step, context.into_terminal())
        })
    } else {
        let mut context = YieldingResumeContext::new(destination);
        let step = continuation.resume(&mut context);
        ((step, context.into_terminal()), 0)
    };
    match attempt {
        1 => {
            assert!(
                matches!(&step, Ok(YieldingBifStep::Yielded { reductions }) if *reductions > 0)
            );
            assert!(matches!(&terminal, YieldingResumeTerminal::Active));
            assert!(
                ACC.with(|acc| acc.get().is_some()),
                "first real accumulator installed"
            );
            assert_eq!(
                WINDOW.with(|window| window.get().map(|(_, start, len)| (start, len))),
                Some((1, 4096))
            );
        }
        2 | 3 => {
            assert_eq!(
                WINDOW.with(|window| window.get().map(|(_, start, len)| (start, len))),
                Some((0, 1))
            );
            assert_eq!(
                hits,
                usize::from(attempt == 2),
                "actual lower normalization reserve refused"
            );
            assert!(matches!(
                &step,
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            ));
            assert!(matches!(&terminal, YieldingResumeTerminal::Active));
            assert_eq!(
                Some(roots_snapshot(destination)),
                before,
                "source, cursor, accumulator and root extent unchanged"
            );
            assert_eq!(
                destination
                    .task
                    .interp
                    .resident_yielding_bif_origin()
                    .unwrap()
                    .1,
                roots
            );
            if attempt == 3 {
                assert_eq!(yielding_plan_refusal::snapshot(), (false, 1));
            }
        }
        4 => {
            assert!(
                matches!(&step, Ok(YieldingBifStep::Complete { reductions }) if *reductions > 0)
            );
            assert!(matches!(&terminal, YieldingResumeTerminal::Returned));
            PROBE.with(|probe| probe.set((false, attempt, address)));
        }
        _ => unreachable!(),
    }
    (step, terminal)
}

fn argument(scheduler: &crate::Scheduler, plan: PreparedTermBuildPlan) -> OwnedTerm {
    let environment = scheduler.arc_environment();
    let lease = environment.acquire_scheduler_term_lease().unwrap();
    let (argument, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        &lease,
        plan,
        |atom: erly_symbols::Atom| scheduler.atom_table().intern(atom.as_str()),
    )
    .unwrap();
    assert!(!incident);
    argument
}

#[test]
#[ignore = "run `cargo test -p dreamvm-sched --features test-observability --lib process_kernel::bitstring_window_tests::actual_bitstring_window_retries_normalization_and_destination_refusals -- --ignored --exact`"]
fn actual_bitstring_window_retries_normalization_and_destination_refusals() {
    let _reset = Reset;
    yielding_plan_refusal::reset();
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    let original = *bifs
        .entry(bifs.lookup("erlang", "bitstring_to_list", 1).unwrap())
        .unwrap();
    bifs.extend_entries([dreamvm_bif_traits::BifRegistration {
        module: ALIAS,
        ..original
    }]);
    bifs.extend_process_bif_resolver();
    let mut scheduler =
        crate::Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap();
    let parsed =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fun_call_test")).unwrap();
    let module =
        dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
    // Independent bytes, packed with a leading bit; range construction below
    // retains the same original lease with its physical non-byte alignment.
    let expected: Vec<u8> = (0..LEN).map(|i| (i % 251) as u8).collect();
    let mut backing = vec![0_u8; LEN + 1];
    for (i, byte) in expected.iter().copied().enumerate() {
        backing[i] |= byte >> 1;
        backing[i + 1] |= byte << 7;
    }
    let callable = argument(
        &scheduler,
        PreparedTermBuildPlan::build(0, |builder, _| {
            let callable = builder.external_fun(
                erly_symbols::Atom::known(ALIAS),
                erly_symbols::Atom::known("bitstring_to_list"),
                1,
            )?;
            builder.select_result(callable)
        })
        .unwrap(),
    );
    let environment = scheduler.arc_environment();
    let lease = environment.acquire_scheduler_term_lease().unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(backing))?;
        builder.select_result(binary)
    })
    .unwrap();
    let mut source = heap.with_term_scope(|mut scope| {
        let (built, _, _, incident) = scope
            .prepare_term_build(
                &lease,
                plan,
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap(),
                |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> {
                    unreachable!()
                },
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts();
        assert!(!incident);
        // Only the actual committed receipt supplies the source word. The
        // immediate placeholder is overwritten before any lexical projection.
        let mut source_root = dreamvm_term::execution_word_proof().small(0).unwrap();
        built.publish_into(&mut source_root);
        scope
            .with_term_ref(source_root, |term| {
                term.prepare_binary_match_source().unwrap().unwrap()
            })
            .unwrap()
    });
    assert!(source.set_bit_position(1));
    let range = source.get_binary((LEN * 8) as u64, false).unwrap();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let binary = builder.binary_match_value(&source, &range)?;
        let nil = builder.nil()?;
        let arguments = builder.cons(binary, nil)?;
        builder.select_result(arguments)
    })
    .unwrap();
    let (arguments, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        &lease,
        plan,
        |atom: erly_symbols::Atom| scheduler.atom_table().intern(atom.as_str()),
    )
    .unwrap();
    assert!(!incident);
    drop(heap);
    drop(lease);
    let pid = scheduler.spawn_activated_module(
        module,
        crate::EntryPoint {
            function: scheduler.atom_table().intern("apply_local").unwrap(),
            args: vec![callable, arguments],
        },
        dreamvm_process::SpawnOpts::default(),
    );
    PROBE.with(|probe| probe.set((true, 0, 0)));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut result = None;
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "selected conversion retirement"
        );
        match scheduler.run_one() {
            crate::RunResult::Exited(target, crate::SchedulerExitReason::Normal, value) => {
                assert_eq!(target, pid);
                assert!(result.is_none(), "one original completion");
                result = Some(dreamvm_etf::owned_to_etf(value).unwrap());
            }
            crate::RunResult::Exception(target, failure) => {
                panic!("conversion {target:?}: {failure:?}")
            }
            crate::RunResult::Exited(_, reason, _) => panic!("abnormal conversion: {reason:?}"),
            crate::RunResult::HaltRequested(_) | crate::RunResult::NodeTerminated(_) => {
                panic!("conversion stopped VM")
            }
            crate::RunResult::Drained => scheduler.park_for_io_public(1),
            _ => {}
        }
        let mut resident = false;
        scheduler
            .kernel
            .residents
            .visit_residents(|process| resident |= process.pid == pid);
        if result.is_some()
            && !resident
            && scheduler.kernel.pending_owner_exit_retry_len() == 0
            && scheduler.kernel.pending_resident_service_len() == 0
            && scheduler.kernel.pending_resident_action_len() == 0
        {
            break;
        }
    }
    assert!(!scheduler.kernel.contains_resident(&pid));
    assert!(!scheduler.kernel.state().live_set_handle().contains(&pid));
    assert_eq!(PROBE.with(|probe| probe.get().1), 4);
    assert_eq!(yielding_plan_refusal::snapshot(), (false, 1));
    let result = result.unwrap();
    let mut current = &result;
    let mut count = 0;
    loop {
        match current {
            erly_etf::Term::Nil => break,
            erly_etf::Term::List { elements, tail } => {
                for value in elements {
                    assert!(count < expected.len());
                    assert_eq!(value, &erly_etf::Term::SmallInteger(expected[count]));
                    count += 1;
                }
                current = tail;
            }
            _ => panic!("conversion returned improper list"),
        }
    }
    assert_eq!(count, expected.len());
}
