//! Real pinned-OTP bytecode for in-slot self timer admission and custody.

use super::*;
use crate::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use std::time::{Duration, Instant};

fn fixture(function: &str) -> (Scheduler, DreamPid) {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler = Scheduler::new(AtomTable::default(), bifs).unwrap();
    let mut fixture_module = None;
    for bytes in [
        dreamvm_test_fixtures::fixture_bytes("otp/erlang"),
        include_bytes!("../../tests/fixtures_src/self_timer.beam").as_slice(),
    ] {
        let repr = dreamvm_loader::parse_beam(bytes).unwrap();
        let module =
            dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        fixture_module = Some(
            scheduler
                .activate_portable_module(Arc::new(module))
                .unwrap(),
        );
    }
    let module = fixture_module.unwrap();
    let function = scheduler.atom_table().intern(function).unwrap();
    let pid = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    (scheduler, pid)
}

fn run(function: &str) {
    let (mut scheduler, pid) = fixture(function);
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match scheduler.run_one() {
            RunResult::Exited(exited, reason, value) if exited == pid => {
                assert!(
                    matches!(reason, SchedulerExitReason::Normal),
                    "{function}: {reason:?}"
                );
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).unwrap(),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("ok"))
                );
                assert!(
                    scheduler.kernel.state.timers().is_empty(),
                    "recipient timers retire on completion"
                );
                return;
            }
            RunResult::Exception(exited, error) => panic!("{function}: {exited:?}: {error:?}"),
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            _ => {}
        }
    }
    panic!("{function} exceeded its scheduler deadline");
}

#[test]
fn self_timer_arm_never_parks_a_trap() {
    for function in ["arm_only", "start_only", "start4_only", "send4_only"] {
        let (mut scheduler, pid) = fixture(function);
        let mut returned = false;
        for _ in 0..32 {
            match scheduler.run_one() {
                RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                    struct Reference(bool);
                    impl dreamvm_term::OwnedTermVisitor for Reference {
                        type Error = ();
                        fn visit(
                            &mut self,
                            event: dreamvm_term::OwnedTermVisitEvent,
                        ) -> Result<(), ()> {
                            match event {
                                dreamvm_term::OwnedTermVisitEvent::Reference(_) => self.0 = true,
                                _ => return Err(()),
                            }
                            Ok(())
                        }
                    }
                    let mut reference = Reference(false);
                    value
                        .visit_consuming(&mut reference)
                        .unwrap_or_else(|_| panic!("timer returns a reference"));
                    assert!(reference.0);
                    assert!(scheduler.kernel.state.timers().is_empty());
                    returned = true;
                    break;
                }
                RunResult::Yielded(ref yielded) if yielded == &pid => {
                    // Initial admission and result/exit Service can return to
                    // the driver while preserving the logical allowance.
                    // Inspect the real parked continuation instead of treating
                    // every Service return as a TrapWaiting transition.
                    assert_eq!(
                        scheduler.kernel.with_beam_task(&pid, |task| {
                            !task.interp.has_parked_direct_process_bif_trap()
                        }),
                        Some(true),
                        "{function} installed a timer TrapFuture"
                    );
                    assert_eq!(
                        scheduler.kernel.with_resident(&pid, |process| {
                            process.pending_trap.is_none()
                                && process.status != ProcessStatus::TrapWaiting
                        }),
                        Some(true),
                        "{function} parked the caller"
                    );
                }
                other => panic!("{function} did not complete its self timer: {other:?}"),
            }
        }
        assert!(
            returned,
            "{function} exceeded its bounded Service transitions"
        );
    }
}

#[test]
fn self_timer_fire_read_cancel_matches_otp() {
    run("basic");
}

#[test]
fn self_timer_explicit_suspension_resume_matches_otp() {
    run("suspension");
}

#[test]
fn self_timer_batch_half_cancel_half_collect_matches_otp() {
    run("batch");
}
