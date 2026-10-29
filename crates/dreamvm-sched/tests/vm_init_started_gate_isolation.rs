#![cfg(feature = "beam")]

//! Scheduler-owned completion of `init:notify_when_started/1` subscriptions.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerSet};
use dreamvm_term::Pid;
use erly_etf::Term;

fn spawn_notifier(scheduler: &mut Scheduler, _name: &str, wait_for_completion: bool) -> Pid {
    let parsed =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("init_started_gate"))
            .expect("parse committed init notifier");
    let module = dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower init notifier");
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate init notifier");
    let function = scheduler.atom_table().intern("run").expect("entry atom");
    let entry = scheduler
        .prepare_selected_direct_entry(
            function,
            &[Term::Atom(erly_symbols::Atom::known(
                if wait_for_completion { "true" } else { "false" },
            ))],
        )
        .expect("qualify notifier input");
    scheduler.spawn_activated_module(module, entry, SpawnOpts::default())
}

fn new_scheduler() -> Scheduler {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    let script = dreamvm_code_server::BootScript {
        name: "init-started-gate".into(),
        version: "1".into(),
        instructions: vec![dreamvm_code_server::BootInstruction::Apply(
            dreamvm_code_server::ApplyEntry {
                module: erly_symbols::Atom::known("dreamvm_user_io"),
                function: erly_symbols::Atom::known("ensure_init_relay"),
                args: vec![],
            },
        )],
    };
    dreamvm_sched::BootExecutor::new(&mut scheduler)
        .with_apply_slot_budget(16)
        .run(&script)
        .expect("bring up the genuine registered init relay");
    scheduler
}

fn scheduler_with_notifier(name: &str, wait_for_completion: bool) -> (Scheduler, Pid) {
    let mut scheduler = new_scheduler();
    let pid = spawn_notifier(&mut scheduler, name, wait_for_completion);
    (scheduler, pid)
}

fn run_to_value(scheduler: &mut Scheduler, expected_pid: &Pid) -> Term {
    for _ in 0..16 {
        let outcome = scheduler.run_one();
        match outcome {
            RunResult::Exited(pid, _, result) if &pid == expected_pid => {
                return dreamvm_etf::owned_to_etf(result).expect("project notifier result");
            }
            RunResult::Exception(pid, error) if &pid == expected_pid => {
                if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = &error
                {
                    panic!(
                        "notifier raised {:?}, reason {:?}, stack {:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone())
                    );
                }
                panic!("notifier raised {error:?}");
            }
            RunResult::Drained => scheduler.park_for_io_public(1),
            _ => {}
        }
    }
    panic!("notifier did not exit");
}

fn run_to_atom(scheduler: &mut Scheduler, expected_pid: &Pid) -> String {
    let result = run_to_value(scheduler, expected_pid);
    let Term::Atom(atom) = &result else {
        panic!("notify_when_started result must be an atom, got {result:?}");
    };
    atom.as_str().to_owned()
}

fn run_until_waiting(scheduler: &mut Scheduler, pid: &Pid) {
    let mut observed_wait = false;
    // Selected comparison services can also wait. Drive the bounded setup
    // through their ordinary wake lane before completing the startup gate.
    for _ in 0..16 {
        match scheduler.run_one() {
            RunResult::Waiting(waiting) if &waiting == pid => observed_wait = true,
            RunResult::Drained => scheduler.park_for_io_public(1),
            RunResult::Exception(raised, error) if &raised == pid => {
                panic!("notifier raised before receiving: {error:?}");
            }
            _ => {}
        }
    }
    assert!(observed_wait, "notifier did not wait for init completion");
}

fn assert_started_message(message: &Term) {
    assert_eq!(
        message,
        &Term::Tuple(vec![
            Term::Atom(erly_symbols::Atom::known("init")),
            Term::Atom(erly_symbols::Atom::known("started")),
        ])
    );
}

fn on_scheduler_stack(body: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .name("init-started-gate".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(body)
        .expect("start production-stack notifier fixture")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}

#[test]
fn independently_booting_vms_complete_only_their_exact_subscribers() {
    on_scheduler_stack(|| {
        let (mut a, pid_a) = scheduler_with_notifier("a", true);
        let (mut b, pid_b) = scheduler_with_notifier("b", false);
        assert_eq!(pid_a, pid_b, "independent nonode pid spaces overlap");
        assert!(pid_a.local_parts(a.vm_identity_domain()).is_some());
        assert!(
            pid_a.local_parts(b.vm_identity_domain()).is_none(),
            "matching visible pid fields must not confer authority in another VM"
        );

        a.arm_interactive_init_started_gate().expect("arm VM gate");
        run_until_waiting(&mut a, &pid_a);
        assert_eq!(run_to_atom(&mut b, &pid_b), "started");
        assert!(
            dreamvm_bif_erlang::vm_registries::current_vm().is_none(),
            "scheduler context must be clear before boot completion"
        );

        a.complete_interactive_init_started_gate()
            .expect("complete this VM gate");
        assert_started_message(&run_to_value(&mut a, &pid_a));
    });
}

#[test]
fn siblings_share_the_transition_and_recreated_vms_start_disarmed() {
    on_scheduler_stack(|| {
        let mut schedulers = SchedulerSet::build(new_scheduler(), 2).into_schedulers();
        let mut sibling = schedulers.pop().expect("sibling owner");
        let mut primary = schedulers.pop().expect("primary init owner");
        primary
            .arm_interactive_init_started_gate()
            .expect("arm VM gate");

        let sibling_pid = spawn_notifier(&mut sibling, "sibling", true);
        run_until_waiting(&mut sibling, &sibling_pid);
        sibling
            .complete_interactive_init_started_gate()
            .expect("complete sibling gate");
        // The real init relay is owned by the primary. Preserve the original
        // per-owner drive bound while advancing both actual owners.
        let mut result = None;
        for _ in 0..16 {
            for owner in [&mut primary, &mut sibling] {
                match owner.run_one() {
                    RunResult::Exited(pid, _, value) if pid == sibling_pid => {
                        result =
                            Some(dreamvm_etf::owned_to_etf(value).expect("project sibling result"));
                    }
                    RunResult::Exception(pid, error) if pid == sibling_pid => {
                        panic!("sibling notifier raised {error:?}");
                    }
                    RunResult::Drained => owner.park_for_io_public(1),
                    _ => {}
                }
            }
            if result.is_some() {
                break;
            }
        }
        assert_started_message(&result.expect("sibling notifier did not exit"));

        let late_pid = spawn_notifier(&mut primary, "late", false);
        assert_eq!(run_to_atom(&mut primary, &late_pid), "started");
        drop(sibling);
        drop(primary);

        let (mut recreated, recreated_pid) = scheduler_with_notifier("recreated", false);
        assert_eq!(run_to_atom(&mut recreated, &recreated_pid), "started");
    });
}

#[test]
fn completion_ignores_a_subscriber_that_already_exited() {
    on_scheduler_stack(|| {
        let (mut scheduler, pid) = scheduler_with_notifier("dead", false);
        scheduler
            .arm_interactive_init_started_gate()
            .expect("arm VM gate");
        assert_eq!(run_to_atom(&mut scheduler, &pid), "ok");

        scheduler
            .complete_interactive_init_started_gate()
            .expect("complete after subscriber exit");
        let late_pid = spawn_notifier(&mut scheduler, "after_dead", false);
        assert_eq!(run_to_atom(&mut scheduler, &late_pid), "started");
    });
}
