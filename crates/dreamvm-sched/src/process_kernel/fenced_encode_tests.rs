//! Observe the original encoder and heap across real scheduler slices.
use super::*;
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifStep, YieldingResumeContext, YieldingResumeDestination,
    YieldingResumeFailure, YieldingResumeTerminal,
};
use std::cell::RefCell;

#[derive(Default)]
struct Probe {
    pid: Option<DreamPid>,
    publication: Option<dreamvm_term::RegionRootScanIdentity>,
    source: Option<dreamvm_term::ExecutionWord>,
    roots: Option<usize>,
    fenced_slices: usize,
    zero_charge_slices: usize,
    resume_fcalls: Vec<i32>,
    body_address: Option<usize>,
    refuse_output: bool,
    refusal_armed: bool,
    initial_budget: Option<i32>,
    charged_steps: Vec<u32>,
    sort_traps: Vec<(u32, usize)>,
    reader_calls: usize,
    option_refusal_pending: bool,
    option_refusals: usize,
    refusal_returned: bool,
}
thread_local! {
    static PROBE: RefCell<Probe> = RefCell::new(Probe::default());
}
struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        PROBE.with(|probe| *probe.borrow_mut() = Probe::default());
        yielding_plan_refusal::reset();
        dreamvm_bif_erlang::test_set_etf_encode_synchronous_admission(true);
    }
}

pub(super) fn targets_encode(destination: &RunningYieldingResumeDestination<'_, '_>) -> bool {
    PROBE.with(|probe| probe.borrow().pid.as_ref() == Some(&destination.task.interp.pid))
}

pub(super) fn note_reader(destination: &RunningYieldingResumeDestination<'_, '_>) {
    if targets_encode(destination) {
        PROBE.with(|probe| probe.borrow_mut().reader_calls += 1);
    }
}

pub(super) fn refuse_option_root(destination: &RunningYieldingResumeDestination<'_, '_>) -> bool {
    if !targets_encode(destination) {
        return false;
    }
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        let refuse = std::mem::take(&mut probe.option_refusal_pending);
        probe.option_refusals += usize::from(refuse);
        refuse
    })
}

fn observe_fenced_source(destination: &mut RunningYieldingResumeDestination<'_, '_>) {
    if !destination.heap_scope.is_encode_fenced() {
        return;
    }
    let publication = destination
        .heap_scope
        .test_encode_publication(destination.resident.context.state.term_domain_lease())
        .unwrap();
    let source = destination
        .task
        .interp
        .resident_yielding_bif_origin()
        .unwrap()
        .1[0];
    let mut word = None;
    destination
        .with_etf_encode_reader(source, &mut |_reader, source, _remaining, _admit_output| {
            word = Some(source);
            Ok(true)
        })
        .unwrap();
    let (x_extent, y_extent) = destination.task.interp.suspended_execution_root_extents();
    let roots = destination
        .task
        .interp
        .execution_root_counts(
            dreamvm_interp::InterpreterExecutionRootLifecycle::Running { x_extent, y_extent },
            false,
        )
        .get(dreamvm_interp::InterpreterExecutionRootRole::YieldingBif);
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if let Some(original) = &probe.publication {
            assert!(
                original.same_publication(&publication),
                "raw frames retain the actual publication"
            );
            assert_eq!(
                probe.source, word,
                "the original descriptor word is unchanged"
            );
            assert_eq!(
                probe.roots,
                Some(roots),
                "raw traversal admits no child roots"
            );
        } else {
            probe.publication = Some(publication);
            probe.source = word;
            probe.roots = Some(roots);
        }
        probe.fenced_slices += 1;
    });
}

pub(super) fn resume_observing_encode(
    continuation: &mut dyn YieldingBifContinuation,
    destination: &mut RunningYieldingResumeDestination<'_, '_>,
) -> (
    Result<YieldingBifStep, YieldingResumeFailure>,
    YieldingResumeTerminal,
) {
    observe_fenced_source(destination);
    let address = core::ptr::from_mut(continuation).cast::<()>() as usize;
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        assert_eq!(
            *probe.body_address.get_or_insert(address),
            address,
            "original continuation custody"
        );
        if probe.resume_fcalls.is_empty()
            && let Some(remaining) = probe.initial_budget
        {
            destination.task.interp.fcalls = remaining;
        }
        probe.resume_fcalls.push(destination.task.interp.fcalls);
        if probe.refuse_output && !probe.refusal_armed {
            yielding_plan_refusal::arm();
            probe.refusal_armed = true;
        }
    });
    let refused_before = yielding_plan_refusal::snapshot().1;
    let option_refusals_before = PROBE.with(|probe| probe.borrow().option_refusals);
    let comparisons_before = dreamvm_term::storage_access_observation::snapshot().order_comparisons;
    let mut context = YieldingResumeContext::new(destination);
    let step = continuation.resume(&mut context);
    let terminal = context.into_terminal();
    if let Ok(YieldingBifStep::Yielded { reductions }) = &step
        && *reductions != 0
        && dreamvm_term::storage_access_observation::snapshot().order_comparisons
            > comparisons_before
    {
        assert!(destination.heap_scope.is_encode_fenced());
        assert!(matches!(terminal, YieldingResumeTerminal::Active));
        PROBE.with(|probe| {
            let mut probe = probe.borrow_mut();
            let host_yields = probe.zero_charge_slices;
            probe.sort_traps.push((*reductions, host_yields));
        });
    }
    if let Ok(YieldingBifStep::Yielded { reductions } | YieldingBifStep::Complete { reductions }) =
        &step
        && *reductions != 0
    {
        PROBE.with(|probe| probe.borrow_mut().charged_steps.push(*reductions));
    }
    if PROBE.with(|probe| probe.borrow().option_refusals) != option_refusals_before {
        assert!(
            matches!(step, Ok(YieldingBifStep::Yielded { reductions: 0 })),
            "a tuple-option admission refusal returns immediately at zero debit"
        );
    }
    if yielding_plan_refusal::snapshot().1 != refused_before {
        assert!(
            matches!(step, Ok(YieldingBifStep::Yielded { reductions: 0 })),
            "one actual installer refusal immediately returns custody without an internal retry"
        );
        assert!(matches!(terminal, YieldingResumeTerminal::Active));
        PROBE.with(|probe| probe.borrow_mut().refusal_returned = true);
    }
    if matches!(step, Ok(YieldingBifStep::Yielded { reductions: 0 })) {
        PROBE.with(|probe| probe.borrow_mut().zero_charge_slices += 1);
    }
    observe_fenced_source(destination);
    (step, terminal)
}

#[test]
fn real_encoder_retains_original_publication_and_root_slab_across_host_yields() {
    use erly_etf::Term;
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let _reset = Reset;
            dreamvm_bif_erlang::test_set_etf_encode_synchronous_admission(false);
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let mut bifs = dreamvm_bif_erlang::BifTable::new();
            bifs.extend_process_bif_resolver();
            let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "counters_magic_ref_etf",
            ))
            .unwrap();
            let lowered = dreamvm_ir::lower(&parsed, &bifs).unwrap();
            let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
            let module = scheduler
                .activate_portable_module(Arc::new(lowered))
                .unwrap();
            let term = Term::List {
                elements: (0..8192).map(|i| Term::Integer(i + 256)).collect(),
                tail: Box::new(Term::Nil),
            };
            let expected = erly_etf::encode_with_prefix(&term);
            let entry = scheduler
                .prepare_selected_direct_entry(
                    scheduler.atom_table().intern("encode1_tail").unwrap(),
                    &[term],
                )
                .unwrap();
            let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
            PROBE.with(|probe| {
                let mut probe = probe.borrow_mut();
                probe.pid = Some(pid.clone());
                probe.refuse_output = true;
            });
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut refusal_surrendered = false;
            loop {
                assert!(
                    Instant::now() < deadline,
                    "fenced encoding absolute deadline"
                );
                let result = scheduler.run_one();
                if !refusal_surrendered && PROBE.with(|probe| probe.borrow().refusal_returned) {
                    assert!(
                        matches!(&result, crate::RunResult::Yielded(exited) if *exited == pid),
                        "the refused installer hands the physical slot back before retry"
                    );
                    refusal_surrendered = true;
                }
                match result {
                    crate::RunResult::Exited(exited, crate::SchedulerExitReason::Normal, value)
                        if exited == pid =>
                    {
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(value).unwrap(),
                            Term::Binary(expected)
                        );
                        break;
                    }
                    crate::RunResult::Exception(exited, error) if exited == pid => {
                        panic!("fenced encoding: {error:?}")
                    }
                    crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => {
                        panic!("fenced encoding stopped VM")
                    }
                    _ => {}
                }
            }
            PROBE.with(|probe| {
                let probe = probe.borrow();
                assert!(probe.fenced_slices > 2);
                assert!(probe.zero_charge_slices > 2);
                assert!(refusal_surrendered);
                assert_eq!(yielding_plan_refusal::snapshot(), (false, 1));
                assert_eq!(
                    probe.roots,
                    Some(2),
                    "only the source seed and original BIF argument remain"
                );
            });
        })
        .unwrap()
        .join()
        .unwrap();
}

fn with_fixture(
    test: impl FnOnce(&mut crate::Scheduler, Arc<dreamvm_code_server::ActivatedExecutionModule>)
    + Send
    + 'static,
) {
    with_named_fixture("counters_magic_ref_etf", test);
}

fn with_named_fixture(
    fixture: &'static str,
    test: impl FnOnce(&mut crate::Scheduler, Arc<dreamvm_code_server::ActivatedExecutionModule>)
    + Send
    + 'static,
) {
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let _reset = Reset;
            dreamvm_bif_erlang::test_set_etf_encode_synchronous_admission(false);
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let mut bifs = dreamvm_bif_erlang::BifTable::new();
            bifs.extend_process_bif_resolver();
            let parsed =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture)).unwrap();
            let lowered = dreamvm_ir::lower(&parsed, &bifs).unwrap();
            let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
            let module = scheduler
                .activate_portable_module(Arc::new(lowered))
                .unwrap();
            test(&mut scheduler, module);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn real_encode_options_keep_first_tiny_budget_through_refusal_and_host_refill() {
    use erly_etf::Term;
    use erly_symbols::Atom;
    with_fixture(|scheduler, module| {
        scheduler.test_surrender_slot_per_yielded_slice(true);
        let term = Term::List {
            elements: (0..8192).map(|i| Term::Integer(i + 256)).collect(),
            tail: Box::new(Term::Nil),
        };
        let mut options = vec![Term::Tuple(vec![
            Term::Atom(Atom::known("minor_version")),
            Term::SmallInteger(2),
        ])];
        options.extend((0..1500).map(|_| Term::Atom(Atom::known("deterministic"))));
        let entry = scheduler
            .prepare_selected_direct_entry(
                scheduler.atom_table().intern("encode2_tail").unwrap(),
                &[
                    term,
                    Term::List {
                        elements: options,
                        tail: Box::new(Term::Nil),
                    },
                ],
            )
            .unwrap();
        let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
        PROBE.with(|probe| {
            let mut probe = probe.borrow_mut();
            probe.pid = Some(pid.clone());
            probe.initial_budget = Some(7);
            probe.option_refusal_pending = true;
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(
                Instant::now() < deadline,
                "option allowance absolute deadline"
            );
            match scheduler.run_one() {
                crate::RunResult::Exited(exited, crate::SchedulerExitReason::Normal, _)
                    if exited == pid =>
                {
                    break;
                }
                crate::RunResult::Exception(exited, error) if exited == pid => {
                    panic!("long options: {error:?}")
                }
                crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => {
                    panic!("long options stopped VM")
                }
                _ => {}
            }
        }
        PROBE.with(|probe| {
            let probe = probe.borrow();
            assert_eq!(probe.option_refusals, 1);
            assert_eq!(probe.resume_fcalls[0], 7);
            assert!(
                probe.resume_fcalls[1..].contains(&4000),
                "real physical slot refill occurs"
            );
            assert_eq!(
                probe.charged_steps.first(),
                Some(&7),
                "first work trap exhausts only original allowance"
            );
            assert!(probe.fenced_slices > 2);
        });
    });
}

#[test]
fn real_improper_list_prefix_keeps_tiny_budget_across_refill() {
    use erly_etf::Term;
    with_fixture(|scheduler, module| {
        scheduler.test_surrender_slot_per_yielded_slice(true);
        let mut elements = vec![Term::SmallInteger(42); 512];
        elements.extend([Term::Integer(256), Term::SmallInteger(99)]);
        let term = Term::List {
            elements,
            tail: Box::new(Term::SmallInteger(7)),
        };
        let expected = erly_etf::encode_with_prefix(&term);
        let entry = scheduler
            .prepare_selected_direct_entry(
                scheduler.atom_table().intern("encode1_tail").unwrap(),
                &[term],
            )
            .unwrap();
        let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
        PROBE.with(|probe| {
            let mut probe = probe.borrow_mut();
            probe.pid = Some(pid.clone());
            probe.initial_budget = Some(7);
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(Instant::now() < deadline, "improper list encoding deadline");
            match scheduler.run_one() {
                crate::RunResult::Exited(exited, crate::SchedulerExitReason::Normal, value)
                    if exited == pid =>
                {
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).unwrap(),
                        Term::Binary(expected)
                    );
                    break;
                }
                crate::RunResult::Exception(exited, error) if exited == pid => {
                    panic!("improper list encoding: {error:?}")
                }
                crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => {
                    panic!("improper list encoding stopped VM")
                }
                _ => {}
            }
        }
        PROBE.with(|probe| {
            let probe = probe.borrow();
            assert_eq!(probe.resume_fcalls[0], 7);
            assert_eq!(probe.charged_steps.first(), Some(&7));
            assert!(probe.resume_fcalls[1..].contains(&4000));
        });
    });
}

#[test]
fn real_deterministic_map_sort_keeps_tiny_budget_across_host_refills() {
    use erly_etf::Term;
    use erly_symbols::Atom;
    with_named_fixture("fenced_etf_encode", |scheduler, module| {
        scheduler.test_surrender_slot_per_yielded_slice(true);
        // Size-first traversal fits the original 256 work units. Its frame
        // walk still crosses host yields before deterministic sorting spends
        // the remaining allowance, so the first semantic trap is in sorting.
        let pairs: Vec<_> = (256..320)
            .map(|key| {
                (
                    Term::Tuple(vec![Term::Integer(key)]),
                    Term::SmallInteger(42),
                )
            })
            .collect();
        let expected = erly_etf::encode_with_prefix(&Term::Map(pairs.clone()));
        let entry = scheduler
            .prepare_selected_direct_entry(
                scheduler.atom_table().intern("encode").unwrap(),
                &[
                    Term::Map(pairs.into_iter().rev().collect()),
                    Term::List {
                        elements: vec![Term::Atom(Atom::known("deterministic"))],
                        tail: Box::new(Term::Nil),
                    },
                ],
            )
            .unwrap();
        let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
        PROBE.with(|probe| {
            let mut probe = probe.borrow_mut();
            probe.pid = Some(pid.clone());
            probe.initial_budget = Some(8);
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(Instant::now() < deadline, "map sort absolute deadline");
            match scheduler.run_one() {
                crate::RunResult::Exited(exited, crate::SchedulerExitReason::Normal, value)
                    if exited == pid =>
                {
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).unwrap(),
                        Term::Binary(expected)
                    );
                    break;
                }
                crate::RunResult::Exception(exited, error) if exited == pid => {
                    panic!("deterministic map sort: {error:?}")
                }
                crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => {
                    panic!("deterministic map sort stopped VM")
                }
                _ => {}
            }
        }
        PROBE.with(|probe| {
            let probe = probe.borrow();
            assert_eq!(probe.resume_fcalls[0], 8);
            assert!(probe.resume_fcalls[1..].contains(&4000));
            assert_eq!(probe.charged_steps.first(), Some(&8));
            let &(reductions, host_yields) = probe
                .sort_traps
                .first()
                .expect("the real comparator runs before the first paid sort trap");
            assert_eq!(reductions, 8, "host refills retain the original allowance");
            assert!(
                host_yields >= 1,
                "size traversal crosses a real host refill before sorting"
            );
            assert!(probe.fenced_slices > 2);
        });
    });
}

#[test]
fn real_encode_malformed_options_refuse_before_source_projection_or_fencing() {
    use erly_etf::Term;
    use erly_symbols::Atom;
    with_fixture(|scheduler, module| {
        let options = Term::List {
            elements: vec![Term::Atom(
                Atom::from_utf8(b"invalid_encode_option").unwrap(),
            )],
            tail: Box::new(Term::Nil),
        };
        let entry = scheduler
            .prepare_selected_direct_entry(
                scheduler.atom_table().intern("encode2_tail").unwrap(),
                &[Term::Binary(vec![0x5a; 1024]), options],
            )
            .unwrap();
        let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
        PROBE.with(|probe| probe.borrow_mut().pid = Some(pid.clone()));
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(
                Instant::now() < deadline,
                "option refusal absolute deadline"
            );
            match scheduler.run_one() {
                crate::RunResult::Exception(exited, _) if exited == pid => break,
                crate::RunResult::Exited(exited, reason, _) if exited == pid => {
                    panic!("malformed options returned: {reason:?}")
                }
                crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => {
                    panic!("malformed options stopped VM")
                }
                _ => {}
            }
        }
        PROBE.with(|probe| {
            let probe = probe.borrow();
            assert_eq!(probe.reader_calls, 0);
            assert_eq!(probe.fenced_slices, 0);
        });
    });
}

fn produce_compound_owned_source(
    scheduler: &mut crate::Scheduler,
    module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: &str,
    deadline: Instant,
) -> dreamvm_term::OwnedTerm {
    let entry = scheduler
        .prepare_selected_direct_entry(
            scheduler.atom_table().intern(function).unwrap(),
            &[erly_etf::Term::Binary(vec![0x5a; 512])],
        )
        .unwrap();
    let producer = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
    loop {
        assert!(
            Instant::now() < deadline,
            "compound source production deadline"
        );
        match scheduler.run_one() {
            crate::RunResult::Exited(exited, crate::SchedulerExitReason::Normal, value)
                if exited == producer =>
            {
                return value;
            }
            crate::RunResult::Exception(exited, error) if exited == producer => {
                panic!("compound source production: {error:?}")
            }
            _ => {}
        }
    }
}

#[test]
fn real_fenced_encoder_defers_owned_arrival_and_gc_but_processes_following_kill() {
    use erly_etf::Term;
    use erly_symbols::Atom;
    with_fixture(|scheduler, module| {
        scheduler.test_surrender_slot_per_yielded_slice(true);
        let deadline = Instant::now() + Duration::from_secs(30);
        let payload =
            produce_compound_owned_source(scheduler, module.clone(), "encode1_tail", deadline);
        let source = Term::List {
            elements: (0..16_384)
                .map(|value| Term::Integer(value + 256))
                .collect(),
            tail: Box::new(Term::Nil),
        };
        let entry = scheduler
            .prepare_selected_direct_entry(
                scheduler.atom_table().intern("encode1_tail").unwrap(),
                &[source],
            )
            .unwrap();
        let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
        PROBE.with(|probe| probe.borrow_mut().pid = Some(pid.clone()));
        while PROBE.with(|probe| probe.borrow().fenced_slices) == 0 {
            assert!(
                Instant::now() < deadline,
                "original fence admission deadline"
            );
            match scheduler.run_one() {
                crate::RunResult::Exception(exited, error) if exited == pid => {
                    panic!("original fence admission: {error:?}")
                }
                crate::RunResult::Exited(exited, _, _) if exited == pid => {
                    panic!("large encoding completed before its actual fence was observed")
                }
                _ => {}
            }
        }
        let before = scheduler
            .test_selected_process_heap_observation(&pid)
            .unwrap();
        let slices = PROBE.with(|probe| probe.borrow().fenced_slices);
        assert!(scheduler.test_deliver_owned_message(&pid, payload));
        assert!(scheduler.test_request_major_gc(&pid, &pid, 77));
        let yielded = scheduler.run_one();
        assert!(matches!(yielded, crate::RunResult::Yielded(ref yielded) if *yielded == pid));
        assert!(
            PROBE.with(|probe| probe.borrow().fenced_slices) > slices,
            "codec progress passes deferred data and collection work"
        );
        let after = scheduler
            .test_selected_process_heap_observation(&pid)
            .unwrap();
        assert_eq!(
            before.allocated_backing_bytes,
            after.allocated_backing_bytes
        );
        assert_eq!(
            before.live_words, after.live_words,
            "compound arrival does not install target heap words while fenced"
        );
        assert_eq!(before.total_heap_size, after.total_heap_size);
        assert!(scheduler.test_has_resident_yielding_bif(&pid));
        let watcher = scheduler.test_admit_resident(SpawnOpts::default());
        let monitor_ref = scheduler.vm_identity_domain().mint_ref([91, 0, 0]).unwrap();
        scheduler.test_with_resident_ops(|residents| {
            residents
                .monitor(&watcher, &pid, monitor_ref.clone())
                .unwrap();
        });
        scheduler
            .test_with_resident_mut_preserving_membership(&pid, |process| {
                process.push_signal(dreamvm_process::Signal::Exit {
                    from: pid.clone(),
                    origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
                    reason: dreamvm_process::ExitReason::Kill,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
            })
            .expect("the original fenced receiver remains live");
        // A parked control-service exit need not return a dispatch result.
        // Observe the ordinary monitor fanout to prove its exact reason.
        let down = loop {
            assert!(Instant::now() < deadline, "fenced kill terminal deadline");
            match scheduler.run_one() {
                crate::RunResult::Exited(
                    exited,
                    crate::SchedulerExitReason::Abnormal(reason),
                    _,
                ) if exited == pid => {
                    assert_eq!(
                        reason.as_portable_atom().map(|atom| atom.as_str()),
                        Some("killed")
                    );
                }
                crate::RunResult::Exited(exited, _, _) if exited == pid => {
                    panic!("kill must precede encoding completion")
                }
                crate::RunResult::Exception(exited, error) if exited == pid => {
                    panic!("fenced kill terminal: {error:?}")
                }
                _ => {}
            }
            match scheduler.test_take_mailbox_message(&watcher) {
                Ok(Some(down)) => break down,
                Ok(None)
                | Err(crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                    dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                )) => {}
                Err(error) => panic!("fenced kill monitor: {error:?}"),
            }
        };
        assert_eq!(
            dreamvm_etf::owned_to_etf(down).unwrap(),
            Term::Tuple(vec![
                Term::Atom(Atom::known("DOWN")),
                Term::Reference(monitor_ref.to_erly()),
                Term::Atom(Atom::known("process")),
                Term::Pid(pid.to_erly()),
                Term::Atom(Atom::known("killed")),
            ]),
        );
        assert!(!scheduler.is_alive(&pid));
        assert!(!scheduler.test_has_resident_yielding_bif(&pid));
        assert!(
            scheduler
                .test_selected_process_heap_observation(&pid)
                .is_none()
        );
    });
}

#[test]
fn real_fenced_encoder_preserves_original_custody_through_suspend_and_resume() {
    use erly_etf::Term;
    with_named_fixture("fenced_etf_encode", |scheduler, module| {
        scheduler.test_surrender_slot_per_yielded_slice(true);
        let deadline = Instant::now() + Duration::from_secs(30);
        let payload = produce_compound_owned_source(scheduler, module.clone(), "encode", deadline);
        let source = Term::List {
            elements: (0..16_384)
                .map(|value| Term::Integer(value + 256))
                .collect(),
            tail: Box::new(Term::Nil),
        };
        let expected = erly_etf::encode_with_prefix(&source);
        let entry = scheduler
            .prepare_selected_direct_entry(
                scheduler.atom_table().intern("encode").unwrap(),
                &[source],
            )
            .unwrap();
        let pid = scheduler.spawn_activated_module(module.clone(), entry, SpawnOpts::default());
        PROBE.with(|probe| probe.borrow_mut().pid = Some(pid.clone()));
        while PROBE.with(|probe| probe.borrow().fenced_slices) == 0 {
            assert!(
                Instant::now() < deadline,
                "suspension source fence deadline"
            );
            match scheduler.run_one() {
                crate::RunResult::Exception(exited, error) if exited == pid => {
                    panic!("suspension source: {error:?}")
                }
                crate::RunResult::Exited(exited, _, _) if exited == pid => {
                    panic!("large source completed before suspension fence")
                }
                _ => {}
            }
        }
        let before_arrival = scheduler
            .test_selected_process_heap_observation(&pid)
            .unwrap();
        assert!(scheduler.test_deliver_owned_message(&pid, payload));
        let controller_entry = scheduler
            .prepare_selected_direct_entry(
                scheduler
                    .atom_table()
                    .intern("suspend_then_resume")
                    .unwrap(),
                &[Term::Pid(pid.to_erly())],
            )
            .unwrap();
        let controller =
            scheduler.spawn_activated_module(module, controller_entry, SpawnOpts::default());
        while scheduler.test_with_resident(&pid, |process| {
            process.status == dreamvm_process::ProcessStatus::Suspended
        }) != Some(true)
        {
            assert!(
                Instant::now() < deadline,
                "actual suspension control deadline: target={:?}, controller={:?}",
                scheduler.test_with_resident(&pid, |process| process.status.clone()),
                scheduler.test_with_resident(&controller, |process| process.status.clone()),
            );
            match scheduler.run_one() {
                crate::RunResult::Exception(exited, error)
                    if exited == controller || exited == pid =>
                {
                    panic!("actual suspension control: {error:?}")
                }
                crate::RunResult::Exited(exited, _, _) if exited == controller || exited == pid => {
                    panic!("controller and raw source must remain live during hold")
                }
                _ => {}
            }
        }
        assert!(scheduler.test_has_resident_yielding_bif(&pid));
        let held_heap = scheduler
            .test_selected_process_heap_observation(&pid)
            .unwrap();
        assert_eq!(
            before_arrival.live_words, held_heap.live_words,
            "owned data remains uninstalled while suspension controls pass it"
        );
        assert_eq!(
            before_arrival.allocated_backing_bytes,
            held_heap.allocated_backing_bytes
        );
        let held_slices = PROBE.with(|probe| probe.borrow().fenced_slices);
        for _ in 0..8 {
            let _ = scheduler.run_one();
        }
        assert_eq!(
            PROBE.with(|probe| probe.borrow().fenced_slices),
            held_slices,
            "a suspended encoder retains custody without running codec slices"
        );
        assert!(scheduler.test_deliver_owned_message(
            &controller,
            dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("resume"))
        ));
        let mut encoded = false;
        let mut resumed = false;
        while !encoded || !resumed {
            assert!(Instant::now() < deadline, "resumed original codec deadline");
            match scheduler.run_one() {
                crate::RunResult::Exited(exited, crate::SchedulerExitReason::Normal, value)
                    if exited == pid =>
                {
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).unwrap(),
                        Term::Binary(expected.clone())
                    );
                    encoded = true;
                }
                crate::RunResult::Exited(exited, crate::SchedulerExitReason::Normal, value)
                    if exited == controller =>
                {
                    assert_eq!(
                        value.as_portable_atom().map(|atom| atom.as_str()),
                        Some("resumed")
                    );
                    resumed = true;
                }
                crate::RunResult::Exception(exited, error)
                    if exited == controller || exited == pid =>
                {
                    panic!("resumed original codec: {error:?}")
                }
                crate::RunResult::Exited(exited, _, _) if exited == controller || exited == pid => {
                    panic!("resumed controller and codec must complete normally")
                }
                _ => {}
            }
        }
        assert!(PROBE.with(|probe| probe.borrow().fenced_slices) > held_slices);
    });
}

#[test]
fn real_fenced_encoder_preserves_original_mailbox_identity_and_converted_exit_order() {
    use erly_etf::Term;
    use erly_symbols::Atom;
    with_named_fixture("fenced_etf_encode", |scheduler, module| {
        scheduler.test_surrender_slot_per_yielded_slice(true);
        let deadline = Instant::now() + Duration::from_secs(30);
        let payload = produce_compound_owned_source(scheduler, module.clone(), "encode", deadline);
        let first = dreamvm_etf::owned_to_etf(payload.clone()).unwrap();
        let source = Term::List {
            elements: (0..16_384)
                .map(|value| Term::Integer(value + 256))
                .collect(),
            tail: Box::new(Term::Nil),
        };
        let expected_bytes = erly_etf::encode_with_prefix(&source);
        let entry = scheduler
            .prepare_selected_direct_entry(
                scheduler
                    .atom_table()
                    .intern("encode_receive_order")
                    .unwrap(),
                &[source, Term::SmallInteger(3)],
            )
            .unwrap();
        let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
        PROBE.with(|probe| probe.borrow_mut().pid = Some(pid.clone()));
        while PROBE.with(|probe| probe.borrow().fenced_slices) == 0 {
            assert!(Instant::now() < deadline, "ordered source fence deadline");
            match scheduler.run_one() {
                crate::RunResult::Exception(exited, error) if exited == pid => {
                    panic!("ordered source fence: {error:?}")
                }
                crate::RunResult::Exited(exited, _, _) if exited == pid => {
                    panic!("ordered source must retain an actual raw encode slice")
                }
                _ => {}
            }
        }
        let peer = scheduler.test_admit_resident(SpawnOpts::default());
        assert!(scheduler.test_with_resident_ops(|residents| residents.link(&pid, &peer)));
        let before = scheduler
            .test_selected_process_heap_observation(&pid)
            .unwrap();
        assert!(scheduler.test_deliver_owned_message(&pid, payload));
        scheduler.terminate_process_immediately(&peer, dreamvm_process::ExitReason::Normal);
        // The peer's close publishes its actual exit asynchronously. Establish
        // that arrival before injecting the later data from this test driver.
        while scheduler.test_with_resident(&pid, |process| {
            process
                .rare_opt()
                .is_some_and(|rare| rare.links.contains(&peer))
        }) == Some(true)
        {
            assert!(Instant::now() < deadline, "linked exit arrival deadline");
            let result = scheduler.run_one();
            assert!(
                !matches!(&result,
                    crate::RunResult::Exited(exited, _, _)
                    | crate::RunResult::Exception(exited, _) if *exited == pid),
                "linked exit folds while the original encoder remains active: {result:?}"
            );
        }
        assert!(scheduler.test_deliver_owned_message(
            &pid,
            dreamvm_term::OwnedTerm::portable_small(88).unwrap()
        ));
        let original_slices = PROBE.with(|probe| probe.borrow().fenced_slices);
        loop {
            assert!(
                Instant::now() < deadline,
                "deferred signal fold progress deadline"
            );
            match scheduler.run_one() {
                crate::RunResult::Yielded(ref yielded)
                    if *yielded == pid
                        && PROBE.with(|probe| probe.borrow().fenced_slices) > original_slices =>
                {
                    break;
                }
                crate::RunResult::Exception(ref exited, ref error) if *exited == pid => {
                    panic!("deferred signal fold: {error:?}");
                }
                crate::RunResult::Exited(ref exited, _, _) if *exited == pid => {
                    panic!("the fenced encoder must resume before completing");
                }
                _ => {}
            }
        }
        let after = scheduler
            .test_selected_process_heap_observation(&pid)
            .unwrap();
        assert_eq!(
            before.live_words, after.live_words,
            "converting exit and owned arrivals do not import into the fenced heap"
        );
        assert_eq!(
            before.allocated_backing_bytes,
            after.allocated_backing_bytes
        );
        assert_eq!(
            scheduler.test_with_resident(&pid, |process| {
                !process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&peer))
            }),
            Some(true),
            "linked exit metadata folds before its deferred message is built"
        );
        let expected = Term::Tuple(vec![
            Term::Atom(Atom::known("true")),
            Term::Binary(expected_bytes),
            Term::List {
                elements: vec![
                    first,
                    Term::Tuple(vec![
                        Term::Atom(Atom::known("EXIT")),
                        Term::Pid(peer.to_erly()),
                        Term::Atom(Atom::known("normal")),
                    ]),
                    Term::SmallInteger(88),
                ],
                tail: Box::new(Term::Nil),
            },
        ]);
        loop {
            assert!(
                Instant::now() < deadline,
                "ordered original mailbox completion deadline"
            );
            match scheduler.run_one() {
                crate::RunResult::Exited(exited, crate::SchedulerExitReason::Normal, value)
                    if exited == pid =>
                {
                    assert!(
                        dreamvm_etf::owned_to_etf(value).unwrap() == expected,
                        "original receiver identity, exact encoded bytes and mailbox FIFO must agree"
                    );
                    break;
                }
                crate::RunResult::Exception(exited, error) if exited == pid => {
                    panic!("ordered original mailbox: {error:?}")
                }
                crate::RunResult::Exited(exited, _, _) if exited == pid => {
                    panic!("converting normal exit must remain a mailbox message")
                }
                _ => {}
            }
        }
    });
}

#[test]
fn real_raw_encoder_resumes_after_owner_migration_or_original_source_rollback() {
    use erly_etf::Term;
    fn retained_turn(kernel: &ProcessKernel, pid: &DreamPid) -> (i32, u64, u64) {
        let (remaining, reported) = kernel
            .with_beam_task(pid, |task| {
                assert!(task.reduction_accounting.open);
                assert!(
                    task.interp.fcalls > 0
                        && task.interp.fcalls < dreamvm_interp::LatencyPolicy::SLOT_BUDGET
                );
                let reported = task.interp.current_slot_reductions();
                assert!(reported > 0);
                assert_eq!(
                    task.reduction_accounting.current_spent(reported),
                    0,
                    "the original Service prefix is already published"
                );
                (task.interp.fcalls, reported)
            })
            .unwrap();
        (
            remaining,
            reported,
            kernel
                .with_resident(pid, |process| process.reductions)
                .unwrap(),
        )
    }
    for target_accepts in [false, true] {
        with_fixture(move |scheduler, module| {
            scheduler.test_surrender_slot_per_yielded_slice(true);
            scheduler.set_scheduler_counts(3, 3);
            let routes = scheduler
                .kernel
                .state
                .pid_directory_handle()
                .enable_inbox_routes();
            scheduler.kernel.state.install_inbox_directory(routes);
            scheduler.publish_initial_resident_routes(0);
            let mut target =
                scheduler.new_sibling(crate::SchedulerId(if target_accepts { 2 } else { 3 }));
            let deadline = Instant::now() + Duration::from_secs(30);
            let source_term = Term::List {
                elements: (0..16_384)
                    .map(|value| Term::Integer(value + 256))
                    .collect(),
                tail: Box::new(Term::Nil),
            };
            let expected = erly_etf::encode_with_prefix(&source_term);
            let entry = scheduler
                .prepare_selected_direct_entry(
                    scheduler.atom_table().intern("encode1_tail").unwrap(),
                    &[source_term],
                )
                .unwrap();
            let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
            PROBE.with(|probe| probe.borrow_mut().pid = Some(pid.clone()));
            while PROBE.with(|probe| probe.borrow().fenced_slices) == 0 {
                assert!(
                    Instant::now() < deadline,
                    "migration source raw admission deadline"
                );
                match scheduler.run_one() {
                    crate::RunResult::Exception(exited, error) if exited == pid => {
                        panic!("migration source admission: {error:?}")
                    }
                    crate::RunResult::Exited(exited, _, _) if exited == pid => {
                        panic!("source must retain actual raw encode frames")
                    }
                    _ => {}
                }
            }
            let original_slices = PROBE.with(|probe| probe.borrow().fenced_slices);
            let original_resume_count = PROBE.with(|probe| probe.borrow().resume_fcalls.len());
            let original_turn = retained_turn(&scheduler.kernel, &pid);
            let original_probe = PROBE.with(|probe| std::mem::take(&mut *probe.borrow_mut()));
            let kernel = &mut scheduler.kernel;
            let directory = kernel.state.pid_directory_handle();
            let route = directory.resolve_route(&pid).unwrap();
            let storage = kernel
                .residents
                .prepare_migration_body_owner_storage(&pid, kernel.state.term_domain_lease())
                .unwrap_or_else(|error| panic!("actual raw owner storage: {error:?}"));
            let ingress = route
                .open_arrival_ingress()
                .unwrap()
                .prepare_owner_transfer(None)
                .unwrap();
            let (source, body) = kernel.residents.withdraw_migration(&pid).unwrap();
            let origin = kernel
                .residents
                .prepare_migration_pending_origin(&source)
                .unwrap();
            let membership = source.membership();
            let (mut flight, inverse) = kernel
                .residents
                .prepare_migration_body_owner_transfer(
                    &source,
                    body,
                    storage,
                    kernel.state.term_domain_lease(),
                    |parts, admission| {
                        admit_beam_owner_transfer_inventory(
                            &kernel.state,
                            &kernel.host_attachments,
                            &kernel.fibers,
                            parts,
                            admission,
                        )
                    },
                )
                .unwrap_or_else(|(error, _, _)| panic!("actual raw owner inventory: {error:?}"));
            let migration = directory
                .begin_owner_migration(flight.generation_claim_mut(), &pid, 1, ingress)
                .unwrap_or_else(|_| panic!("original raw owner migration gate"));
            let target_pid = pid.clone();
            let target_expected = expected.clone();
            let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
            let (commit_tx, commit_rx) = std::sync::mpsc::sync_channel(1);
            let worker = std::thread::Builder::new()
                .stack_size(crate::BEAM_INTERP_STACK_SIZE)
                .spawn(move || {
                    let _reset = Reset;
                    dreamvm_bif_erlang::test_set_etf_encode_synchronous_admission(false);
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap();
                    let _entered = runtime.enter();
                    target.test_surrender_slot_per_yielded_slice(true);
                    target.kernel.claim_resident_home().unwrap();
                    let mut migration = migration;
                    let activation = migration.prepare_activation().unwrap();
                    let mut seat = match target.kernel.residents.prepare_migration_flight_seat(
                        &activation,
                        &flight,
                        membership,
                    ) {
                        Ok(seat) => seat,
                        Err(error) => {
                            assert!(!target_accepts);
                            assert!(matches!(error, ResidentSeatError::AdmissionMismatch));
                            drop(activation);
                            reply_tx
                                .send(Err((flight, migration, original_probe)))
                                .unwrap_or_else(|_| panic!("source retains original raw rollback"));
                            return;
                        }
                    };
                    assert!(target_accepts);
                    let body = flight
                        .restore_owner_transfer(
                            target.kernel.state.term_domain_lease(),
                            &mut seat,
                            &origin,
                        )
                        .unwrap_or_else(|(error, _)| {
                            panic!("new owner joins original raw heap: {error:?}")
                        });
                    let ack = seat
                        .publish(body, activation)
                        .unwrap_or_else(|_| panic!("new owner publishes original raw body"));
                    let address = ack.address();
                    target
                        .kernel
                        .residents
                        .finish_installed_arrival_claim(address, &mut migration)
                        .unwrap();
                    assert_eq!(
                        retained_turn(&target.kernel, &target_pid),
                        original_turn,
                        "forward seating retains budget and its published prefix"
                    );
                    PROBE.with(|probe| *probe.borrow_mut() = original_probe);
                    reply_tx
                        .send(Ok((ack, migration)))
                        .unwrap_or_else(|_| panic!("source receives actual owner ACK"));
                    commit_rx
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .unwrap();
                    loop {
                        assert!(
                            Instant::now() < deadline,
                            "new owner raw completion deadline"
                        );
                        match target.run_one() {
                            crate::RunResult::Exited(
                                exited,
                                crate::SchedulerExitReason::Normal,
                                value,
                            ) if exited == target_pid => {
                                assert_eq!(
                                    dreamvm_etf::owned_to_etf(value).unwrap(),
                                    Term::Binary(target_expected)
                                );
                                break;
                            }
                            crate::RunResult::Exception(exited, error) if exited == target_pid => {
                                panic!("new owner actual encoder: {error:?}")
                            }
                            crate::RunResult::Exited(exited, _, _) if exited == target_pid => {
                                panic!("new owner actual encoder must finish normally")
                            }
                            _ => {}
                        }
                    }
                    assert!(
                        PROBE.with(|probe| probe.borrow().fenced_slices) > original_slices,
                        "the same body advances raw traversal under its new physical owner"
                    );
                    assert_eq!(
                        PROBE.with(|probe| probe.borrow().resume_fcalls[original_resume_count]),
                        original_turn.0,
                        "the first continuation uses the original allowance"
                    );
                })
                .unwrap();
            match reply_rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                Ok((ack, _migration)) => {
                    assert!(target_accepts);
                    scheduler
                        .kernel
                        .residents
                        .commit_migration(source, ack)
                        .unwrap_or_else(|_| panic!("source commits original raw owner ACK"));
                    drop(inverse);
                    commit_tx.send(()).unwrap();
                }
                Err((flight, mut migration, original_probe)) => {
                    assert!(!target_accepts);
                    let restoration = migration.prepare_source_restoration().unwrap();
                    let body = flight
                        .restore_owner_transfer_to_source(
                            scheduler.kernel.state.term_domain_lease(),
                            inverse,
                        )
                        .unwrap_or_else(|(error, _, _)| panic!("original raw inverse: {error:?}"));
                    let address = scheduler
                        .kernel
                        .residents
                        .restore_migration(source, body, &restoration)
                        .unwrap_or_else(|_| panic!("original raw source slot"));
                    restoration.publish();
                    scheduler
                        .kernel
                        .residents
                        .finish_installed_arrival_claim(address, &mut migration)
                        .unwrap();
                    assert_eq!(
                        retained_turn(&scheduler.kernel, &pid),
                        original_turn,
                        "source rollback retains budget and its published prefix"
                    );
                    PROBE.with(|probe| *probe.borrow_mut() = original_probe);
                    loop {
                        assert!(
                            Instant::now() < deadline,
                            "raw rollback completion deadline"
                        );
                        match scheduler.run_one() {
                            crate::RunResult::Exited(
                                exited,
                                crate::SchedulerExitReason::Normal,
                                value,
                            ) if exited == pid => {
                                assert_eq!(
                                    dreamvm_etf::owned_to_etf(value).unwrap(),
                                    Term::Binary(expected)
                                );
                                break;
                            }
                            crate::RunResult::Exception(exited, error) if exited == pid => {
                                panic!("original raw rollback encoder: {error:?}")
                            }
                            crate::RunResult::Exited(exited, _, _) if exited == pid => {
                                panic!("original raw rollback encoder must finish normally")
                            }
                            _ => {}
                        }
                    }
                    assert!(PROBE.with(|probe| probe.borrow().fenced_slices) > original_slices);
                    assert_eq!(
                        PROBE.with(|probe| probe.borrow().resume_fcalls[original_resume_count]),
                        original_turn.0,
                        "rollback resumes without renewing the allowance"
                    );
                }
            }
            worker.join().unwrap();
        });
    }
}
