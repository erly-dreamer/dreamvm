//! Original Home admission must retain the caller's one linked-Port terminal.

use super::*;

#[test]
fn published_port_link_consumes_original_early_close_once() {
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(run_early_close)
        .unwrap()
        .join()
        .unwrap();
}

fn run_early_close() {
    for trapping in [true, false] {
        run_link_close(trapping, false);
    }
    run_link_close(true, true);
}

fn run_link_close(trapping: bool, priority: bool) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler = Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap();
    let parsed =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("trace_port_lifecycle"))
            .unwrap();
    let portable =
        dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(portable))
        .unwrap();
    let function = scheduler
        .atom_table()
        .intern(if priority {
            "early_priority_close"
        } else if trapping {
            "early_link_close"
        } else {
            "early_unlinked_close"
        })
        .unwrap();
    let caller = scheduler.spawn_activated_module(
        module,
        crate::EntryPoint {
            function,
            args: Vec::new(),
        },
        dreamvm_process::SpawnOpts::default(),
    );
    for _ in 0..128 {
        let _ = scheduler.run_one();
        if scheduler
            .kernel
            .with_resident(&caller, |process| {
                process.status == dreamvm_process::ProcessStatus::Waiting
            })
            .unwrap_or(false)
        {
            break;
        }
    }
    assert!(
        scheduler
            .kernel
            .with_resident(&caller, |process| {
                process.status == dreamvm_process::ProcessStatus::Waiting
                    && process.flags.trap_exit == trapping
            })
            .unwrap()
    );
    let port = scheduler
        .io
        .port_table
        .register_ram_file(true, caller.clone())
        .unwrap();
    if !trapping {
        // No preexisting endpoint can deliver the Port's original close. A late
        // failed first link must instead deliver noproc as a signal, not throw
        // a catchable BIF exception into the fixture's error arm.
        scheduler
            .io
            .port_table
            .prepare_port_unlink(&port, &caller)
            .unwrap()
            .commit();
        assert!(!scheduler.io.port_table.port_linked_to(&port, &caller));
    }
    let input = erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(Atom::known("link")),
        erly_etf::Term::Port(port.to_erly()),
    ]);
    let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
        &input,
        scheduler.vm_identity_domain(),
        dreamvm_etf::SelectedEtfTermBuildLimits::new(16, 1024),
    )
    .unwrap();
    let envelope = dreamvm_resources::OwnedMessageEnvelope::from_etf_recipe(
        recipe,
        dreamvm_resources::StagedToken::Reset,
        false,
        dreamvm_resources::SelectedMessageFrom::Process(caller.clone()),
    );
    assert!(
        scheduler
            .kernel
            .publish_selected_message_envelope(&caller, envelope, true)
            .unwrap()
            .is_some()
    );
    let mut published = false;
    for _ in 0..128 {
        let _ = scheduler.run_one();
        published = scheduler
            .kernel
            .with_beam_task_mut(&caller, |task| {
                matches!(task.pending_resident_materialization.as_ref(),
                Some(crate::task::PendingResidentMaterialization::PortHome(pending))
                if pending.port == port && matches!(pending.phase,
                    crate::port_home_operation::PortHomePhase::Running))
            })
            .unwrap_or(false);
        if published {
            break;
        }
    }
    assert!(
        published,
        "real link enters its original Home before callback execution"
    );
    assert_eq!(
        scheduler.kernel.with_resident(&caller, |process| process
            .selected_port_link_priority(&port)),
        Some(priority),
        "caller options are authored before the request reaches its Home"
    );
    let (_, incident, trace) = scheduler
        .settle_original_home_port_exit(
            dreamvm_port::ResidentPortCall::Exit {
                port: port.clone(),
                reason: OwnedTerm::portable_atom(Atom::known("original_close")),
            },
            None,
            false,
        )
        .unwrap_or_else(|_| panic!("original close reserves its original link cohort"));
    assert!(incident.is_none());
    assert!(trace.is_none());
    assert!(!scheduler.io.port_table.is_port_open(&port).unwrap());
    let mut result = None;
    for _ in 0..256 {
        match scheduler.run_one() {
            crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value)
                if pid == caller =>
            {
                result = Some(dreamvm_etf::owned_to_etf(value).unwrap());
                break;
            }
            crate::RunResult::Exception(
                pid,
                dreamvm_interp::InterpError::OwnedUncaughtException(exception),
            ) if pid == caller && !trapping => {
                assert_eq!(exception.class(), dreamvm_error::Class::Exit);
                assert_eq!(
                    dreamvm_etf::owned_to_etf(exception.reason().clone()).unwrap(),
                    erly_etf::Term::Atom(Atom::known("noproc"))
                );
                return;
            }
            crate::RunResult::Exception(pid, failure) if pid == caller => {
                panic!("original caller must finish: {failure:?}")
            }
            _ => {}
        }
    }
    assert!(
        trapping,
        "late first-link failure must terminate its nontrapping caller"
    );
    assert_eq!(
        result,
        Some(erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(Atom::known("true")),
            erly_etf::Term::Atom(Atom::known("original_close")),
            erly_etf::Term::Atom(Atom::known("none")),
        ])),
        "an admitted live link consumes the original close reason exactly once"
    );
}
