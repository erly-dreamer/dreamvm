//! Original subtract slab custody through real provider slices and collection.
//! The one refusal is directly retried by this component law, not the runtime.
use super::*;
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifStep, YieldingBuildTarget, YieldingEquality,
    YieldingListCell, YieldingResumeContext, YieldingResumeDestination, YieldingResumeFailure,
    YieldingResumeTerminal, YieldingRootId,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

const ONES: usize = 64_001;
const RHS: usize = ONES + 2;

#[derive(Default)]
struct Probe {
    pid: Option<DreamPid>,
    origin: Vec<YieldingRootId>,
    initial_occupied: usize,
    lhs_cursor: Option<YieldingRootId>,
    rhs_cursor: Option<YieldingRootId>,
    rhs_nil: bool,
    rhs_heads: HashSet<YieldingRootId>,
    released: HashSet<YieldingRootId>,
    vacancies: HashMap<usize, YieldingRootId>,
    duplicate_releases: usize,
    representative_releases: usize,
    reused: usize,
    before_plan: Option<(usize, usize)>,
    awaiting_refusal: bool,
    retries: usize,
    slices: usize,
}

thread_local! {
    static PROBE: RefCell<Probe> = RefCell::new(Probe::default());
}

#[cfg(feature = "test-observability")]
struct Reset;
#[cfg(feature = "test-observability")]
impl Drop for Reset {
    fn drop(&mut self) {
        PROBE.with(|probe| *probe.borrow_mut() = Probe::default());
        yielding_plan_refusal::reset();
    }
}

pub(super) fn targets_subtract(destination: &RunningYieldingResumeDestination<'_, '_>) -> bool {
    PROBE.with(|probe| probe.borrow().pid.as_ref() == Some(&destination.task.interp.pid))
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
                entry.module == "lists"
                    && entry.function == "subtract"
                    && entry.arity == 2
                    && entry.native_impl == "dreamvm-bif-lists"
            })
}

fn counts(destination: &RunningYieldingResumeDestination<'_, '_>) -> (usize, usize) {
    let (x_extent, y_extent) = destination.task.interp.suspended_execution_root_extents();
    let counts = destination.task.interp.execution_root_counts(
        dreamvm_interp::InterpreterExecutionRootLifecycle::Running { x_extent, y_extent },
        false,
    );
    (
        counts.get(dreamvm_interp::InterpreterExecutionRootRole::YieldingBif),
        destination
            .task
            .interp
            .optional_resident_yielding_root_storage_extent(),
    )
}

fn stale(destination: &RunningYieldingResumeDestination<'_, '_>, id: YieldingRootId) {
    assert!(
        matches!(
            destination
                .task
                .interp
                .resident_yielding_root_category_ordinals(&[id]),
            Err(YieldingResumeFailure::InvalidRoot)
        ),
        "released generation never revalidates"
    );
}

pub(super) fn observe_pop(
    destination: &RunningYieldingResumeDestination<'_, '_>,
    source: YieldingRootId,
    result: &Result<YieldingListCell, YieldingResumeFailure>,
) {
    if !targets_subtract(destination) {
        return;
    }
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        let lhs = *probe.lhs_cursor.get_or_insert(source);
        if source != lhs {
            assert_eq!(*probe.rhs_cursor.get_or_insert(source), source);
            match result {
                Ok(YieldingListCell::Cons { head }) => {
                    assert!(probe.rhs_heads.insert(*head));
                }
                Ok(YieldingListCell::Nil) => probe.rhs_nil = true,
                _ => {}
            }
        }
        if let Ok(YieldingListCell::Cons { head }) = result {
            let (_, index, generation) = head.resident_parts();
            if let Some(old) = probe.vacancies.remove(&index) {
                let (_, old_index, old_generation) = old.resident_parts();
                assert_eq!(index, old_index);
                assert!(
                    generation > old_generation,
                    "real slab reuse advances generation"
                );
                assert_ne!(*head, old);
                stale(destination, old);
                assert!(
                    destination
                        .task
                        .interp
                        .resident_yielding_root_category_ordinals(&[*head])
                        .is_ok()
                );
                probe.reused += 1;
            }
        }
    });
}

pub(super) fn before_release(
    destination: &RunningYieldingResumeDestination<'_, '_>,
    root: YieldingRootId,
) -> Option<(usize, usize)> {
    if !targets_subtract(destination) {
        return None;
    }
    PROBE
        .with(|probe| probe.borrow().rhs_heads.contains(&root))
        .then(|| counts(destination))
}

pub(super) fn observe_release(
    destination: &RunningYieldingResumeDestination<'_, '_>,
    root: YieldingRootId,
    before: Option<(usize, usize)>,
    result: &Result<(), YieldingResumeFailure>,
) {
    let Some((occupied, extent)) = before else {
        return;
    };
    assert!(result.is_ok());
    assert_eq!(
        counts(destination),
        (occupied - 1, extent),
        "release changes occupancy, not allocated extent"
    );
    stale(destination, root);
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        assert!(probe.released.insert(root));
        probe.vacancies.insert(root.resident_parts().1, root);
        if probe.before_plan.is_none() {
            probe.duplicate_releases += 1;
        } else {
            probe.representative_releases += 1;
        }
    });
}

pub(super) fn before_plan(
    destination: &mut RunningYieldingResumeDestination<'_, '_>,
    roots: &[YieldingRootId],
    target: YieldingBuildTarget,
) {
    if !targets_subtract(destination) || PROBE.with(|probe| probe.borrow().before_plan.is_some()) {
        return;
    }
    let (lhs_cursor, lhs_original) = PROBE.with(|probe| {
        let probe = probe.borrow();
        assert_eq!(probe.rhs_heads.len(), RHS);
        assert!(probe.rhs_nil);
        assert!(
            probe.duplicate_releases == 0 || probe.duplicate_releases == ONES - 1,
            "the real direct policy is either original retention or complete duplicate retirement"
        );
        (probe.lhs_cursor.unwrap(), probe.origin[0])
    });
    assert!(matches!(target, YieldingBuildTarget::Retained(id) if id == lhs_cursor));
    assert_eq!(roots.len(), 1);
    assert!(
        destination
            .roots_equal(roots[0], lhs_original, YieldingEquality::Exact)
            .unwrap(),
        "first real plan restores original LHS before the sweep"
    );
    let current = counts(destination);
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        let retained_rhs = if probe.duplicate_releases == 0 {
            RHS
        } else {
            3
        };
        assert_eq!(current.0, probe.initial_occupied + retained_rhs);
        assert!(current.1 >= current.0);
        probe.before_plan = Some(current);
        probe.awaiting_refusal = true;
    });
    yielding_plan_refusal::arm();
}

pub(super) fn resume_observing_roots(
    continuation: &mut dyn YieldingBifContinuation,
    destination: &mut RunningYieldingResumeDestination<'_, '_>,
) -> (
    Result<YieldingBifStep, YieldingResumeFailure>,
    YieldingResumeTerminal,
) {
    let original = destination
        .task
        .interp
        .resident_yielding_bif_origin()
        .unwrap()
        .1
        .to_vec();
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if probe.origin.is_empty() {
            assert_eq!(original.len(), 2);
            probe.origin = original.clone();
            probe.initial_occupied = counts(destination).0;
        } else {
            assert_eq!(probe.origin, original);
        }
        probe.slices += 1;
        for &released in &probe.released {
            stale(destination, released);
        }
    });
    let mut context = YieldingResumeContext::new(destination);
    let step = continuation.resume(&mut context);
    let terminal = context.into_terminal();
    if matches!(step, Err(YieldingResumeFailure::RootInventory))
        && PROBE.with(|probe| probe.borrow().awaiting_refusal)
    {
        assert!(matches!(terminal, YieldingResumeTerminal::Active));
        assert_eq!(yielding_plan_refusal::snapshot(), (false, 1));
        assert_eq!(
            destination
                .task
                .interp
                .resident_yielding_bif_origin()
                .unwrap()
                .1,
            original
        );
        PROBE.with(|probe| {
            let mut probe = probe.borrow_mut();
            assert_eq!(counts(destination), probe.before_plan.unwrap());
            probe.awaiting_refusal = false;
            probe.retries += 1;
            for &released in &probe.released {
                stale(destination, released);
            }
        });
        // Same actual continuation and destination, not automatic runtime retry.
        let mut context = YieldingResumeContext::new(destination);
        let step = continuation.resume(&mut context);
        let terminal = context.into_terminal();
        assert!(step.is_ok());
        return (step, terminal);
    }
    (step, terminal)
}

#[cfg(feature = "test-observability")]
#[test]
fn actual_subtract_roots_refuse_retry_collect_and_reuse_generations() {
    use erly_etf::Term;
    fn atom(name: &str) -> Term {
        Term::Atom(erly_symbols::Atom::known(name))
    }
    fn float(value: f64) -> Term {
        Term::Float(erly_etf::EtfFloat::try_from(value).unwrap())
    }
    fn list(elements: Vec<Term>) -> Term {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
    std::thread::Builder::new().stack_size(crate::BEAM_INTERP_STACK_SIZE).spawn(|| {
        let _reset = Reset;
        yielding_plan_refusal::reset();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let _entered = runtime.enter();
        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
        let mut bifs = dreamvm_bif_erlang::BifTable::new(); bifs.extend_process_bif_resolver();
        let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
        let mut fixture = None; let mut observer_module = None;
        for name in ["otp/erlang", "otp/lists", "bif_reduction_cost", "selected_counters_magic_ref"] {
            let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
            let lowered = dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
            let module = scheduler.activate_portable_module(Arc::new(lowered)).unwrap();
            if name == "bif_reduction_cost" { fixture = Some(Arc::clone(&module)); }
            if name == "selected_counters_magic_ref" { observer_module = Some(module); }
        }
        let entry = scheduler.prepare_selected_direct_entry(scheduler.atom_table().intern("await_one").unwrap(), &[]).unwrap();
        let observer = scheduler.spawn_activated_module(observer_module.unwrap(), entry, SpawnOpts::default());
        let matched = Term::Tuple(vec![atom("matched"), list(vec![Term::SmallInteger(3), Term::SmallInteger(4)]), Term::Binary(vec![5, 6])]);
        let unmatched = Term::Tuple(vec![atom("unmatched"), list(vec![Term::SmallInteger(7), float(2.5)]), Term::Binary(vec![8, 9])]);
        let mut lhs = vec![Term::SmallInteger(1); ONES + 1];
        lhs.extend([float(1.0), float(1.0), matched.clone(), unmatched.clone()]);
        let mut rhs = vec![Term::SmallInteger(1); ONES];
        rhs.extend([float(1.0), matched]);
        assert_eq!(rhs.len(), RHS);
        let args = [list(lhs), list(rhs)];
        let entry = scheduler.prepare_selected_direct_entry(scheduler.atom_table().intern("subtract_tail").unwrap(), &args).unwrap();
        let caller = scheduler.spawn_activated_module(fixture.unwrap(), entry, SpawnOpts::default());
        drop(args);
        PROBE.with(|probe| probe.borrow_mut().pid = Some(caller.clone()));
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut gc_before = None;
        let mut gc_while_live = false;
        let mut gc_reply = false;
        let mut result = None;
        let mut exited = Vec::new();
        let mut caller_yields = 0;
        while result.is_none() || !gc_reply || scheduler.kernel.has_beam_tasks() {
            assert!(Instant::now() < deadline, "actual subtract root law absolute deadline");
            match scheduler.run_one() {
                crate::RunResult::Yielded(pid) if pid == caller => {
                    caller_yields += 1;
                    let in_build = PROBE.with(|probe| {
                        let probe = probe.borrow();
                        probe.rhs_heads.len() == RHS && probe.before_plan.is_none()
                    });
                    if gc_before.is_none() && in_build {
                        assert!(scheduler.kernel.test_has_resident_yielding_bif(&caller));
                        gc_before = Some(scheduler.vm_registries().gc_accounting.totals().0);
                        assert!(scheduler.kernel.test_request_major_gc(&caller, &observer, 93124));
                    }
                },
                crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value) => {
                    assert!(!exited.contains(&pid), "original process exits once");
                    exited.push(pid.clone());
                    let value = dreamvm_etf::owned_to_etf(value).unwrap();
                    if pid == caller {
                        assert!(result.replace(value).is_none());
                    } else {
                        assert_eq!(pid, observer);
                        assert!(!gc_reply);
                        assert_eq!(value, Term::Tuple(vec![atom("garbage_collect"), Term::Integer(93124), atom("true")]));
                        gc_reply = true;
                    }
                },
                crate::RunResult::Exception(pid, failure) => panic!("actual fixture {pid:?}: {failure:?}"),
                crate::RunResult::Exited(_, reason, _) => panic!("abnormal original exit: {reason:?}"),
                crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => panic!("fixture terminated VM"),
                crate::RunResult::Drained => scheduler.park_for_io_public(1),
                _ => {},
            }
            if let Some(before) = gc_before
                && scheduler.vm_registries().gc_accounting.totals().0 > before
                && scheduler.kernel.test_has_resident_yielding_bif(&caller)
            {
                gc_while_live = true;
                let released = PROBE.with(|probe| probe.borrow().released.iter().copied().collect::<Vec<_>>());
                scheduler.kernel.with_beam_task(&caller, |task| {
                    for id in released {
                        assert!(matches!(task.interp.resident_yielding_root_category_ordinals(&[id]), Err(YieldingResumeFailure::InvalidRoot)),
                            "collection does not resurrect released generations");
                    }
                }).unwrap();
            }
        }
        assert_eq!(result.unwrap(), list(vec![Term::SmallInteger(1), float(1.0), unmatched]));
        assert!(caller_yields >= 2, "actual provider, not a constructed continuation, yields repeatedly");
        assert!(gc_before.is_some() && gc_reply && gc_while_live);
        PROBE.with(|probe| {
            let probe = probe.borrow();
            assert_eq!(probe.retries, 1);
            assert!(!probe.awaiting_refusal);
            assert_eq!(probe.rhs_heads.len(), RHS);
            assert!(probe.slices >= 2);
            let retirement = probe.duplicate_releases != 0;
            assert_eq!(probe.duplicate_releases, if retirement { ONES - 1 } else { 0 });
            assert_eq!(probe.representative_releases, if retirement { 3 } else { 0 });
            assert_eq!(probe.released.len(), if retirement { RHS } else { 0 });
            if retirement { assert!(probe.reused > 0, "later real LHS pop reuses a released RHS seat"); }
            else { assert_eq!(probe.reused, 0); }
            if let Ok(expected) = std::env::var("DREAM_TEST_SUBTRACT_ROOT_RETIREMENT") {
                assert_eq!(usize::from(retirement), expected.parse::<usize>().expect("0 or 1 expected"));
                assert!(matches!(expected.as_str(), "0" | "1"));
            }
            let (occupied, extent) = probe.before_plan.unwrap();
            eprintln!("subtract_root_retirement={} rhs={} duplicates_released={} representatives_released={} reused={} before_plan_occupied={} before_plan_extent={} initial_occupied={} caller_yields={} provider_slices={} direct_refusal_retries={} major_reply=true completed_collection_while_wrapper_live=true",
                usize::from(retirement), RHS, probe.duplicate_releases, probe.representative_releases, probe.reused, occupied, extent, probe.initial_occupied, caller_yields, probe.slices, probe.retries);
        });
        assert_eq!(yielding_plan_refusal::snapshot(), (false, 1));
        let originals = [caller, observer];
        assert_eq!(exited.len(), originals.len());
        assert!(originals.iter().all(|pid| exited.contains(pid)));
        let live = scheduler.kernel.state().live_set_handle();
        assert!(originals.iter().all(|pid| !live.contains(pid) && !scheduler.kernel.contains_resident(pid)));
        scheduler.kernel.residents.visit_residents(|process| assert!(!originals.contains(&process.pid)));
    }).unwrap().join().unwrap();
}
