//! Hibernation entry and continuation semantics through committed OTP bytecode.
//!
//! The real fixture proves stack abandonment for hibernate/3, message-driven
//! resume, argument validation, and a non-receive hibernate/0 continuation.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::lower;
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::OwnedTerm;
use erly_etf::Term;
use erly_symbols::Atom;

fn build_scheduler() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    let mut scheduler =
        Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
    let table = scheduler.arc_environment().bifs.bif_table.clone();
    for name in ["otp/erlang", "hibernate_entry"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse pinned hibernate bytecode");
        let module = lower(&repr, table.as_ref()).expect("lower pinned hibernate bytecode");
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact hibernate owner");
        if name == "hibernate_entry" {
            return (scheduler, module);
        }
    }
    unreachable!("fixture entry is last")
}

fn spawn(
    scheduler: &mut Scheduler,
    module: Arc<ActivatedExecutionModule>,
    entry: &str,
) -> dreamvm_term::Pid {
    let function = scheduler.atom_table().intern(entry).expect("fixture entry");
    scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    )
}

fn drive_until_exit(
    scheduler: &mut Scheduler,
    pid: &dreamvm_term::Pid,
    slots: usize,
) -> Option<Term> {
    for _ in 0..slots {
        match scheduler.run_one() {
            RunResult::Exited(exited, _, value) if &exited == pid => {
                return Some(dreamvm_etf::owned_to_etf(value).expect("hibernate result exports"));
            }
            RunResult::Exception(exited, error) if &exited == pid => {
                panic!("hibernate failed: {error:?}")
            }
            _ => {}
        }
    }
    None
}

fn drive_until_exception(scheduler: &mut Scheduler, pid: &dreamvm_term::Pid, slots: usize) -> Term {
    for _ in 0..slots {
        match scheduler.run_one() {
            RunResult::Exception(
                exited,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
            ) if &exited == pid => {
                let (_, _, reason, _) = exception.into_parts();
                return dreamvm_etf::owned_to_etf(reason).expect("hibernate exception exports");
            }
            RunResult::Exception(exited, error) if &exited == pid => {
                panic!("unexpected interpreter failure: {error:?}")
            }
            RunResult::Exited(exited, _, value) if &exited == pid => panic!(
                "clean exit instead of exception: {:?}",
                dreamvm_etf::owned_to_etf(value)
            ),
            _ => {}
        }
    }
    panic!("process did not raise within {slots} slots");
}

fn park(scheduler: &mut Scheduler, pid: &dreamvm_term::Pid) {
    for _ in 0..10 {
        match scheduler.run_one() {
            RunResult::Exited(exited, _, value) if &exited == pid => panic!(
                "hibernate exited instead of parking: {:?}",
                dreamvm_etf::owned_to_etf(value)
            ),
            RunResult::Exception(exited, error) if &exited == pid => {
                panic!("hibernate failed instead of parking: {error:?}")
            }
            RunResult::Waiting(waiting) if &waiting == pid => break,
            RunResult::Drained => break,
            _ => {}
        }
    }
    assert_eq!(
        scheduler.test_with_resident(pid, |process| process.status.clone()),
        Some(ProcessStatus::Waiting),
        "hibernate must park awaiting a message"
    );
}

fn wake(scheduler: &mut Scheduler, pid: &dreamvm_term::Pid) {
    assert!(
        scheduler.test_deliver_owned_message(pid, OwnedTerm::portable_atom(Atom::known("ping"))),
        "selected delivery to hibernated owner succeeds"
    );
    scheduler.wake_for_signal(pid.clone());
}

#[test]
fn hibernate3_parks_then_resumes_via_mfa_on_message() {
    let (mut scheduler, module) = build_scheduler();
    let pid = spawn(&mut scheduler, module, "start");
    let ordinary_gc_before = scheduler.vm_registries().gc_accounting.totals();
    park(&mut scheduler, &pid);
    assert_eq!(
        scheduler.vm_registries().gc_accounting.totals(),
        ordinary_gc_before,
        "hibernate leaves ordinary GC count and reclaimed words unchanged"
    );
    #[cfg(feature = "test-observability")]
    assert_eq!(
        scheduler.running_process_gc_root_observation(),
        Default::default(),
        "hibernate collection is not running-process collection"
    );
    wake(&mut scheduler, &pid);
    let result = drive_until_exit(&mut scheduler, &pid, 20).expect("hibernate resumes and exits");
    assert_eq!(
        result,
        Term::Atom(Atom::known("awake")),
        "resume MFA returns its argument, never the caller's -1 sentinel"
    );
}

#[test]
fn hibernate3_unresolvable_mfa_raises_undef() {
    let (mut scheduler, module) = build_scheduler();
    let pid = spawn(&mut scheduler, module, "ghost");
    let reason = drive_until_exception(&mut scheduler, &pid, 10);
    assert_eq!(
        reason,
        Term::Atom(Atom::known("undef")),
        "unresolvable MFA raises undef"
    );
}

#[test]
fn hibernate3_non_atom_module_raises_badarg() {
    let (mut scheduler, module) = build_scheduler();
    let pid = spawn(&mut scheduler, module, "bad_module");
    let reason = drive_until_exception(&mut scheduler, &pid, 10);
    assert_eq!(
        reason,
        Term::Atom(Atom::known("badarg")),
        "non-atom module does not park"
    );
}

#[test]
fn hibernate0_resumes_caller_with_ok_when_no_receive_follows() {
    let (mut scheduler, module) = build_scheduler();
    let pid = spawn(&mut scheduler, module, "zero");
    park(&mut scheduler, &pid);
    wake(&mut scheduler, &pid);
    let result = drive_until_exit(&mut scheduler, &pid, 20).expect("hibernate/0 resumes and exits");
    assert_eq!(
        result,
        Term::Atom(Atom::known("ok")),
        "non-receive continuation returns ok"
    );
}
