#![cfg(feature = "beam")]

//! Real init subscriptions preserve duplicates, late name lookup and started answers.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::Pid;
use erly_etf::Term;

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

fn spawn_entry(scheduler: &mut Scheduler, function: &str) -> Pid {
    let parsed =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("init_started_gate"))
            .expect("parse real init target fixture");
    let module = dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower init target fixture");
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate init target fixture");
    let function = scheduler.atom_table().intern(function).expect("entry atom");
    let entry = scheduler
        .prepare_selected_direct_entry(function, &[])
        .expect("prepare real entry");
    scheduler.spawn_activated_module(module, entry, SpawnOpts::default())
}

fn run_to_value(scheduler: &mut Scheduler, expected_pid: &Pid) -> Term {
    // The relay and each notification use the ordinary selected send stages.
    for _ in 0..64 {
        let outcome = scheduler.run_one();
        match outcome {
            RunResult::Exited(pid, reason, result) if &pid == expected_pid => {
                assert!(matches!(reason, dreamvm_sched::SchedulerExitReason::Normal));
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

fn run_until_registered(scheduler: &mut Scheduler, pid: &Pid, marker: &str) {
    let marker = scheduler.atom_table().intern(marker).expect("ready marker");
    for _ in 0..64 {
        if scheduler.process_services().whereis_name(&marker)
            == Some(dreamvm_process::RegName::Pid(pid.clone()))
        {
            return;
        }
        match scheduler.run_one() {
            RunResult::Drained => scheduler.park_for_io_public(1),
            RunResult::Exception(raised, error) if &raised == pid => {
                panic!("notifier raised before registration: {error:?}");
            }
            _ => {}
        }
    }
    panic!("notifier did not publish its subscription ready marker");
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
fn duplicate_subscriptions_each_receive_a_notification() {
    on_scheduler_stack(|| {
        let mut scheduler = new_scheduler();
        scheduler
            .arm_interactive_init_started_gate()
            .expect("arm clean init gate");
        let pid = spawn_entry(&mut scheduler, "duplicate");
        run_until_registered(&mut scheduler, &pid, "init_notify_duplicate_ready");
        scheduler
            .complete_interactive_init_started_gate()
            .expect("complete init");
        assert_eq!(
            run_to_value(&mut scheduler, &pid),
            Term::Atom(erly_symbols::Atom::known("true"))
        );
    });
}

#[test]
fn registered_name_is_resolved_after_subscription() {
    on_scheduler_stack(|| {
        let mut scheduler = new_scheduler();
        scheduler
            .arm_interactive_init_started_gate()
            .expect("arm clean init gate");
        let pid = spawn_entry(&mut scheduler, "late_name");
        run_until_registered(&mut scheduler, &pid, "init_notify_late_target");
        scheduler
            .complete_interactive_init_started_gate()
            .expect("complete init");
        assert_eq!(
            run_to_value(&mut scheduler, &pid),
            Term::Atom(erly_symbols::Atom::known("true"))
        );
    });
}

#[test]
fn disarmed_init_accepts_an_arbitrary_target_graph_like_otp() {
    on_scheduler_stack(|| {
        let mut scheduler = new_scheduler();
        let pid = spawn_entry(&mut scheduler, "arbitrary_started");
        assert_eq!(
            run_to_value(&mut scheduler, &pid),
            Term::Atom(erly_symbols::Atom::known("started"))
        );
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
        let fixture = dreamvm_test_fixtures::fixture_path("init_started_gate").with_extension("");
        let eval = format!(
            "{{module,init_started_gate}}=code:load_abs(\"{}\"),io:format(\"~p~n\",[init_started_gate:arbitrary_started()]),halt().",
            fixture.display()
        );
        let output = std::process::Command::new("timeout")
            .arg("10")
            .arg(otp.root().join("bin/erl"))
            .args(["+S", "1", "-noshell", "-eval"])
            .arg(eval)
            .output()
            .expect("run pinned OTP arbitrary target oracle");
        assert!(
            output.status.success(),
            "OTP failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"started\n");
    });
}
