//! A yielded slice continues inside the open slot and keeps spending budget.
//!
//! The real `lists:reverse/1` provider yields many bounded slices. This law
//! rewrites each yielded step to report no work, as a continuation that made
//! progress without a charge would, and runs the process: it must keep one slot
//! across every resumed slice, and the interpreter's budget must fall at least
//! every second slice, so a continuation that reports nothing cannot spin the
//! slot.
use super::*;
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifStep, YieldingResumeContext, YieldingResumeFailure,
    YieldingResumeTerminal,
};
use std::cell::RefCell;

const ONES: usize = 600_000;

#[derive(Default)]
struct Probe {
    pid: Option<DreamPid>,
    /// `fcalls` at the start of each resumed slice.
    fcalls_at_resume: Vec<i32>,
}

thread_local! {
    static PROBE: RefCell<Probe> = RefCell::new(Probe::default());
}

pub(super) fn targets_reverse(destination: &RunningYieldingResumeDestination<'_, '_>) -> bool {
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
            .is_some_and(|entry| entry.module == "lists" && entry.function == "reverse")
}

pub(super) fn resume_reporting_no_work(
    continuation: &mut dyn YieldingBifContinuation,
    destination: &mut RunningYieldingResumeDestination<'_, '_>,
) -> (
    Result<YieldingBifStep, YieldingResumeFailure>,
    YieldingResumeTerminal,
) {
    let fcalls = destination.task.interp.fcalls;
    PROBE.with(|probe| probe.borrow_mut().fcalls_at_resume.push(fcalls));
    let mut context = YieldingResumeContext::new(destination);
    let step = continuation.resume(&mut context);
    let terminal = context.into_terminal();
    let step = match step {
        Ok(YieldingBifStep::Yielded { .. }) => Ok(YieldingBifStep::Yielded { reductions: 0 }),
        other => other,
    };
    (step, terminal)
}

#[test]
fn a_yielded_slice_continues_in_the_slot_and_spends_budget_every_second_slice() {
    use erly_etf::Term;
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
            let mut bifs = dreamvm_bif_erlang::BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
            let mut fixture = None;
            for name in ["otp/erlang", "otp/lists", "bif_reduction_cost"] {
                let parsed =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
                let lowered =
                    dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
                let module = scheduler
                    .activate_portable_module(Arc::new(lowered))
                    .unwrap();
                if name == "bif_reduction_cost" {
                    fixture = Some(module);
                }
            }
            let list = |elements: Vec<Term>| Term::List {
                elements,
                tail: Box::new(Term::Nil),
            };
            let args = [list(
                (1000..1000 + ONES as i32).map(Term::Integer).collect(),
            )];
            let entry = scheduler
                .prepare_selected_direct_entry(
                    scheduler.atom_table().intern("reverse_tail").unwrap(),
                    &args,
                )
                .unwrap();
            let caller =
                scheduler.spawn_activated_module(fixture.unwrap(), entry, SpawnOpts::default());
            PROBE.with(|probe| probe.borrow_mut().pid = Some(caller.clone()));
            let deadline = Instant::now() + Duration::from_secs(60);
            let result = loop {
                assert!(
                    Instant::now() < deadline,
                    "reverse slot law absolute deadline"
                );
                match scheduler.run_one() {
                    crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value)
                        if pid == caller =>
                    {
                        break dreamvm_etf::owned_to_etf(value).unwrap();
                    }
                    crate::RunResult::Exception(pid, failure) => {
                        panic!("fixture {pid:?}: {failure:?}")
                    }
                    crate::RunResult::Drained => scheduler.park_for_io_public(1),
                    _ => {}
                }
            };
            assert_eq!(
                result,
                list(
                    (1000..1000 + ONES as i32)
                        .rev()
                        .map(Term::Integer)
                        .collect()
                )
            );
            let fcalls = PROBE.with(|probe| probe.borrow().fcalls_at_resume.clone());
            assert!(
                fcalls.len() >= 3,
                "the provider yields several slices: {}",
                fcalls.len()
            );
            assert!(
                fcalls.windows(2).all(|pair| pair[1] <= pair[0]),
                "a new slot would restart the budget: {fcalls:?}"
            );
            assert!(
                fcalls.windows(3).all(|run| run[2] < run[0]),
                "a continuation that reports no work gets one free slice, then spends \
                 budget on each: {fcalls:?}"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
