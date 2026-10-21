//! A yielded slice continues inside the open slot and keeps spending budget.
//!
//! The real `maps:from_list/1` provider yields many bounded slices. This law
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

#[derive(Default)]
struct Probe {
    pid: Option<DreamPid>,
    /// `fcalls` at the start of each resumed slice.
    fcalls_at_resume: Vec<i32>,
    public_reductions_at_resume: Vec<u64>,
}

thread_local! {
    static PROBE: RefCell<Probe> = RefCell::new(Probe::default());
}

pub(super) fn targets_map_from_list(
    destination: &RunningYieldingResumeDestination<'_, '_>,
) -> bool {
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
            .is_some_and(|entry| entry.module == "maps" && entry.function == "from_list")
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
    PROBE.with(|probe| {
        probe
            .borrow_mut()
            .public_reductions_at_resume
            .push(destination.task.interp.current_slot_reductions())
    });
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
            for name in ["otp/erlang", "otp/lists", "otp/maps", "slot_route_lookups"] {
                let parsed =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
                let lowered =
                    dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
                let module = scheduler
                    .activate_portable_module(Arc::new(lowered))
                    .unwrap();
                if name == "slot_route_lookups" {
                    fixture = Some(module);
                }
            }
            let args: [Term; 0] = [];
            let entry = scheduler
                .prepare_selected_direct_entry(
                    scheduler.atom_table().intern("from_list_400").unwrap(),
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
                    "from_list slot law absolute deadline"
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
            assert!(
                matches!(&result, Term::Map(pairs) if pairs.len() == 400),
                "{result:?}"
            );
            let fcalls = PROBE.with(|probe| probe.borrow().fcalls_at_resume.clone());
            let public = PROBE.with(|probe| probe.borrow().public_reductions_at_resume.clone());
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
            assert!(
                public.windows(2).all(|pair| pair[1] == pair[0]),
                "the synthetic budget floor must not bill public reductions: {public:?}"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn real_ets_member_semantic_slices_preserve_public_reductions() {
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
            let mut bifs = dreamvm_bif_erlang::BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
            let mut fixture = None;
            for name in ["otp/erlang", "otp/ets", "ets_basic_test"] {
                let parsed =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
                let lowered =
                    dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
                let module = scheduler
                    .activate_portable_module(Arc::new(lowered))
                    .unwrap();
                if name == "ets_basic_test" {
                    fixture = Some(module);
                }
            }
            let module = fixture.unwrap();
            let owner_entry = scheduler
                .prepare_selected_direct_entry(
                    scheduler.atom_table().intern("member_table_owner").unwrap(),
                    &[],
                )
                .unwrap();
            let owner = scheduler.spawn_activated_module(
                Arc::clone(&module),
                owner_entry,
                SpawnOpts {
                    min_heap_size: Some(1_000_000),
                    ..SpawnOpts::default()
                },
            );
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                assert!(Instant::now() < deadline, "ETS owner setup deadline");
                match scheduler.run_one() {
                    crate::RunResult::Waiting(pid) if pid == owner => break,
                    crate::RunResult::Exception(pid, failure) => {
                        panic!("ETS owner {pid:?}: {failure:?}")
                    }
                    crate::RunResult::Drained => scheduler.park_for_io_public(1),
                    _ => {}
                }
            }
            while scheduler.has_runnable_work() {
                assert!(Instant::now() < deadline, "ETS setup quiescence deadline");
                match scheduler.run_one() {
                    crate::RunResult::Exception(pid, failure) => {
                        panic!("ETS setup {pid:?}: {failure:?}")
                    }
                    crate::RunResult::Drained => scheduler.park_for_io_public(1),
                    _ => {}
                }
            }
            let owner_reductions_before = scheduler
                .test_with_resident(&owner, |process| process.reductions)
                .expect("waiting ETS owner remains alive");
            let entry = scheduler
                .prepare_selected_direct_entry(
                    scheduler
                        .atom_table()
                        .intern("member_private_work")
                        .unwrap(),
                    &[],
                )
                .unwrap();
            // Match the pinned OTP oracle's presized spawn. Importing the
            // resident candidate otherwise triggers a public GC charge that
            // is unrelated to ETS member's authored receipt.
            let caller = scheduler.spawn_activated_module(
                module,
                entry,
                SpawnOpts {
                    min_heap_size: Some(1_000_000),
                    ..SpawnOpts::default()
                },
            );
            let collections_before = scheduler.kernel.gc_accounting.totals().0;
            let caller_reductions_before = scheduler
                .test_with_resident(&caller, |process| process.reductions)
                .expect("new member caller is resident");
            let runtime_before = scheduler
                .env
                .vm_registries
                .runtime_metrics
                .reductions_total();
            let mut yielded_member = 0;
            let deadline = Instant::now() + Duration::from_secs(60);
            let result = loop {
                assert!(Instant::now() < deadline, "ETS member receipt deadline");
                let before_step = scheduler
                    .env
                    .vm_registries
                    .runtime_metrics
                    .reductions_total();
                let step = scheduler.run_one();
                let after_step = scheduler
                    .env
                    .vm_registries
                    .runtime_metrics
                    .reductions_total();
                if after_step != before_step {
                    let source = match &step {
                        crate::RunResult::Waiting(pid) if pid == &caller => "caller waiting",
                        crate::RunResult::Yielded(pid) if pid == &caller => "caller yielded",
                        crate::RunResult::Waiting(pid) if pid == &owner => "owner waiting",
                        crate::RunResult::Yielded(pid) if pid == &owner => "owner yielded",
                        _ => "other scheduler event",
                    };
                    eprintln!(
                        "runtime debit {} -> {} at {source}: {step:?}; owner={owner:?}, caller={caller:?}, caller_task={:?}",
                        before_step, after_step,
                        scheduler.kernel.with_beam_task(&caller, |task| (
                            task.interp.ip,
                            task.interp.fcalls,
                            task.interp.current_dispatch_activated_module().map(|owner| {
                                let module = owner.module();
                                (
                                    owner.atom(module.name).map(|atom| atom.atom().as_str().to_owned()),
                                    format!("{:?}", module.instructions.get(task.interp.ip)),
                                )
                            }),
                        )),
                    );
                }
                match step {
                    crate::RunResult::Yielded(pid) if pid == caller => {
                        let at_member = scheduler
                            .kernel
                            .with_beam_task(&caller, |task| {
                                use dreamvm_ir::Instruction;
                                let Some(owner) = task.interp.current_dispatch_activated_module()
                                else {
                                    return false;
                                };
                                let instruction = owner.module().instructions.get(task.interp.ip);
                                let dest = match instruction {
                                    Some(
                                        Instruction::CallExt { dest, .. }
                                        | Instruction::CallExtOnly { dest, .. },
                                    ) => dest,
                                    _ => return false,
                                };
                                owner
                                    .atom(dest.module)
                                    .is_some_and(|atom| atom.atom().as_str() == "ets")
                                    && owner
                                        .atom(dest.function)
                                        .is_some_and(|atom| atom.atom().as_str() == "member")
                            })
                            .unwrap_or(false);
                        yielded_member += usize::from(at_member);
                        let process_reductions = scheduler
                            .test_with_resident(&caller, |process| process.reductions)
                            .expect("yielded process remains resident");
                        let owner_reductions = scheduler
                            .test_with_resident(&owner, |process| process.reductions)
                            .expect("waiting ETS owner remains alive");
                        let runtime_now = scheduler
                            .env
                            .vm_registries
                            .runtime_metrics
                            .reductions_total();
                        let runtime_reductions = runtime_now - runtime_before;
                        assert_eq!(
                            runtime_reductions,
                            (process_reductions - caller_reductions_before)
                                + (owner_reductions - owner_reductions_before),
                            "owner reached Waiting and setup quiesced before baselines; caller initial={caller_reductions_before}, current={process_reductions}; owner initial={owner_reductions_before}, current={owner_reductions}; runtime initial={runtime_before}, current={runtime_now}"
                        );
                        assert_eq!(
                            scheduler.kernel.gc_accounting.totals().0,
                            collections_before,
                            "the OTP receipt bracket also runs without collection"
                        );
                    }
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
                scheduler.kernel.gc_accounting.totals().0,
                collections_before
            );
            let Term::Tuple(ref receipts) = result else {
                panic!("ETS fixture returned {result:?}");
            };
            assert_eq!(receipts.len(), 3);
            assert_eq!(
                receipts.as_slice(),
                &[
                    Term::SmallInteger(2),
                    Term::SmallInteger(2),
                    Term::SmallInteger(1),
                ],
                "pinned OTP 29.0.5 reports {{2, 2, 1}}; DREAM returned {result:?}"
            );
            assert!(
                yielded_member > 0,
                "the measured ETS member call must resume semantic work"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
