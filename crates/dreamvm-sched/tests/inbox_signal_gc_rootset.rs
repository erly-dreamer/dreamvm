//! Real-BEAM inbox roots survive self-GC alongside an owned monitor signal.
//!
//! The message and monitor reason retain compound list payloads. Both arrive
//! before the receiver runs its explicit GC, then the real receive instructions
//! return the intact message and DOWN envelope through the owned exit boundary.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::lower;
use dreamvm_process::SpawnOpts;
use dreamvm_resources::cross_sched::{CrossSchedMonitorObject, CrossSchedSignal};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "selected_inbox_timer_authority";

fn activate_fixture(scheduler: &mut Scheduler) -> Arc<ActivatedExecutionModule> {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse real inbox fixture");
    let environment = scheduler.arc_environment();
    let module =
        lower(&repr, environment.bifs.bif_table.as_ref()).expect("lower real inbox fixture");
    scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate real inbox fixture once")
}

fn spawn_entry(
    scheduler: &mut Scheduler,
    module: &Arc<ActivatedExecutionModule>,
    function: &str,
) -> dreamvm_term::Pid {
    let function = scheduler.atom_table().intern(function).expect("entry atom");
    scheduler.spawn_activated_module(
        Arc::clone(module),
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    )
}

fn run_payload(
    scheduler: &mut Scheduler,
    module: &Arc<ActivatedExecutionModule>,
    function: &str,
) -> OwnedTerm {
    let pid = spawn_entry(scheduler, module, function);
    for _ in 0..200 {
        if let RunResult::Exited(exited, reason, result) = scheduler.run_one()
            && exited == pid
        {
            assert!(
                matches!(reason, SchedulerExitReason::Normal),
                "unexpected exit: {reason:?}"
            );
            return result;
        }
    }
    panic!("real payload producer {function} did not complete");
}

struct DownIdentity {
    reference: dreamvm_term::Ref,
    object: dreamvm_term::Pid,
    references: usize,
    pids: usize,
}
impl OwnedTermVisitor for DownIdentity {
    type Error = &'static str;
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::Reference(reference) => {
                if reference != self.reference {
                    return Err("DOWN reference changed");
                }
                self.references += 1;
            }
            OwnedTermVisitEvent::Pid(object) => {
                if object != self.object {
                    return Err("DOWN object changed");
                }
                self.pids += 1;
            }
            _ => {}
        }
        Ok(())
    }
}

fn assert_pinned_fixture_semantics() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP installation");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), \
         Self=self(), Self!{FIXTURE}:message(), \
         {{Pid,Ref}}=spawn_monitor(fun()->exit({FIXTURE}:reason()) end), \
         {{{{msg_tag,[10,20,30]}},{{'DOWN',Ref,process,Pid,{{down_reason,[10,20,30]}}}}}}={FIXTURE}:inbox_gc(), \
         T={FIXTURE}:arm(60000), true=is_reference(T), \
         R={FIXTURE}:read_timer(T), true=is_integer(R), true=R>0, \
         C={FIXTURE}:cancel_timer(T), true=is_integer(C), true=C>0, \
         false={FIXTURE}:read_timer(T), \
         A={FIXTURE}:arm(60000), {{cancel_timer,A,N}}={FIXTURE}:async_cancel(A), \
         true=is_integer(N), true=N>0, io:format(\"ok~n\"), halt().",
        fixture.display(),
    );
    let output = std::process::Command::new("timeout")
        .arg("10s")
        .arg(otp.root().join("bin/erl"))
        .args(["+S", "1:1", "-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run bounded pinned OTP fixture oracle");
    assert!(
        output.status.success(),
        "OTP fixture oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"ok\n");
}

#[test]
fn heap_message_and_signal_coexist_in_inbox_across_self_gc() {
    assert_pinned_fixture_semantics();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    // OTP erlang.erl:garbage_collect/0 calls the selected
    // erts_internal:garbage_collect(major) process BIF.
    let erlang = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
        .expect("parse pinned OTP erlang wrapper");
    let erlang = lower(&erlang, &bifs).expect("lower pinned OTP erlang wrapper");
    let mut scheduler = Scheduler::new(AtomTable::default(), bifs);
    scheduler
        .activate_portable_module(Arc::new(erlang))
        .expect("activate ordinary erlang self-GC wrapper");
    let module = activate_fixture(&mut scheduler);
    let message = run_payload(&mut scheduler, &module, "message");
    let reason = run_payload(&mut scheduler, &module, "reason");
    let expected_message = dreamvm_etf::owned_to_etf(message.clone()).expect("export message");
    let expected_reason = dreamvm_etf::owned_to_etf(reason.clone()).expect("export reason");
    let target = spawn_entry(&mut scheduler, &module, "target");
    let receiver = spawn_entry(&mut scheduler, &module, "inbox_gc");
    let monitor_ref = scheduler
        .vm_identity_domain()
        .mint_ref([77, 0, 0])
        .expect("local monitor reference");
    scheduler.test_with_resident_ops(|residents| {
        residents
            .monitor(&receiver, &target, monitor_ref.clone())
            .expect("admit the exact monitor origin");
    });
    assert!(scheduler.test_deliver_owned_message(&receiver, message));
    scheduler
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MonitorDown {
            target: receiver.clone(),
            mref: monitor_ref.clone(),
            object: CrossSchedMonitorObject::Pid(target.clone()),
            reason,
        });

    let mut result = None;
    let mut last_result = String::new();
    for _ in 0..200 {
        let iteration = scheduler.run_one();
        last_result = format!("{iteration:?}");
        match iteration {
            RunResult::Exited(exited, reason, value) if exited == receiver => {
                assert!(
                    matches!(reason, SchedulerExitReason::Normal),
                    "unexpected exit: {reason:?}"
                );
                result = Some(value);
                break;
            }
            RunResult::Exception(
                exited,
                dreamvm_interp::InterpError::OwnedUncaughtException(exception),
            ) if exited == receiver => {
                let (class, flags, reason, stacktrace) = exception.into_parts();
                panic!(
                    "inbox receiver raised {class:?} {flags:?}: reason={:?}, stacktrace={:?}",
                    dreamvm_etf::owned_to_etf(reason),
                    dreamvm_etf::owned_to_etf(stacktrace)
                );
            }
            RunResult::Exception(exited, error) if exited == receiver => {
                panic!("inbox receiver failed: {error:?}")
            }
            _ => {}
        }
    }
    let result = result.unwrap_or_else(|| {
        let retained = scheduler.test_with_resident(&receiver, |process| {
            (
                process.status.clone(),
                process.inbox.message_len(),
                process.inbox.signal_len(),
                process.has_staged_arrival(),
            )
        });
        panic!(
            "real inbox receiver did not complete: last={last_result}, exact resident={retained:?}"
        );
    });
    let mut identity = DownIdentity {
        reference: monitor_ref,
        object: target,
        references: 0,
        pids: 0,
    };
    result
        .clone()
        .visit_consuming(&mut identity)
        .unwrap_or_else(|_| panic!("preserve exact monitor identities"));
    assert_eq!(identity.references, 1);
    assert_eq!(identity.pids, 1);
    let result = dreamvm_etf::owned_to_etf(result).expect("export both surviving payloads");
    let EtfTerm::Tuple(fields) = &result else {
        panic!("receiver returns message and DOWN")
    };
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0], expected_message);
    let EtfTerm::Tuple(down) = &fields[1] else {
        panic!("monitor signal folds into DOWN")
    };
    assert_eq!(down.len(), 5);
    assert_eq!(down[0], EtfTerm::Atom(Atom::known("DOWN")));
    assert_eq!(down[2], EtfTerm::Atom(Atom::known("process")));
    assert_eq!(down[4], expected_reason);
}
