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
thread_local! {
    static MATCH_CONTEXT_CURSOR: std::cell::Cell<Option<(u64, u64)>> = const {
        std::cell::Cell::new(None)
    };
}
thread_local! {
    static WINDOW_RESULT: std::cell::Cell<Option<(YieldingRootId, usize, usize, Option<bool>)>> =
        const { std::cell::Cell::new(None) };
}
struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        PROBE.with(|probe| probe.set((false, 0, 0)));
        yielding_plan_refusal::reset();
        ACC.with(|acc| acc.set(None));
        WINDOW.with(|window| window.set(None));
        MATCH_CONTEXT_CURSOR.with(|cursor| cursor.set(None));
        WINDOW_RESULT.with(|result| result.set(None));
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
    let root = match target {
        YieldingBuildTarget::Retained(root) => root,
        YieldingBuildTarget::Return => panic!("selected conversion retains its accumulator"),
    };
    if roots.is_empty() {
        // The partial tail is installed before byte chunks, with the existing
        // accumulator as target and no local roots.
        assert_eq!(target, YieldingBuildTarget::Retained(root));
    } else {
        assert_eq!(roots, &[root]);
    }
    ACC.with(|acc| {
        if let Some(original) = acc.get() {
            assert_eq!(original, root);
        }
        acc.set(Some(root));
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

pub(super) fn observe_window_result(
    destination: &RunningYieldingResumeDestination<'_, '_>,
    root: YieldingRootId,
    start: usize,
    len: usize,
    available: Option<bool>,
) {
    if !targets_window(destination) {
        return;
    }
    WINDOW_RESULT.with(|result| result.set(Some((root, start, len, available))));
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

fn match_context_snapshot(
    destination: &mut RunningYieldingResumeDestination<'_, '_>,
    source_root: YieldingRootId,
    expected: (u64, u64),
) -> (u64, usize, u64, u64) {
    let source = destination
        .etf_iovec_binary_source(source_root)
        .unwrap()
        .unwrap();
    assert!(
        source.has_original_context_cursor(),
        "real match context retained"
    );
    assert!(
        source.has_unchanged_context_cursor(),
        "match cursor remains original"
    );
    assert_eq!((source.bit_position(), source.bit_end()), expected);
    (
        destination.root_hash(source_root).unwrap(),
        destination
            .task
            .interp
            .optional_resident_yielding_root_storage_extent(),
        source.bit_position(),
        source.bit_end(),
    )
}

fn resume_observing_match_context(
    continuation: &mut dyn YieldingBifContinuation,
    destination: &mut RunningYieldingResumeDestination<'_, '_>,
    expected: (u64, u64),
) -> (
    Result<YieldingBifStep, YieldingResumeFailure>,
    YieldingResumeTerminal,
) {
    let address = core::ptr::from_mut(continuation).cast::<()>() as usize;
    let attempt = PROBE.with(|probe| {
        let (active, attempts, original_address) = probe.get();
        assert!(
            active && attempts < 3,
            "three original match-context slices"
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
    assert_eq!(roots.len(), 1, "one original match-context argument root");
    let source_root = roots[0];
    let before = match_context_snapshot(destination, source_root, expected);
    WINDOW_RESULT.with(|result| result.set(None));
    if attempt == 1 {
        // The partial tail is installed first; refusal must preserve the
        // original source and retry the same continuation before byte work.
        yielding_plan_refusal::arm();
    }
    let (step, terminal) = {
        let mut context = YieldingResumeContext::new(destination);
        let step = continuation.resume(&mut context);
        (step, context.into_terminal())
    };
    let after = match_context_snapshot(destination, source_root, expected);
    if attempt > 1 {
        let expected_window = if attempt == 2 { (1, 4096) } else { (0, 1) };
        assert_eq!(
            WINDOW_RESULT.with(|result| result.get()),
            Some((
                source_root,
                expected_window.0,
                expected_window.1,
                Some(false)
            )),
            "the real partial MatchContext declines the selected byte window"
        );
    }
    assert_eq!(
        before.0, after.0,
        "source root identity survives each resume"
    );
    assert_eq!(
        (before.2, before.3),
        (after.2, after.3),
        "cursor is never consumed"
    );
    assert_eq!(
        destination
            .task
            .interp
            .resident_yielding_bif_origin()
            .unwrap()
            .1,
        roots,
        "the continuation retains its original argument root"
    );
    match attempt {
        1 => {
            assert!(matches!(
                &step,
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            ));
            assert!(matches!(&terminal, YieldingResumeTerminal::Active));
            assert_eq!(
                before.1, after.1,
                "refused tail install leaves root extent unchanged"
            );
            assert_eq!(yielding_plan_refusal::snapshot(), (false, 1));
            assert!(ACC.with(|acc| acc.get().is_some()));
        }
        2 => {
            assert!(matches!(
                &step,
                Ok(YieldingBifStep::Yielded { reductions: 16 })
            ));
            assert!(matches!(&terminal, YieldingResumeTerminal::Active));
        }
        3 => {
            assert!(matches!(
                &step,
                Ok(YieldingBifStep::Complete { reductions: 1 })
            ));
            assert!(matches!(&terminal, YieldingResumeTerminal::Returned));
            PROBE.with(|probe| probe.set((false, attempt, address)));
        }
        _ => unreachable!(),
    }
    (step, terminal)
}

pub(super) fn resume_observing_refusal(
    continuation: &mut dyn YieldingBifContinuation,
    destination: &mut RunningYieldingResumeDestination<'_, '_>,
) -> (
    Result<YieldingBifStep, YieldingResumeFailure>,
    YieldingResumeTerminal,
) {
    if let Some(expected) = MATCH_CONTEXT_CURSOR.with(|cursor| cursor.get()) {
        return resume_observing_match_context(continuation, destination, expected);
    }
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

fn match_context_argument(
    scheduler: &crate::Scheduler,
    cursor: u64,
    bytes: &[u8],
    tail_value: u8,
    tail_bits: u8,
) -> OwnedTerm {
    let bit_len = cursor + u64::try_from(bytes.len()).unwrap() * 8 + u64::from(tail_bits);
    let mut backing = vec![0_u8; usize::try_from(bit_len.div_ceil(8)).unwrap()];
    for (byte_index, byte) in bytes.iter().copied().enumerate() {
        for bit_index in 0..8_u8 {
            if byte & (1 << (7 - bit_index)) != 0 {
                let position =
                    cursor + u64::try_from(byte_index).unwrap() * 8 + u64::from(bit_index);
                backing[usize::try_from(position / 8).unwrap()] |= 1 << (7 - (position % 8));
            }
        }
    }
    for bit_index in 0..tail_bits {
        if tail_value & (1 << (tail_bits - bit_index - 1)) != 0 {
            let position = cursor + u64::try_from(bytes.len()).unwrap() * 8 + u64::from(bit_index);
            backing[usize::try_from(position / 8).unwrap()] |= 1 << (7 - (position % 8));
        }
    }
    let payload = dreamvm_term::OwnedBitstringBytes::try_from_vec(backing, bit_len).unwrap();
    let environment = scheduler.arc_environment();
    let lease = environment.acquire_scheduler_term_lease().unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let source = builder.bitstring(payload)?;
        builder.select_result(source)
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
        let mut source_root = dreamvm_term::execution_word_proof().small(0).unwrap();
        built.publish_into(&mut source_root);
        scope
            .with_term_ref(source_root, |term| {
                term.prepare_binary_match_source().unwrap().unwrap()
            })
            .unwrap()
    });
    assert!(source.set_bit_position(cursor));
    assert_eq!(source.bit_end(), bit_len);
    let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let context = builder.binary_match_context(&source)?;
        let nil = builder.nil()?;
        let arguments = builder.cons(context, nil)?;
        builder.select_result(arguments)
    })
    .unwrap();
    let arguments = argument(scheduler, plan);
    drop(heap);
    drop(lease);
    arguments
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

#[test]
#[ignore = "run `cargo test -p dreamvm-sched --features test-observability --lib process_kernel::bitstring_window_tests::actual_match_context_fallback_preserves_cursor_order_and_retry -- --ignored --exact`"]
fn actual_match_context_fallback_preserves_cursor_order_and_retry() {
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
    let expected: Vec<u8> = (0..LEN)
        .map(|index| (index.wrapping_mul(73).wrapping_add(19) % 251) as u8)
        .collect();
    let tail_value = 0b101_u8;
    let tail_bits = 3_u8;
    for backing_offset in 0_u64..8 {
        let _reset = Reset;
        yielding_plan_refusal::reset();
        let cursor = 8 + backing_offset;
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
        let arguments =
            match_context_argument(&scheduler, cursor, &expected, tail_value, tail_bits);
        let bit_end = cursor + u64::try_from(LEN).unwrap() * 8 + u64::from(tail_bits);
        let pid = scheduler.spawn_activated_module(
            Arc::clone(&module),
            crate::EntryPoint {
                function: scheduler.atom_table().intern("apply_local").unwrap(),
                args: vec![callable, arguments],
            },
            dreamvm_process::SpawnOpts::default(),
        );
        MATCH_CONTEXT_CURSOR.with(|expected| expected.set(Some((cursor, bit_end))));
        PROBE.with(|probe| probe.set((true, 0, 0)));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut result = None;
        loop {
            assert!(
                std::time::Instant::now() < deadline,
                "selected match-context conversion retirement"
            );
            match scheduler.run_one() {
                crate::RunResult::Exited(target, crate::SchedulerExitReason::Normal, value) => {
                    assert_eq!(target, pid);
                    assert!(result.is_none(), "one original completion");
                    result = Some(dreamvm_etf::owned_to_etf(value).unwrap());
                }
                crate::RunResult::Exception(target, failure) => {
                    panic!("match-context conversion {target:?}: {failure:?}")
                }
                crate::RunResult::Exited(_, reason, _) => panic!("abnormal conversion: {reason:?}"),
                crate::RunResult::HaltRequested(_) | crate::RunResult::NodeTerminated(_) => {
                    panic!("match-context conversion stopped VM")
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
        assert_eq!(PROBE.with(|probe| probe.get().1), 3);
        assert_eq!(yielding_plan_refusal::snapshot(), (false, 1));
        let result = result.unwrap();
        let mut current = &result;
        let mut observed = 0;
        loop {
            match current {
                erly_etf::Term::Nil => break,
                erly_etf::Term::List { elements, tail } => {
                    for value in elements {
                        if observed < expected.len() {
                            assert_eq!(value, &erly_etf::Term::SmallInteger(expected[observed]));
                        } else {
                            assert_eq!(observed, expected.len());
                            assert_eq!(
                                value,
                                &erly_etf::Term::BitBinary(
                                    erly_etf::BitBinary::new(
                                        vec![tail_value << (8 - tail_bits)],
                                        tail_bits,
                                    )
                                    .unwrap()
                                )
                            );
                        }
                        observed += 1;
                    }
                    current = tail;
                }
                _ => panic!("match-context conversion returned an improper list"),
            }
        }
        assert_eq!(observed, LEN + 1);
    }
}
