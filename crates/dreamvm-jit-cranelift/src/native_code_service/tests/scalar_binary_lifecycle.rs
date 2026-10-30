//! Scheduled scalar helper lifetime controls.

#[cfg(feature = "test-observability")]
use super::*;

#[cfg(feature = "test-observability")]
fn suspended_scalar() -> (
    dreamvm_sched::Scheduler,
    Arc<NativeCodeService>,
    dreamvm_term::Pid,
    dreamvm_term::AtomIndex,
    execution_word_invocation::observation::Counts,
) {
    use dreamvm_sched::{RunResult, Scheduler};
    use erly_etf::Term;

    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let plan = production_plan(&bifs);
    let module = lowered_fixture_module("binary_match_admission", &bifs);
    let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
        panic!("fixture must have a BEAM source");
    };
    let head = module
        .functions
        .iter()
        .find(|head| {
            head.arity == 2
                && module
                    .atom_image
                    .get(head.name)
                    .is_some_and(|name| name.as_str() == "scalar_words")
        })
        .expect("scalar head");
    let entry_ip = *module.label_offsets.get(&head.entry).expect("head entry");
    let (construction, provider) =
        execution_word_invocation::build_selected_integer((*plan).clone());
    let service = provider.upgrade().expect("original native service");
    let waiter = pending(service.request_integer_head(
        &module,
        entry_ip,
        2,
        &bifs,
        declaration(plan.limits()),
    ));
    assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
    drop(waiter);
    let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
        std::iter::empty::<(String, String)>(),
    ));
    let mut scheduler = Scheduler::with_environment_and_native_code_service(
        dreamvm_atom_table::AtomTable::default(),
        bifs,
        environment,
        construction,
    )
    .expect("native scheduler");
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
        .expect("parse pinned purge wrapper");
    let erlang = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower pinned purge wrapper");
    scheduler
        .activate_portable_module(Arc::new(erlang))
        .expect("activate purge wrapper");
    let activated = scheduler
        .activate_portable_module(module)
        .expect("activate scalar fixture");
    let callable = scheduler
        .code_server()
        .admit_current_module(&Atom::known("binary_match_admission"))
        .expect("current callable");
    assert!(service.integer_entry_ready(&callable, entry_ip, 2));
    drop(callable);
    let function = scheduler
        .atom_table()
        .intern("scalar_words")
        .expect("scalar atom");
    let words = [0, 0, 0, 1].repeat(32768);
    let entry = scheduler
        .prepare_selected_direct_entry(function.clone(), &[Term::Binary(words), Term::Integer(0)])
        .expect("scalar entry");
    let pid = scheduler
        .try_spawn_activated_boot_driver(activated, entry)
        .expect("scalar process");
    scheduler
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SCHED;
        })
        .expect("live observer target");
    execution_word_invocation::observation::begin(source, 256);
    for _ in 0..1000 {
        match scheduler.run_one() {
            RunResult::Exited(owner, reason, _) if owner == pid => {
                panic!("scalar exited before scheduler stop: {reason:?}")
            }
            RunResult::Exception(owner, error) if owner == pid => {
                panic!("scalar raised before scheduler stop: {error:?}")
            }
            _ => {}
        }
        let observed = execution_word_invocation::observation::snapshot();
        if observed.scalar_match_success > 0 && observed.exits[1] > 0 {
            break;
        }
    }
    let before = execution_word_invocation::observation::snapshot();
    assert!(
        before.scalar_start_success > 0 && before.scalar_match_success > 0 && before.exits[1] > 0,
        "helper ran before a scheduler stop: {before:?}"
    );
    (scheduler, service, pid, function, before)
}

#[cfg(feature = "test-observability")]
#[test]
fn scalar_helper_rebinds_after_collection_and_survives_reload_until_soft_purge() {
    use dreamvm_sched::{RunResult, SchedulerExitReason};
    use erly_etf::Term;
    let (mut scheduler, service, pid, function, before) = suspended_scalar();
    let reload = lowered_fixture_module(
        "binary_match_admission",
        scheduler.arc_environment().bifs.bif_table.as_ref(),
    );
    let purge_module = lowered_fixture_module(
        "purge_live_frame",
        scheduler.arc_environment().bifs.bif_table.as_ref(),
    );
    let collections = scheduler.vm_registries().gc_accounting.totals().0;
    assert!(scheduler.test_request_major_gc(&pid, &pid, 97003));
    let mut collected = false;
    for _ in 0..1000 {
        scheduler.run_one();
        let observed = execution_word_invocation::observation::snapshot();
        assert_eq!(
            observed.resumes, before.resumes,
            "collection precedes native resume"
        );
        if scheduler.vm_registries().gc_accounting.totals().0 > collections {
            collected = true;
            break;
        }
    }
    assert!(
        collected,
        "requested major collection completed between invocations"
    );
    for _ in 0..1000 {
        match scheduler.run_one() {
            RunResult::Exited(owner, reason, _) if owner == pid => {
                panic!("scalar exited before post-GC helper: {reason:?}")
            }
            RunResult::Exception(owner, error) if owner == pid => {
                panic!("scalar raised after collection: {error:?}")
            }
            _ => {}
        }
        if execution_word_invocation::observation::snapshot().scalar_match_success
            > before.scalar_match_success
        {
            break;
        }
    }
    let after_gc = execution_word_invocation::observation::snapshot();
    assert!(
        after_gc.resumes > before.resumes
            && after_gc.scalar_match_success > before.scalar_match_success,
        "fresh invocation uses helper after collection: {after_gc:?}"
    );
    let old_identity = scheduler
        .code_server()
        .callable_generation_snapshot(
            &Atom::known("binary_match_admission"),
            dreamvm_code_server::ModuleGeneration::Current,
        )
        .expect("original current generation");
    let epoch_before_reload = scheduler.arc_environment().code_load_epoch.load();
    let reloaded = scheduler
        .activate_portable_module(reload)
        .expect("reload scalar fixture");
    assert!(
        scheduler.arc_environment().code_load_epoch.load() > epoch_before_reload,
        "actual reload advances the shared epoch"
    );
    let old = scheduler
        .code_server()
        .callable_generation_snapshot(
            &Atom::known("binary_match_admission"),
            dreamvm_code_server::ModuleGeneration::Old,
        )
        .expect("old scalar generation");
    assert!(old.live_leases > 0);
    assert_eq!(
        (old.code_server, old.generation),
        (old_identity.code_server, old_identity.generation)
    );
    let purge_owner = scheduler
        .activate_portable_module(purge_module)
        .expect("purge driver");
    let check = scheduler.atom_table().intern("check").expect("check atom");
    let entry = scheduler
        .prepare_selected_direct_entry(
            check.clone(),
            &[Term::Atom(Atom::known("binary_match_admission"))],
        )
        .expect("soft purge argument");
    let driver =
        scheduler.spawn_activated_module(Arc::clone(&purge_owner), entry, Default::default());
    let mut refused = false;
    for _ in 0..10000 {
        match scheduler.run_one() {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == driver => {
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("purge verdict"),
                    Term::Atom(Atom::known("false"))
                );
                refused = true;
                break;
            }
            RunResult::Exited(owner, _, _) if owner == pid => {
                panic!("scalar finished before purge scan")
            }
            RunResult::Exception(owner, error) if owner == driver || owner == pid => {
                panic!("purge or scalar raised: {error:?}")
            }
            _ => {}
        }
    }
    assert!(refused, "soft purge refuses the live old generation");
    let mut finished = false;
    for _ in 0..10000 {
        match scheduler.run_one() {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("scalar result"),
                    Term::Integer(32768)
                );
                finished = true;
                break;
            }
            RunResult::Exception(owner, error) if owner == pid => {
                panic!("scalar raised after reload: {error:?}")
            }
            _ => {}
        }
    }
    assert!(finished, "original scalar process completes");
    let entry = scheduler
        .prepare_selected_direct_entry(check, &[Term::Atom(Atom::known("binary_match_admission"))])
        .expect("post-return purge argument");
    let driver = scheduler.spawn_activated_module(purge_owner, entry, Default::default());
    for _ in 0..10000 {
        match scheduler.run_one() {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == driver => {
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("purge verdict"),
                    Term::Atom(Atom::known("true"))
                );
                let before_new = execution_word_invocation::observation::snapshot();
                let entry = scheduler
                    .prepare_selected_direct_entry(
                        function,
                        &[Term::Binary([0, 0, 0, 1].repeat(1024)), Term::Integer(0)],
                    )
                    .expect("reloaded scalar entry");
                let new_pid = scheduler
                    .try_spawn_activated_boot_driver(reloaded, entry)
                    .expect("reloaded scalar process");
                for _ in 0..10000 {
                    match scheduler.run_one() {
                        RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                            if owner == new_pid =>
                        {
                            assert_eq!(
                                dreamvm_etf::owned_to_etf(value).expect("new result"),
                                Term::Integer(1024)
                            );
                            let after_new = execution_word_invocation::observation::snapshot();
                            assert!(
                                after_new.scalar_match_success > before_new.scalar_match_success,
                                "reloaded generation executes the helper: {after_new:?}"
                            );
                            service.close();
                            return;
                        }
                        RunResult::Exception(owner, error) if owner == new_pid => {
                            panic!("reloaded scalar raised: {error:?}")
                        }
                        _ => {}
                    }
                }
                panic!("reloaded scalar did not finish");
            }
            RunResult::Exception(owner, error) if owner == driver => {
                panic!("post-return purge raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("post-return purge did not finish");
}

#[cfg(feature = "test-observability")]
#[test]
fn scalar_helper_hard_purge_retires_suspended_generation_and_binding() {
    use dreamvm_sched::{RunResult, SchedulerExitReason};
    use erly_etf::Term;
    let (mut scheduler, service, pid, _function, _before) = suspended_scalar();
    let reload = lowered_fixture_module(
        "binary_match_admission",
        scheduler.arc_environment().bifs.bif_table.as_ref(),
    );
    let purge_module = lowered_fixture_module(
        "purge_live_frame",
        scheduler.arc_environment().bifs.bif_table.as_ref(),
    );
    let binding = {
        let state = lock(&service.inner.state);
        state
            .bindings
            .iter()
            .find_map(|slot| match slot {
                BindingSlot::Owned(binding) => Some(Arc::downgrade(binding)),
                _ => None,
            })
            .expect("actual suspended native binding")
    };
    scheduler
        .activate_portable_module(reload)
        .expect("reload scalar fixture");
    let old = scheduler
        .code_server()
        .callable_generation_snapshot(
            &Atom::known("binary_match_admission"),
            dreamvm_code_server::ModuleGeneration::Old,
        )
        .expect("old scalar generation");
    assert!(old.live_leases > 0);
    let purge_owner = scheduler
        .activate_portable_module(purge_module)
        .expect("purge driver");
    let purge = scheduler
        .atom_table()
        .intern("do_purge")
        .expect("purge atom");
    let entry = scheduler
        .prepare_selected_direct_entry(purge, &[Term::Atom(Atom::known("binary_match_admission"))])
        .expect("hard purge argument");
    let driver = scheduler.spawn_activated_module(purge_owner, entry, Default::default());
    let mut driver_finished = false;
    for _ in 0..10000 {
        match scheduler.run_one() {
            RunResult::Exited(owner, SchedulerExitReason::Normal, _) if owner == pid => {
                panic!("old scalar completed normally before hard purge");
            }
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == driver => {
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("hard purge verdict"),
                    Term::Atom(Atom::known("true"))
                );
                driver_finished = true;
            }
            RunResult::Exception(owner, error) if owner == driver => {
                panic!("hard purge raised: {error:?}")
            }
            _ => {}
        }
        if driver_finished && !scheduler.test_contains_resident(&pid) {
            assert!(
                scheduler
                    .code_server()
                    .callable_generation_snapshot(
                        &Atom::known("binary_match_admission"),
                        dreamvm_code_server::ModuleGeneration::Old,
                    )
                    .is_none()
            );
            assert!(
                binding.upgrade().is_some(),
                "service directory owns the binding until close"
            );
            service.close();
            drop(service);
            assert!(
                binding.upgrade().is_none(),
                "purged continuation retains no binding after close"
            );
            return;
        }
    }
    panic!("hard purge did not retire the suspended scalar process");
}

#[cfg(feature = "test-observability")]
#[test]
fn helper_child_refuses_before_admission_then_runs_after_external_handoff() {
    use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
    use erly_etf::Term;

    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let plan = production_plan(&bifs);
    let caller = lowered_fixture_module("bin_match", &bifs);
    let child = lowered_fixture_module("binary_match_admission", &bifs);
    let BeamSourceIdentity::RawBeam(source) = child.metadata.source_identity else {
        panic!("fixture must have a BEAM source");
    };
    let BeamSourceIdentity::RawBeam(caller_source) = caller.metadata.source_identity else {
        panic!("caller must have a BEAM source");
    };
    let caller_entry = caller
        .resolve_exported_function(&Atom::known("scalar_external"), 2)
        .expect("external caller");
    let child_entry = child
        .resolve_exported_function(&Atom::known("scalar_words"), 2)
        .expect("exported scalar child");
    let (construction, provider) =
        execution_word_invocation::build_selected_integer((*plan).clone());
    let service = provider.upgrade().expect("original native service");
    for (name, module, entry, purpose) in [
        (
            "bin_match:scalar_external/2",
            &caller,
            caller_entry,
            IntegerEntryPurpose::Nomination,
        ),
        (
            "binary_match_admission:scalar_words/2",
            &child,
            child_entry,
            IntegerEntryPurpose::MachineChild,
        ),
    ] {
        let request = service.request_integer_head_for(
            module,
            entry,
            2,
            &bifs,
            declaration(plan.limits()),
            purpose,
        );
        let waiter = match request {
            NativeTextRequest::Pending(waiter) => waiter,
            NativeTextRequest::Owned => panic!("{name}: unexpectedly owned before submission"),
            NativeTextRequest::Bypass(reason) => {
                let head = module.function_at_ip(entry).expect("fixture head");
                let preparation = PreparedIntegerTextArtifactBuild::prepare(
                    module,
                    head,
                    &bifs,
                    plan.runtime().clone(),
                )
                .err();
                panic!("{name}: admission bypassed: {reason:?}, preparation: {preparation:?}");
            }
        };
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
    }
    let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
        std::iter::empty::<(String, String)>(),
    ));
    let mut scheduler = Scheduler::with_environment_and_native_code_service(
        dreamvm_atom_table::AtomTable::default(),
        bifs,
        environment,
        construction,
    )
    .expect("native scheduler");
    scheduler
        .activate_portable_module(child)
        .expect("activate child");
    let activated = scheduler
        .activate_portable_module(caller)
        .expect("activate caller");
    let caller_callable = scheduler
        .code_server()
        .admit_current_module(&Atom::known("bin_match"))
        .expect("caller callable");
    assert!(
        service.integer_entry_ready(&caller_callable, caller_entry, 2),
        "caller artifact is ready"
    );
    drop(caller_callable);
    let callable = scheduler
        .code_server()
        .admit_current_module(&Atom::known("binary_match_admission"))
        .expect("child callable");
    assert!(
        service.machine_child_integer_entry_ready(&callable, child_entry, 2),
        "the exact child artifact is ready before the guard"
    );
    drop(callable);
    let function = scheduler
        .atom_table()
        .intern("scalar_external_entry")
        .expect("caller wrapper atom");
    let entry = scheduler
        .prepare_selected_direct_entry(
            function,
            &[Term::Binary(vec![0, 0, 0, 1, 0, 0, 0, 2]), Term::Integer(4)],
        )
        .expect("caller entry");
    let pid = scheduler
        .try_spawn_activated_boot_driver(activated, entry)
        .expect("caller process");
    execution_word_invocation::observation::begin(source, 256);
    execution_word_invocation::deep_external_observation::begin([caller_source, caller_source]);
    for _ in 0..10000 {
        match scheduler.run_one() {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                let caller_counts = execution_word_invocation::deep_external_observation::finish();
                assert!(
                    caller_counts.fresh > 0,
                    "caller enters native control: {caller_counts:?}"
                );
                assert!(matches!(
                    dreamvm_etf::owned_to_etf(value).expect("caller result"),
                    Term::Integer(12) | Term::SmallInteger(12)
                ));
                let counts = execution_word_invocation::observation::snapshot();
                assert!(
                    counts.scalar_child_refusals > 0,
                    "helper child refused before admission: {counts:?}"
                );
                assert_eq!(
                    counts.entered_child_stop, None,
                    "refused child has no entered receipt: {counts:?}"
                );
                assert!(
                    counts.scalar_start_success > 0 && counts.scalar_match_success > 0,
                    "ordinary external handoff reaches top-level helper: {counts:?}"
                );
                service.close();
                return;
            }
            RunResult::Exception(owner, error) if owner == pid => {
                panic!("external caller raised: {error:?}")
            }
            RunResult::Exited(owner, reason, _) if owner == pid => {
                panic!("external caller exited: {reason:?}")
            }
            _ => {}
        }
    }
    panic!("external caller did not finish");
}

#[cfg(feature = "test-observability")]
#[test]
fn scalar_helper_stops_for_trace_publication_and_reenters_after_removal() {
    use dreamvm_sched::{RunResult, SchedulerExitReason};
    use erly_etf::Term;
    let (mut scheduler, service, pid, function, _before) = suspended_scalar();
    let environment = scheduler.arc_environment();
    let epoch_before = environment.code_load_epoch.load();
    let erlang = scheduler
        .code_server()
        .acquire_current_for_dispatch(&Atom::known("erlang"))
        .expect("pinned erlang wrapper owner");
    let mfa = Term::Tuple(vec![
        Term::Atom(Atom::known("binary_match_admission")),
        Term::Atom(Atom::known("scalar_words")),
        Term::SmallInteger(2),
    ]);
    let pattern = scheduler
        .atom_table()
        .intern("trace_pattern")
        .expect("trace pattern atom");
    let trace_flags = Term::List {
        elements: vec![Term::Atom(Atom::known("call_count"))],
        tail: Box::new(Term::Nil),
    };
    let entry = scheduler
        .prepare_selected_direct_entry(
            pattern.clone(),
            &[
                mfa.clone(),
                Term::Atom(Atom::known("true")),
                trace_flags.clone(),
            ],
        )
        .expect("trace pattern arguments");
    let driver = scheduler.spawn_activated_module(Arc::clone(&erlang), entry, Default::default());
    let mut before_publication = None;
    let mut installed = false;
    let mut finished = false;
    for _ in 0..10000 {
        let epoch_at_turn_start = environment.code_load_epoch.load();
        let counts_at_turn_start = execution_word_invocation::observation::snapshot();
        let step = scheduler.run_one();
        if epoch_at_turn_start == epoch_before && environment.code_load_epoch.load() > epoch_before
        {
            assert!(before_publication.replace(counts_at_turn_start).is_none());
        }
        match step {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == driver => {
                assert!(matches!(
                    dreamvm_etf::owned_to_etf(value).expect("trace result"),
                    Term::SmallInteger(1) | Term::Integer(1)
                ));
                assert!(environment.code_load_epoch.load() > epoch_before);
                installed = true;
            }
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                assert!(installed, "scalar survives until trace driver finishes");
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("scalar result"),
                    Term::Integer(32768)
                );
                finished = true;
            }
            RunResult::Exception(owner, error) if owner == driver || owner == pid => {
                panic!("trace or scalar raised: {error:?}");
            }
            _ => {}
        }
        if installed && finished {
            break;
        }
    }
    assert!(finished, "scalar completes after trace publication");
    assert!(installed, "trace driver completes");
    let before_publication =
        before_publication.expect("trace publication advances the shared epoch");
    let interrupted = execution_word_invocation::observation::snapshot();
    assert!(
        interrupted.exits[2] > before_publication.exits[2]
            && interrupted.resumes > before_publication.resumes,
        "trace publication interrupts the suspended native invocation: before={before_publication:?}, after={interrupted:?}"
    );
    let epoch_before_removal = environment.code_load_epoch.load();
    let entry = scheduler
        .prepare_selected_direct_entry(
            pattern,
            &[mfa, Term::Atom(Atom::known("false")), trace_flags],
        )
        .expect("trace removal arguments");
    let driver = scheduler.spawn_activated_module(erlang, entry, Default::default());
    let mut removed = false;
    for _ in 0..10000 {
        match scheduler.run_one() {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == driver => {
                assert!(matches!(
                    dreamvm_etf::owned_to_etf(value).expect("trace removal result"),
                    Term::SmallInteger(1) | Term::Integer(1)
                ));
                assert!(environment.code_load_epoch.load() > epoch_before_removal);
                removed = true;
                break;
            }
            RunResult::Exception(owner, error) if owner == driver => {
                panic!("trace removal raised: {error:?}")
            }
            _ => {}
        }
    }
    assert!(removed, "trace removal completes");
    let owner = scheduler
        .code_server()
        .acquire_current_for_dispatch(&Atom::known("binary_match_admission"))
        .expect("current scalar owner");
    let entry = scheduler
        .prepare_selected_direct_entry(
            function,
            &[Term::Binary([0, 0, 0, 1].repeat(1024)), Term::Integer(0)],
        )
        .expect("post-trace scalar entry");
    let post = scheduler.spawn_activated_module(owner, entry, Default::default());
    for _ in 0..10000 {
        match scheduler.run_one() {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == post => {
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("post-trace result"),
                    Term::Integer(1024)
                );
                let after = execution_word_invocation::observation::snapshot();
                assert!(
                    after.scalar_match_success > interrupted.scalar_match_success,
                    "fresh entry uses helper after trace removal: {after:?}"
                );
                service.close();
                return;
            }
            RunResult::Exception(owner, error) if owner == post => {
                panic!("post-trace scalar raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("post-trace scalar did not finish");
}

#[cfg(feature = "test-observability")]
#[test]
fn closing_service_preserves_suspended_scalar_until_completion() {
    use dreamvm_sched::{RunResult, SchedulerExitReason};
    use erly_etf::Term;

    let (mut scheduler, service, pid, _function, before) = suspended_scalar();
    let binding = {
        let state = lock(&service.inner.state);
        state
            .bindings
            .iter()
            .find_map(|slot| match slot {
                BindingSlot::Owned(binding) => Some(Arc::downgrade(binding)),
                _ => None,
            })
            .expect("actual suspended native binding")
    };
    service.close();
    assert_eq!(service.snapshot().lifecycle, ServiceLifecycle::Closing);
    assert!(
        binding.upgrade().is_some(),
        "suspended continuation retains its binding after close"
    );
    for _ in 0..10000 {
        match scheduler.run_one() {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("scalar result"),
                    Term::Integer(32768)
                );
                let after = execution_word_invocation::observation::snapshot();
                assert!(
                    after.resumes > before.resumes,
                    "the retained continuation resumes: {after:?}"
                );
                await_closed(&service);
                assert!(
                    binding.upgrade().is_none(),
                    "completed continuation releases its exact binding"
                );
                let closed = service.snapshot();
                assert_eq!(closed.reservation, VmNativeTextReservation::empty());
                assert_eq!(
                    closed.product_accounting.products_created,
                    closed.product_accounting.products_released
                );
                return;
            }
            RunResult::Exception(owner, error) if owner == pid => {
                panic!("scalar raised after service close: {error:?}")
            }
            RunResult::Exited(owner, reason, _) if owner == pid => {
                panic!("scalar exited after service close: {reason:?}")
            }
            _ => {}
        }
    }
    panic!("scalar did not finish after service close");
}
