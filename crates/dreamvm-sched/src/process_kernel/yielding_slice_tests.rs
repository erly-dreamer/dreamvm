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
    root_order_pid: Option<DreamPid>,
    root_order_calls: usize,
    root_hash_calls: usize,
    root_map_next_hash_calls: usize,
    root_route_calls: usize,
    root_equality_calls: usize,
    #[cfg(feature = "test-observability")]
    root_flat_merge_pending: usize,
    root_refuse_route_once: bool,
    root_semantic_calls: usize,
    root_snapshots: usize,
    #[cfg(feature = "test-observability")]
    root_map_value_calls: usize,
    #[cfg(feature = "test-observability")]
    root_map_value_selections: usize,
    root_ordered_snapshots: usize,
    root_refuse_order_once: bool,
    subtract: Option<SubtractProbe>,
}

struct SubtractProbe {
    pid: DreamPid,
    initial_budget: i32,
    resumes: Vec<SubtractResume>,
    traps: Vec<usize>,
    reductions: u32,
    body: Option<usize>,
    refuse_comparison: bool,
    refused: bool,
}

#[derive(Debug)]
#[cfg_attr(
    not(feature = "test-observability"),
    allow(
        dead_code,
        reason = "the low-budget receipt fields are asserted by feature-gated continuation controls"
    )
)]
struct SubtractResume {
    before: i32,
    after: i32,
    public_cost: u32,
    turn: u64,
    collections: u64,
}

thread_local! {
    static PROBE: RefCell<Probe> = RefCell::new(Probe::default());
}

pub(super) fn observe_printer_order(
    destination: &RunningYieldingResumeDestination<'_, '_>,
) -> Result<(), YieldingResumeFailure> {
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if let Some(subtract) = &mut probe.subtract
            && subtract.pid == destination.task.interp.pid
            && core::mem::take(&mut subtract.refuse_comparison)
        {
            subtract.refused = true;
            return Err(YieldingResumeFailure::Allocation);
        }
        if probe.root_order_pid.as_ref() == Some(&destination.task.interp.pid) {
            probe.root_order_calls += 1;
            if core::mem::take(&mut probe.root_refuse_order_once) {
                return Err(YieldingResumeFailure::Allocation);
            }
        }
        Ok(())
    })
}

pub(super) fn observe_iterator_hash(destination: &RunningYieldingResumeDestination<'_, '_>) {
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if probe.root_order_pid.as_ref() == Some(&destination.task.interp.pid) {
            probe.root_hash_calls += 1;
            if destination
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
                    entry.module == "erts_internal" && entry.function == "map_next"
                })
            {
                probe.root_map_next_hash_calls += 1;
            }
        }
    })
}

pub(super) fn observe_iterator_equality(destination: &RunningYieldingResumeDestination<'_, '_>) {
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if probe.root_order_pid.as_ref() == Some(&destination.task.interp.pid) {
            probe.root_equality_calls += 1;
        }
    });
}

#[cfg(feature = "test-observability")]
pub(super) fn observe_flat_merge_pending(destination: &RunningYieldingResumeDestination<'_, '_>) {
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if probe.root_order_pid.as_ref() == Some(&destination.task.interp.pid) {
            probe.root_flat_merge_pending += 1;
        }
    });
}

pub(super) fn observe_iterator_route(
    destination: &RunningYieldingResumeDestination<'_, '_>,
) -> Result<(), YieldingResumeFailure> {
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if probe.root_order_pid.as_ref() == Some(&destination.task.interp.pid) {
            probe.root_route_calls += 1;
            if core::mem::take(&mut probe.root_refuse_route_once) {
                return Err(YieldingResumeFailure::Allocation);
            }
        }
        Ok(())
    })
}

pub(super) fn observe_printer_semantic_pair(
    destination: &RunningYieldingResumeDestination<'_, '_>,
) {
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if probe.root_order_pid.as_ref() == Some(&destination.task.interp.pid) {
            probe.root_semantic_calls += 1;
        }
    });
}

#[cfg(feature = "test-observability")]
pub(super) fn begin_receiver_map_snapshot_count(pid: &DreamPid) {
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        assert!(probe.root_order_pid.is_none());
        probe.root_order_pid = Some(pid.clone());
        probe.root_snapshots = 0;
        probe.root_map_value_selections = 0;
    });
}

#[cfg(feature = "test-observability")]
pub(super) fn take_receiver_map_snapshot_count(pid: &DreamPid) -> (usize, usize) {
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        assert_eq!(probe.root_order_pid.take().as_ref(), Some(pid));
        (
            core::mem::take(&mut probe.root_snapshots),
            core::mem::take(&mut probe.root_map_value_selections),
        )
    })
}

#[cfg(feature = "test-observability")]
pub(super) fn observe_map_value_selection(destination: &RunningYieldingResumeDestination<'_, '_>) {
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if probe.root_order_pid.as_ref() == Some(&destination.task.interp.pid) {
            probe.root_map_value_selections += 1;
        }
    });
}

#[cfg(feature = "test-observability")]
pub(super) fn observe_map_value_query(destination: &RunningYieldingResumeDestination<'_, '_>) {
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if probe.root_order_pid.as_ref() == Some(&destination.task.interp.pid) {
            probe.root_map_value_calls += 1;
        }
    });
}

pub(super) fn observe_printer_snapshot(
    destination: &RunningYieldingResumeDestination<'_, '_>,
    order: dreamvm_error::YieldingMapSnapshotOrder,
) {
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if probe.root_order_pid.as_ref() == Some(&destination.task.interp.pid) {
            probe.root_snapshots += 1;
            probe.root_ordered_snapshots +=
                usize::from(order != dreamvm_error::YieldingMapSnapshotOrder::Representation);
        }
    });
}

pub(super) fn targets_erlang_subtract(
    destination: &RunningYieldingResumeDestination<'_, '_>,
) -> bool {
    PROBE.with(|probe| {
        probe
            .borrow()
            .subtract
            .as_ref()
            .is_some_and(|probe| probe.pid == destination.task.interp.pid)
    }) && destination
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
            entry.module == "erlang" && matches!(entry.function, "subtract" | "--")
        })
}

pub(super) fn resume_erlang_subtract(
    continuation: &mut dyn YieldingBifContinuation,
    destination: &mut RunningYieldingResumeDestination<'_, '_>,
) -> (
    Result<YieldingBifStep, YieldingResumeFailure>,
    YieldingResumeTerminal,
) {
    let address = core::ptr::from_mut(continuation).cast::<()>() as usize;
    let before = PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        let probe = probe.subtract.as_mut().unwrap();
        assert_eq!(
            *probe.body.get_or_insert(address),
            address,
            "original body custody"
        );
        if probe.resumes.is_empty() {
            // Set the real running allowance at the first production resume,
            // following the fenced encoder's established low-budget probe.
            destination.task.interp.fcalls = probe.initial_budget;
        }
        destination.task.interp.fcalls
    });
    let metrics = &destination.environment.vm_registries;
    let turn = metrics.runtime_metrics.context_switches();
    let collections = metrics.gc_accounting.totals().0;
    let mut context = YieldingResumeContext::new(destination);
    let step = continuation.resume(&mut context);
    let terminal = context.into_terminal();
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        let probe = probe.subtract.as_mut().unwrap();
        let public_cost = match &step {
            Ok(
                YieldingBifStep::Yielded { reductions } | YieldingBifStep::Complete { reductions },
            ) => *reductions,
            Ok(YieldingBifStep::BudgetExhausted { reductions }) => {
                probe.traps.push(probe.resumes.len());
                *reductions
            }
            _ => 0,
        };
        probe.reductions += public_cost;
        probe.resumes.push(SubtractResume {
            before,
            after: destination.task.interp.fcalls,
            public_cost,
            turn,
            collections,
        });
    });
    (step, terminal)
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
                    crate::RunResult::Waiting(pid) if pid == owner => {
                        // A sliced insert also reports Waiting while its lexical
                        // Service owns the next turn. Only the fixture's actual
                        // receive follows both completed insert publications.
                        let receiving = scheduler.kernel.with_beam_task(&owner, |task| {
                            use dreamvm_ir::Instruction;
                            if task.pending_resident_materialization.is_some() {
                                return false;
                            }
                            let Some(module) = task.interp.current_dispatch_activated_module() else {
                                return false;
                            };
                            module
                                .atom(module.module().name)
                                .is_some_and(|name| name.atom().as_str() == "ets_basic_test")
                                && matches!(
                                    module.module().instructions.iter().skip(task.interp.ip)
                                        .find(|instruction| !matches!(instruction,
                                            Instruction::Label { .. } | Instruction::Line { .. })),
                                    Some(Instruction::LoopRec { .. })
                                )
                        }).unwrap_or(false);
                        let parked_receive = scheduler.test_with_resident(&owner, |process| {
                            process.status == dreamvm_process::ProcessStatus::Waiting
                                && !process.synchronous_port_call
                        }).unwrap_or(false);
                        if receiving && parked_receive {
                            break;
                        }
                    }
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
            let mut first_member_wait = None;
            let mut first_member_private_work = false;
            let mut first_member_completed = false;
            let deadline = Instant::now() + Duration::from_secs(60);
            let result = loop {
                assert!(Instant::now() < deadline, "ETS member receipt deadline");
                let step = scheduler.run_one();
                let member_state = scheduler.kernel.with_beam_task(&caller, |task| {
                    use dreamvm_ir::Instruction;
                    let owner = task.interp.current_dispatch_activated_module()?;
                    let ip = task.interp.ip;
                    let dest = match owner.module().instructions.get(ip) {
                        Some(Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. }) => dest,
                        _ => return None,
                    };
                    if owner
                        .atom(dest.module)
                        .is_some_and(|atom| atom.atom().as_str() == "ets")
                        && owner
                            .atom(dest.function)
                            .is_some_and(|atom| atom.atom().as_str() == "member")
                    {
                        let return_ip = task.interp.call_stack.last()?.return_ip;
                        Some((ip, return_ip, task.interp.fcalls))
                    } else {
                        None
                    }
                }).flatten();
                if let Some((ip, return_ip, fcalls)) = member_state {
                    // Lexical service returns Waiting under the current run loop.
                    // The two member_reds invocations share the callee IP.
                    // Bind the deep call's original caller return site as well
                    // before comparing private work and public reductions.
                    if let Some((wait_ip, wait_return_ip, wait_fcalls, wait_reductions)) = first_member_wait {
                        if ip == wait_ip && return_ip == wait_return_ip && fcalls < wait_fcalls {
                            let reductions = scheduler
                                .test_with_resident(&caller, |process| process.reductions)
                                .expect("member caller remains resident");
                            assert_eq!(reductions, wait_reductions);
                            first_member_private_work = true;
                        } else if ip != wait_ip || return_ip != wait_return_ip {
                            first_member_completed = true;
                        }
                    } else if matches!(&step, crate::RunResult::Waiting(pid) if pid == &caller) {
                        let reductions = scheduler
                            .test_with_resident(&caller, |process| process.reductions)
                            .expect("waiting member caller remains resident");
                        first_member_wait = Some((ip, return_ip, fcalls, reductions));
                    }
                } else if first_member_wait.is_some() {
                    first_member_completed = true;
                }
                match step {
                    crate::RunResult::Yielded(pid) if pid == caller => {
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
                        if let crate::SchedulerRunError::OwnedUncaughtException(exception) =
                            &failure
                        {
                            panic!(
                                "fixture {pid:?} raised {:?}: {:?}, stack {:?}",
                                exception.class(),
                                dreamvm_etf::owned_to_etf(exception.reason().clone()),
                                dreamvm_etf::owned_to_etf(exception.stacktrace().clone())
                            );
                        }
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
            assert!(first_member_wait.is_some(), "the deep-key member must wait for lexical service");
            assert!(first_member_private_work, "the deep-key member must resume private semantic work");
            assert!(first_member_completed, "the deep-key member must complete before the fixture returns");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(feature = "test-observability")]
#[test]
fn real_printer_root_order_keeps_one_public_entry_receipt() {
    check_printer_root_order(false);
}

#[cfg(feature = "test-observability")]
#[test]
fn real_printer_root_order_retries_allocation_without_changing_output() {
    check_printer_root_order(true);
}

#[cfg(feature = "test-observability")]
fn check_printer_root_order(refuse_order_once: bool) {
    use erly_etf::Term;
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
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
            for name in ["otp/erlang", "otp/lists", "term_printer_private_work"] {
                let parsed =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
                let lowered =
                    dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
                let module = scheduler
                    .activate_portable_module(Arc::new(lowered))
                    .unwrap();
                if name == "term_printer_private_work" {
                    fixture = Some(module);
                }
            }
            let entry = scheduler
                .prepare_selected_direct_entry(
                    scheduler.atom_table().intern("sort_receipt").unwrap(),
                    &[],
                )
                .unwrap();
            let caller = scheduler.spawn_activated_module(
                fixture.unwrap(),
                entry,
                SpawnOpts {
                    min_heap_size: Some(1_000_000),
                    ..SpawnOpts::default()
                },
            );
            PROBE.with(|probe| {
                let mut probe = probe.borrow_mut();
                probe.root_order_pid = Some(caller.clone());
                probe.root_refuse_order_once = refuse_order_once;
            });
            let collections_before = scheduler.kernel.gc_accounting.totals().0;
            scheduler.test_surrender_slot_per_yielded_slice(true);
            let mut printer_slices = 0;
            let mut public_at_first_slice = None;
            let deadline = Instant::now() + Duration::from_secs(60);
            let result = loop {
                assert!(Instant::now() < deadline, "printer sort receipt deadline");
                let step = scheduler.run_one();
                if matches!(&step, crate::RunResult::Yielded(pid) if pid == &caller) {
                    let at_printer = scheduler
                        .kernel
                        .with_beam_task(&caller, |task| {
                            task.interp
                                .resident_yielding_bif_origin()
                                .and_then(|(bif, _)| {
                                    task.interp.bif_table.as_deref()?.entry_view(bif)
                                })
                                .is_some_and(|entry| {
                                    entry.module == "erts_internal"
                                        && entry.function == "term_to_string"
                                })
                        })
                        .unwrap_or(false);
                    if at_printer {
                        // Result publication may yield, but the deep-key order
                        // now completes under one immutable term loan.
                        printer_slices += 1;
                        let public = scheduler
                            .test_with_resident(&caller, |process| process.reductions)
                            .expect("yielded printer caller remains resident");
                        if let Some(first) = public_at_first_slice {
                            assert_eq!(public, first, "private sort work is not public");
                        } else {
                            public_at_first_slice = Some(public);
                        }
                    }
                }
                match step {
                    crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value)
                        if pid == caller =>
                    {
                        break dreamvm_etf::owned_to_etf(value).unwrap();
                    }
                    crate::RunResult::Exception(pid, failure) => {
                        panic!("printer fixture {pid:?}: {failure:?}")
                    }
                    crate::RunResult::Drained => scheduler.park_for_io_public(1),
                    _ => {}
                }
            };
            scheduler.test_surrender_slot_per_yielded_slice(false);
            assert_eq!(
                scheduler.kernel.gc_accounting.totals().0,
                collections_before,
                "printer sort must not collect during the measured call"
            );
            assert!(
                printer_slices > 0,
                "result publication retains its rooted slice"
            );
            PROBE.with(|probe| {
                let probe = probe.borrow();
                assert_eq!(probe.root_order_calls, 1 + usize::from(refuse_order_once));
                assert_eq!(probe.root_semantic_calls, 0);
                assert_eq!(probe.root_snapshots, 1);
                assert_eq!(probe.root_ordered_snapshots, 0);
                assert!(!probe.root_refuse_order_once);
            });
            // Pinned OTP 29.0.5 sort_worker_receipt: the complete result
            // summary checks the precision-limited diagnostic bytes as well.
            assert_eq!(
                result,
                Term::Tuple(vec![
                    Term::SmallInteger(1),
                    Term::Atom(erly_symbols::Atom::known("true")),
                    Term::Tuple(vec![
                        Term::Atom(erly_symbols::Atom::known("list")),
                        Term::SmallInteger(7),
                        Term::Integer(51_893_993),
                    ]),
                ])
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(feature = "test-observability")]
#[test]
fn real_map_construction_root_order_survives_live_collection() {
    check_map_root_operations(None, false);
}

#[cfg(feature = "test-observability")]
#[test]
fn real_map_construction_root_order_allocation_is_terminal() {
    check_map_root_operations(None, true);
}

#[cfg(feature = "test-observability")]
#[test]
fn real_map_iterator_root_operations_survive_live_collection() {
    check_map_root_operations(Some("iterator_nested_hybrid"), false);
}

#[cfg(feature = "test-observability")]
#[test]
fn real_map_iterator_root_operations_allocation_is_terminal() {
    check_map_root_operations(Some("iterator_nested_hybrid"), true);
}

#[cfg(feature = "test-observability")]
#[test]
fn real_map_iterator_binary_collision_survives_live_collection() {
    check_map_root_operations(Some("iterator_binary_pair"), false);
}

#[cfg(feature = "test-observability")]
#[test]
fn real_map_iterator_binary_collision_allocation_is_terminal() {
    check_map_root_operations(Some("iterator_binary_pair"), true);
}

#[cfg(feature = "test-observability")]
#[test]
fn real_map_iterator_union_routes_survive_live_collection() {
    check_map_root_operations(Some("iterator_routed_hybrid"), false);
}

#[cfg(feature = "test-observability")]
#[test]
fn real_map_iterator_union_routes_allocation_is_terminal() {
    check_map_root_operations(Some("iterator_routed_hybrid"), true);
}

#[cfg(feature = "test-observability")]
#[test]
fn real_ordered_map_point_query_survives_gc() {
    check_map_root_operations(Some("iterator_ordered_point"), false);
}

#[cfg(feature = "test-observability")]
#[test]
fn real_flat_map_merge_reuse_survives_live_collection() {
    check_map_root_operations(Some("flat_merge_gc"), false);
}

#[cfg(feature = "test-observability")]
#[test]
fn real_flat_map_merge_reuse_survives_moving_mailbox_ingress() {
    check_map_root_operations(Some("flat_merge_ingress"), false);
}

#[cfg(feature = "test-observability")]
fn check_map_root_operations(iterator_entry: Option<&'static str>, refuse_order_once: bool) {
    let iterator = iterator_entry.is_some();
    let binary_pair = iterator_entry == Some("iterator_binary_pair");
    // Both map producers publish Direct nodes, so iterator admission consumes
    // their stored routes rather than hashing the keys again.
    let routed = matches!(
        iterator_entry,
        Some("iterator_routed_hybrid" | "iterator_nested_hybrid")
    );
    let ordered_point = iterator_entry == Some("iterator_ordered_point");
    let ingress = iterator_entry == Some("flat_merge_ingress");
    let flat_merge = matches!(iterator_entry, Some("flat_merge_gc" | "flat_merge_ingress"));
    use erly_etf::Term;
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
            let mut bifs = dreamvm_bif_erlang::BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
            let mut fixture = None;
            let mut observer_module = None;
            let fixture_name = if iterator {
                "map_large_iteration"
            } else {
                "maps_advanced_diff"
            };
            for name in [
                "otp/erlang",
                "otp/lists",
                "otp/maps",
                fixture_name,
                "selected_counters_magic_ref",
            ] {
                let parsed =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
                let lowered =
                    dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
                let module = scheduler
                    .activate_portable_module(Arc::new(lowered))
                    .unwrap();
                if name == fixture_name {
                    fixture = Some(Arc::clone(&module));
                }
                if name == "selected_counters_magic_ref" {
                    observer_module = Some(module);
                }
            }
            let entry = scheduler
                .prepare_selected_direct_entry(
                    scheduler.atom_table().intern("await_one").unwrap(),
                    &[],
                )
                .unwrap();
            let observer = scheduler.spawn_activated_module(
                observer_module.unwrap(),
                entry,
                SpawnOpts::default(),
            );
            let entry = scheduler
                .prepare_selected_direct_entry(
                    scheduler
                        .atom_table()
                        .intern(iterator_entry.unwrap_or("constructor_nested_hybrid"))
                        .unwrap(),
                    &[],
                )
                .unwrap();
            let caller = scheduler.spawn_activated_module(
                fixture.unwrap(),
                entry,
                SpawnOpts {
                    min_heap_size: Some(if ingress { 4096 } else { 1_000_000 }),
                    ..SpawnOpts::default()
                },
            );
            PROBE.with(|probe| {
                *probe.borrow_mut() = Probe {
                    root_order_pid: Some(caller.clone()),
                    ..Probe::default()
                };
            });
            scheduler.test_surrender_slot_per_yielded_slice(true);
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut gc_before = None;
            let mut collected_while_live = false;
            let mut gc_reply = false;
            let mut result = None;
            let mut terminal_failure = false;
            let mut ingress_done = false;
            let mut ingress_pending = None;
            while (result.is_none() && !terminal_failure)
                || !gc_reply
                || scheduler.kernel.has_beam_tasks()
            {
                assert!(
                    Instant::now() < deadline,
                    "map root-operation collection deadline"
                );
                match scheduler.run_one() {
                    crate::RunResult::Yielded(pid) if pid == caller => {
                        let in_order = PROBE.with(|probe| {
                            let probe = probe.borrow();
                            if flat_merge {
                                probe.root_flat_merge_pending > 1
                            } else if ordered_point {
                                probe.root_map_value_calls > probe.root_map_value_selections
                            } else if routed {
                                probe.root_route_calls > 0
                            } else if iterator {
                                probe.root_snapshots > 0
                            } else {
                                probe.root_order_calls > 1000
                            }
                        });
                        if gc_before.is_none()
                            && in_order
                            && scheduler.kernel.test_has_resident_yielding_bif(&caller)
                        {
                            gc_before = Some(scheduler.vm_registries().gc_accounting.totals().0);
                            if ingress {
                                ingress_pending = Some(
                                    PROBE.with(|probe| probe.borrow().root_flat_merge_pending),
                                );
                                let values = Term::List {
                                    elements: (0..40_000).map(Term::Integer).collect(),
                                    tail: Box::new(Term::Nil),
                                };
                                let mut payload = scheduler
                                    .prepare_selected_direct_entry(
                                        scheduler
                                            .atom_table()
                                            .intern("flat_merge_ingress")
                                            .unwrap(),
                                        &[values],
                                    )
                                    .unwrap()
                                    .args;
                                let reference = scheduler.kernel.state.mint_ref();
                                let recipe =
                                    dreamvm_resources::OwnedMessageBuildRecipe::SocketRegistry {
                                        action: dreamvm_resources::SocketRegistryAction::Add,
                                        socket: reference,
                                    };
                                let from = dreamvm_resources::SelectedMessageFrom::Atom(
                                    erly_symbols::Atom::known("test_driver"),
                                );
                                let before = scheduler
                                    .test_selected_process_heap_observation(&caller)
                                    .unwrap();
                                let native = dreamvm_resources::OwnedMessageEnvelope::from_recipe(
                                    recipe,
                                    dreamvm_resources::StagedToken::Preserve,
                                    true,
                                    from.clone(),
                                );
                                scheduler
                                    .kernel
                                    .publish_selected_message_envelope(&caller, native, true)
                                    .unwrap()
                                    .unwrap();
                                let owned = dreamvm_resources::OwnedMessageEnvelope::new(
                                    payload.pop().unwrap(),
                                    dreamvm_resources::StagedToken::Preserve,
                                    false,
                                    from,
                                );
                                scheduler
                                    .kernel
                                    .publish_selected_message_envelope(&caller, owned, true)
                                    .unwrap()
                                    .unwrap();
                                let after = scheduler
                                    .test_selected_process_heap_observation(&caller)
                                    .unwrap();
                                assert!(
                                    after.allocated_backing_bytes > before.allocated_backing_bytes,
                                    "the owned arrival must replace the destination backing"
                                );
                                assert!(scheduler.kernel.test_has_resident_yielding_bif(&caller));
                                ingress_done = true;
                            }
                            PROBE.with(|probe| {
                                let mut probe = probe.borrow_mut();
                                if routed {
                                    probe.root_refuse_route_once = refuse_order_once;
                                } else {
                                    if binary_pair {
                                        // Construction is complete before this iterator snapshot.
                                        // Only subsequent full-hash tie comparisons count.
                                        probe.root_order_calls = 0;
                                    }
                                    probe.root_refuse_order_once = refuse_order_once;
                                }
                            });
                            assert!(
                                scheduler
                                    .kernel
                                    .test_request_major_gc(&caller, &observer, 94103)
                            );
                        }
                    }
                    crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value) => {
                        let value = dreamvm_etf::owned_to_etf(value).unwrap();
                        if pid == caller {
                            assert!(result.replace(value).is_none());
                        } else {
                            assert_eq!(pid, observer);
                            assert!(!gc_reply);
                            assert_eq!(
                                value,
                                Term::Tuple(vec![
                                    Term::Atom(erly_symbols::Atom::known("garbage_collect")),
                                    Term::Integer(94103),
                                    Term::Atom(erly_symbols::Atom::known("true")),
                                ])
                            );
                            gc_reply = true;
                        }
                    }
                    crate::RunResult::Exception(pid, failure) => {
                        if let crate::SchedulerRunError::OwnedUncaughtException(exception) = failure
                        {
                            let (class, _, reason, stacktrace) = exception.into_parts();
                            assert!(
                                refuse_order_once,
                                "unexpected map exception {class:?}: {:?}, {:?}",
                                dreamvm_etf::owned_to_etf(reason.clone()),
                                dreamvm_etf::owned_to_etf(stacktrace)
                            );
                            assert_eq!(pid, caller);
                            assert_eq!(class, dreamvm_error::Class::Error);
                            assert!(!terminal_failure);
                            assert_eq!(
                                dreamvm_etf::owned_to_etf(reason).unwrap(),
                                Term::Atom(erly_symbols::Atom::known("system_limit"))
                            );
                            terminal_failure = true;
                            assert!(!scheduler.kernel.test_has_resident_yielding_bif(&caller));
                            continue;
                        }
                        panic!("map fixture {pid:?}: {failure:?}")
                    }
                    crate::RunResult::Exited(_, reason, _) => {
                        panic!("map fixture abnormal exit: {reason:?}")
                    }
                    crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => {
                        panic!("map fixture terminated VM")
                    }
                    crate::RunResult::Drained => scheduler.park_for_io_public(1),
                    _ => {}
                }
                if let Some(before) = gc_before
                    && scheduler.vm_registries().gc_accounting.totals().0 > before
                    && scheduler.kernel.test_has_resident_yielding_bif(&caller)
                {
                    collected_while_live = true;
                }
            }
            scheduler.test_surrender_slot_per_yielded_slice(false);
            assert!(gc_before.is_some());
            assert_eq!(ingress_done, ingress);
            if let Some(before) = ingress_pending {
                assert!(
                    PROBE.with(|probe| probe.borrow().root_flat_merge_pending) > before,
                    "the original merge continues after both arrivals"
                );
            }
            if !refuse_order_once {
                assert!(collected_while_live);
            }
            assert_eq!(terminal_failure, refuse_order_once);
            assert!(!scheduler.kernel.test_has_resident_yielding_bif(&caller));
            assert!(!scheduler.kernel.has_beam_tasks());
            assert!(gc_reply);
            assert_eq!(
                result,
                if refuse_order_once {
                    None
                } else {
                    Some(Term::Atom(erly_symbols::Atom::known("true")))
                }
            );
            PROBE.with(|probe| {
                let probe = probe.borrow();
                if iterator {
                    if flat_merge {
                        assert!(probe.root_flat_merge_pending > 1);
                    } else if ordered_point {
                        assert!(probe.root_map_value_calls > probe.root_map_value_selections);
                        assert_eq!(probe.root_map_value_selections, 4);
                    } else if routed {
                        assert!(probe.root_route_calls > 0);
                        assert_eq!(
                            probe.root_map_next_hash_calls, 0,
                            "stored map_next routes need no key rehash"
                        );
                        if !refuse_order_once {
                            // keys/values and ordered iterator keys retain the
                            // full-enumeration snapshot hash consumer.
                            assert!(probe.root_hash_calls > 0);
                        }
                        assert!(!probe.root_refuse_route_once);
                    } else {
                        assert!(probe.root_hash_calls > 0);
                    }
                    if binary_pair {
                        assert!(probe.root_order_calls > 0);
                    }
                    if !refuse_order_once && !ordered_point && !flat_merge {
                        assert!(probe.root_order_calls > 0);
                    }
                } else {
                    assert!(probe.root_order_calls > 1000);
                }
                assert_eq!(probe.root_semantic_calls, 0);
                assert!(
                    !probe.root_refuse_order_once,
                    "the actual comparator consumed the terminal refusal"
                );
            });
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Private Service preserves its positive allowance; ordinary or collection
/// exhaustion may open another turn while the original BIF invocation lives.
/// The comparison refusal also retains its source through a requested major GC.
#[cfg(feature = "test-observability")]
#[test]
fn erlang_subtract_retains_low_budget_across_physical_cuts_and_retry() {
    use erly_etf::Term;
    for (initial_budget, small_left, refuse) in
        [(0, false, false), (1, false, false), (1, true, true)]
    {
        std::thread::Builder::new()
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(move || {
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
                for name in ["otp/erlang", "bif_reduction_cost"] {
                    let parsed =
                        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
                            .unwrap();
                    let lowered =
                        dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
                    let module = scheduler
                        .activate_portable_module(Arc::new(lowered))
                        .unwrap();
                    if name == "bif_reduction_cost" {
                        fixture = Some(module);
                    }
                }
                let left_len = if small_left { 16 } else { 17 };
                let left_elements = if small_left {
                    (1..=16).map(Term::SmallInteger).collect::<Vec<_>>()
                } else {
                    vec![Term::SmallInteger(1); left_len]
                };
                let expected = Term::List {
                    elements: if small_left {
                        left_elements[1..].to_vec()
                    } else {
                        left_elements.clone()
                    },
                    tail: Box::new(Term::Nil),
                };
                let left = Term::List {
                    elements: left_elements,
                    tail: Box::new(Term::Nil),
                };
                let mut right_elements = vec![Term::SmallInteger(99); 17];
                if small_left {
                    // Losing this retained head on refusal would leave 1 in
                    // the result, so an advanced cursor cannot mask the bug.
                    right_elements[0] = Term::SmallInteger(1);
                }
                let right = Term::List {
                    elements: right_elements,
                    tail: Box::new(Term::Nil),
                };
                let entry = scheduler
                    .prepare_selected_direct_entry(
                        scheduler
                            .atom_table()
                            .intern("erlang_subtract_tail")
                            .unwrap(),
                        &[left.clone(), right],
                    )
                    .unwrap();
                let caller = scheduler.spawn_activated_module(
                    fixture.unwrap(),
                    entry,
                    SpawnOpts {
                        min_heap_size: Some(1_000_000),
                        ..SpawnOpts::default()
                    },
                );
                PROBE.with(|probe| {
                    probe.borrow_mut().subtract = Some(SubtractProbe {
                        pid: caller.clone(),
                        initial_budget,
                        resumes: Vec::new(),
                        traps: Vec::new(),
                        reductions: 0,
                        body: None,
                        refuse_comparison: refuse,
                        refused: false,
                    })
                });
                scheduler.test_surrender_slot_per_yielded_slice(true);
                let collections_before = scheduler.kernel.gc_accounting.totals().0;
                let mut requested_gc = false;
                let deadline = Instant::now() + Duration::from_secs(60);
                let result = loop {
                    assert!(
                        Instant::now() < deadline,
                        "erlang subtraction low-budget deadline"
                    );
                    let step = scheduler.run_one();
                    if matches!(&step, crate::RunResult::Yielded(pid) if pid == &caller)
                        && !requested_gc
                        && PROBE.with(|probe| probe.borrow().subtract.as_ref().unwrap().refused)
                    {
                        assert!(scheduler.test_request_major_gc(&caller, &caller, 71));
                        requested_gc = true;
                    }
                    match step {
                        crate::RunResult::Exited(
                            pid,
                            crate::SchedulerExitReason::Normal,
                            value,
                        ) if pid == caller => {
                            break dreamvm_etf::owned_to_etf(value).unwrap();
                        }
                        crate::RunResult::Exception(pid, error) => {
                            panic!("subtraction {pid:?}: {error:?}")
                        }
                        crate::RunResult::Drained => scheduler.park_for_io_public(1),
                        _ => {}
                    }
                };
                scheduler.test_surrender_slot_per_yielded_slice(false);
                assert_eq!(result, expected);
                PROBE.with(|probe| {
                    let mut probe = probe.borrow_mut();
                    let probe = probe.subtract.take().unwrap();
                    // The first removal leaves 15 survivors. With budget 1,
                    // the first two RHS cells overshoot 16 checks and settle 1;
                    // the remaining 15 cells settle floor(225 / 16) = 14.
                    assert_eq!(
                        probe.reductions,
                        if small_left { 15 } else { 3 },
                        "OTP phase receipt"
                    );
                    assert_eq!(probe.traps.len(), 1, "one genuine logical trap");
                    assert_eq!(probe.resumes[0].before, initial_budget);
                    let index = probe.traps[0];
                    let mut retained_service = false;
                    for pair in probe.resumes[..=index].windows(2) {
                        let [prior, next] = pair else { unreachable!() };
                        let remaining = prior
                            .after
                            .saturating_sub(i32::try_from(prior.public_cost).unwrap());
                        if prior.turn == next.turn {
                            assert!(
                                next.before <= remaining,
                                "same-turn allowance grows: {:?}",
                                probe.resumes
                            );
                        } else {
                            assert!(next.turn > prior.turn);
                            // This fixture seeds at most one reduction. Every
                            // real collection costs at least one, so a GC can
                            // exhaust that remaining allowance before reentry.
                            assert!(
                                remaining <= 0
                                    || (remaining <= 1 && next.collections > prior.collections),
                                "only exhaustion can end the retained turn: {:?}",
                                probe.resumes
                            );
                        }
                        if remaining > 0 && prior.collections == next.collections {
                            assert_eq!(
                                next.turn, prior.turn,
                                "private Service cannot refill: {:?}",
                                probe.resumes
                            );
                            retained_service = true;
                        }
                    }
                    if initial_budget > 0 && !refuse {
                        assert!(
                            retained_service,
                            "the real body crosses a positive-budget Service cut"
                        );
                    }
                    assert_eq!(
                        probe.resumes[index + 1].before,
                        dreamvm_interp::LatencyPolicy::SLOT_BUDGET,
                        "logical exhaustion forces a fresh ordinary schedule entry"
                    );
                    assert_eq!(probe.refused, refuse);
                    assert!(!probe.refuse_comparison);
                });
                if refuse {
                    assert!(requested_gc);
                    assert!(
                        scheduler.kernel.gc_accounting.totals().0 > collections_before,
                        "the retained pending comparison survives an actual collection"
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

#[test]
fn drain_byte_list_prefix_crc32_iolist_and_matches_real_beam() {
    use erly_etf::Term;
    let Some(erlc) = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()
        .and_then(|otp| otp.executable("erlc").ok())
    else {
        eprintln!("skipping: pinned OTP erlc not installed");
        return;
    };
    let directory = std::env::temp_dir().join(format!(
        "dreamvm-wave2-drain-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let source = directory.join("wave2_drain_test.erl");
    std::fs::write(
        &source,
        "-module(wave2_drain_test).\n\
         -export([crc32/1, iolist_to_binary/1, list_to_binary/1, matches/2]).\n\
         crc32(X) -> erlang:crc32(X).\n\
         iolist_to_binary(X) -> erlang:iolist_to_binary(X).\n\
         list_to_binary(X) -> erlang:list_to_binary(X).\n\
         matches(S, P) -> binary:matches(S, P).\n",
    )
    .unwrap();
    assert!(
        std::process::Command::new(erlc)
            .arg("-o")
            .arg(&directory)
            .arg(&source)
            .status()
            .unwrap()
            .success()
    );
    let beam_bytes = std::fs::read(directory.join("wave2_drain_test.beam")).unwrap();
    let _ = std::fs::remove_dir_all(&directory);

    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let mut bifs = dreamvm_bif_erlang::BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();

            for name in ["otp/erlang", "otp/binary"] {
                let parsed =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
                let lowered =
                    dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
                scheduler
                    .activate_portable_module(Arc::new(lowered))
                    .unwrap();
            }
            let test_mod = {
                let parsed = dreamvm_loader::parse_beam(&beam_bytes).unwrap();
                let lowered =
                    dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
                scheduler
                    .activate_portable_module(Arc::new(lowered))
                    .unwrap()
            };

            let run_call = |sched: &mut crate::Scheduler,
                            module: &Arc<_>,
                            func: &str,
                            arg: &Term|
             -> Option<Term> {
                let entry = sched
                    .prepare_selected_direct_entry(
                        sched.atom_table().intern(func).unwrap(),
                        std::slice::from_ref(arg),
                    )
                    .unwrap();
                let pid = sched.spawn_activated_module(
                    Arc::clone(module),
                    entry,
                    SpawnOpts {
                        min_heap_size: Some(80_000),
                        ..SpawnOpts::default()
                    },
                );
                sched
                    .run_entry(&pid)
                    .ok()
                    .map(|owned| dreamvm_etf::owned_to_etf(owned).unwrap())
            };
            let run_call2 = |sched: &mut crate::Scheduler,
                             module: &Arc<_>,
                             func: &str,
                             args: &[Term]|
             -> Option<Term> {
                let entry = sched
                    .prepare_selected_direct_entry(sched.atom_table().intern(func).unwrap(), args)
                    .unwrap();
                let pid = sched.spawn_activated_module(
                    Arc::clone(module),
                    entry,
                    SpawnOpts {
                        min_heap_size: Some(80_000),
                        ..SpawnOpts::default()
                    },
                );
                sched
                    .run_entry(&pid)
                    .ok()
                    .map(|owned| dreamvm_etf::owned_to_etf(owned).unwrap())
            };

            let raw_bytes: Vec<u8> = (0..10_500).map(|i| (i % 256) as u8).collect();
            let charlist = Term::List {
                elements: raw_bytes.iter().map(|&b| Term::SmallInteger(b)).collect(),
                tail: Box::new(Term::Nil),
            };
            let expected_crc = run_call(
                &mut scheduler,
                &test_mod,
                "crc32",
                &Term::Binary(raw_bytes.clone()),
            )
            .unwrap();

            assert_eq!(
                run_call(&mut scheduler, &test_mod, "crc32", &charlist).unwrap(),
                expected_crc
            );
            assert_eq!(
                run_call(&mut scheduler, &test_mod, "iolist_to_binary", &charlist).unwrap(),
                Term::Binary(raw_bytes.clone())
            );
            assert_eq!(
                run_call(&mut scheduler, &test_mod, "list_to_binary", &charlist).unwrap(),
                Term::Binary(raw_bytes)
            );

            // Mixed iolist > 64 elements with embedded binaries and bytes.
            let mut mixed_elems: Vec<Term> = (0..100).map(Term::SmallInteger).collect();
            mixed_elems.push(Term::Binary(vec![201, 202, 203, 204]));
            for b in 101..250 {
                mixed_elems.push(Term::SmallInteger(b));
            }
            let mut expected_mixed: Vec<u8> = (0..100).collect();
            expected_mixed.extend_from_slice(&[201, 202, 203, 204]);
            expected_mixed.extend(101..250);
            let mixed = Term::List {
                elements: mixed_elems,
                tail: Box::new(Term::Nil),
            };
            let expected_mixed_crc = run_call(
                &mut scheduler,
                &test_mod,
                "crc32",
                &Term::Binary(expected_mixed.clone()),
            )
            .unwrap();
            assert_eq!(
                run_call(&mut scheduler, &test_mod, "crc32", &mixed).unwrap(),
                expected_mixed_crc
            );
            assert_eq!(
                run_call(&mut scheduler, &test_mod, "iolist_to_binary", &mixed).unwrap(),
                Term::Binary(expected_mixed.clone())
            );
            assert_eq!(
                run_call(&mut scheduler, &test_mod, "list_to_binary", &mixed).unwrap(),
                Term::Binary(expected_mixed)
            );

            // Ensure top_cells / singleton_binary edge cases around drained prefixes match OTP.
            let leading_bin = Term::List {
                elements: vec![Term::Binary(vec![201, 202]), Term::SmallInteger(65)],
                tail: Box::new(Term::Nil),
            };
            assert_eq!(
                run_call(&mut scheduler, &test_mod, "iolist_to_binary", &leading_bin).unwrap(),
                Term::Binary(vec![201, 202, 65])
            );
            let mut long_leading_elems = vec![Term::Binary(vec![201, 202])];
            long_leading_elems.extend((0..80).map(Term::SmallInteger));
            let long_leading = Term::List {
                elements: long_leading_elems,
                tail: Box::new(Term::Nil),
            };
            let mut expected_long_leading = vec![201, 202];
            expected_long_leading.extend(0..80);
            assert_eq!(
                run_call(&mut scheduler, &test_mod, "iolist_to_binary", &long_leading).unwrap(),
                Term::Binary(expected_long_leading)
            );

            // Out-of-range byte & improper tail after a byte prefix must still raise badarg.
            for bad_list in [
                Term::List {
                    elements: vec![Term::SmallInteger(65), Term::Integer(256)],
                    tail: Box::new(Term::Nil),
                },
                Term::List {
                    elements: vec![Term::SmallInteger(65), Term::Integer(-1)],
                    tail: Box::new(Term::Nil),
                },
                Term::List {
                    elements: vec![Term::SmallInteger(65), Term::SmallInteger(66)],
                    tail: Box::new(Term::SmallInteger(67)),
                },
            ] {
                assert!(run_call(&mut scheduler, &test_mod, "crc32", &bad_list).is_none());
                assert!(
                    run_call(&mut scheduler, &test_mod, "iolist_to_binary", &bad_list).is_none()
                );
                assert!(run_call(&mut scheduler, &test_mod, "list_to_binary", &bad_list).is_none());
            }

            // Multi-slice binary:matches/2 (> 2_000 matches) exercises non-Nil prepend_match_pairs.
            let int_term = |v: i32| u8::try_from(v).map_or(Term::Integer(v), Term::SmallInteger);
            let subject = Term::Binary(vec![b'a'; 5_000]);
            let needle = Term::Binary(vec![b'a']);
            let expected_matches = Term::List {
                elements: (0..5_000)
                    .map(|pos| Term::Tuple(vec![int_term(pos), Term::SmallInteger(1)]))
                    .collect(),
                tail: Box::new(Term::Nil),
            };
            assert_eq!(
                run_call2(&mut scheduler, &test_mod, "matches", &[subject, needle]).unwrap(),
                expected_matches
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
