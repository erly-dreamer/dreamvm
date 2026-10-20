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
        if probe.resume_fcalls.is_empty() {
            if let Some(remaining) = probe.initial_budget {
                destination.task.interp.fcalls = remaining;
            }
        }
        probe.resume_fcalls.push(destination.task.interp.fcalls);
        if probe.refuse_output && !probe.refusal_armed {
            yielding_plan_refusal::arm();
            probe.refusal_armed = true;
        }
    });
    let refused_before = yielding_plan_refusal::snapshot().1;
    let option_refusals_before = PROBE.with(|probe| probe.borrow().option_refusals);
    let mut context = YieldingResumeContext::new(destination);
    let step = continuation.resume(&mut context);
    let terminal = context.into_terminal();
    if let Ok(YieldingBifStep::Yielded { reductions } | YieldingBifStep::Complete { reductions }) =
        &step
    {
        if *reductions != 0 {
            PROBE.with(|probe| probe.borrow_mut().charged_steps.push(*reductions));
        }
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
                    Some(1),
                    "only the original source root remains"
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
        loop {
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
                    break;
                }
                crate::RunResult::Exited(exited, _, _) if exited == pid => {
                    panic!("kill must precede encoding completion")
                }
                crate::RunResult::Exception(exited, error) if exited == pid => {
                    panic!("fenced kill terminal: {error:?}")
                }
                _ => {}
            }
        }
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
                "actual suspension control deadline"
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
        let before = scheduler
            .test_selected_process_heap_observation(&pid)
            .unwrap();
        assert!(scheduler.test_deliver_owned_message(&pid, payload));
        scheduler
            .test_with_resident_mut_preserving_membership(&pid, |process| {
                assert!(process.flags.trap_exit);
                process.push_signal(dreamvm_process::Signal::Exit {
                    from: pid.clone(),
                    origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
                    reason: dreamvm_process::ExitReason::Normal,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
            })
            .unwrap();
        assert!(scheduler.test_deliver_owned_message(
            &pid,
            dreamvm_term::OwnedTerm::portable_small(88).unwrap()
        ));
        assert!(
            matches!(scheduler.run_one(), crate::RunResult::Yielded(ref yielded) if *yielded == pid)
        );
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
        let expected = Term::Tuple(vec![
            Term::Atom(Atom::known("true")),
            Term::Binary(expected_bytes),
            Term::List {
                elements: vec![
                    first,
                    Term::Tuple(vec![
                        Term::Atom(Atom::known("EXIT")),
                        Term::Pid(pid.to_erly()),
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
                    assert_eq!(dreamvm_etf::owned_to_etf(value).unwrap(), expected);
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
