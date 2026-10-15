//! Real linked-Port receipt progress must not inherit another endpoint's backoff.

use super::*;
use std::time::Duration;

#[test]
fn real_port_exit_progress_resets_backoff_between_original_endpoints() {
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(run_progress_law)
        .unwrap()
        .join()
        .unwrap();
}

fn run_progress_law() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler =
        crate::Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap();
    let clock = scheduler.enable_virtual_clock();
    clock.freeze();
    let parsed =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fun_call_test")).unwrap();
    let module =
        dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
    let function = scheduler.atom_table().intern("tail_park").unwrap();
    let controller = scheduler.spawn_activated_module(
        module,
        crate::EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    for _ in 0..128 {
        let _ = scheduler.run_one();
        if scheduler
            .kernel
            .with_resident(&controller, |resident| {
                resident.status == dreamvm_process::ProcessStatus::Waiting
            })
            .unwrap_or(false)
        {
            break;
        }
    }
    assert!(
        scheduler
            .kernel
            .with_resident(&controller, |resident| {
                resident.status == dreamvm_process::ProcessStatus::Waiting
            })
            .unwrap()
    );
    // These are actual published RAM driver seats with the controller's original
    // link endpoints. Generic owner exit submits their real Home requests and
    // waits for the same receipts as classic TCP/UDP. No identity is fabricated.
    let ports: Vec<_> = (0..32)
        .map(|_| {
            scheduler
                .io
                .port_table
                .register_ram_file(true, controller.clone())
                .unwrap()
        })
        .collect();
    assert_eq!(
        scheduler
            .io
            .port_table
            .linked_ports_for_owner(&controller)
            .unwrap()
            .len(),
        32
    );
    let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
        &erly_etf::Term::Atom(erly_symbols::Atom::known("stop")),
        scheduler.vm_identity_domain(),
        dreamvm_etf::SelectedEtfTermBuildLimits::new(16, 1024),
    )
    .unwrap();
    let envelope = dreamvm_resources::OwnedMessageEnvelope::from_etf_recipe(
        recipe,
        dreamvm_resources::StagedToken::Reset,
        false,
        dreamvm_resources::SelectedMessageFrom::Process(controller.clone()),
    );
    assert!(
        scheduler
            .kernel
            .publish_selected_message_envelope(&controller, envelope, true)
            .unwrap()
            .is_some()
    );
    let mut first_due = None;
    for _ in 0..128 {
        let _ = scheduler.run_one();
        first_due = scheduler.kernel.pending_owner_exit_retry_deadline();
        if first_due.is_some() {
            break;
        }
    }
    let first_due = first_due.expect("normal exit retains its first original Port receipt");
    assert!(
        !scheduler
            .kernel
            .state()
            .live_set_handle()
            .contains(&controller)
    );
    // Driving a not-yet-due original head cannot change its deadline or advance
    // the retry timer. This is a real frozen VM clock, not a wall-time assertion.
    for _ in 0..64 {
        let _ = scheduler.run_one();
        assert_eq!(
            scheduler.kernel.pending_owner_exit_retry_deadline(),
            Some(first_due)
        );
    }
    let mut completed = false;
    for _ in 0..512 {
        clock.advance(Duration::from_millis(2));
        match scheduler.run_one() {
            crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value) => {
                assert_eq!(pid, controller);
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).unwrap(),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("ok"))
                );
                completed = true;
                break;
            }
            crate::RunResult::Exception(pid, error) => panic!("fixture {pid:?}: {error:?}"),
            crate::RunResult::Exited(pid, reason, _) => panic!("fixture {pid:?}: {reason:?}"),
            _ => {}
        }
    }
    assert!(
        completed,
        "32 successful original endpoint receipts must finish within 1024 virtual ms, without accumulating earlier endpoints' backoff"
    );
    assert!(scheduler.kernel.resident_pid(&controller).is_none());
    assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 0);
    assert!(scheduler.io.port_table.is_empty());
    for port in ports {
        assert!(!scheduler.io.port_table.is_ram_file(&port).unwrap());
        assert!(
            scheduler
                .io
                .port_table
                .selected_port_home(&port)
                .unwrap()
                .is_none()
        );
    }
}
