#![cfg(feature = "beam")]

//! Registered-name monitor identity differential at two scheduler homes.
//!
//! The committed fixture uses message barriers rather than sleeps. OTP runs
//! it with `+S 2:2`; DREAM fixes the watcher at home 0 and its original target
//! at home 1. Both must retain `{Name, Node}` through name reassignment, emit
//! exactly one DOWN for the original process, and cancel a sibling target half
//! before a demonitored process exits. Replacement processes are spawned by
//! the home-1 target so DREAM fixes every monitored target away from the
//! home-0 watcher.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{OwnedTerm, Pid};
use erly_etf::Term as EtfTerm;

const FIXTURE: &str = "registered_name_monitor_identity";
const EXPECTED: &str = "{ok,name_shape,reassigned_exit,one_down,replacement_alive,demonitor_flush}";

fn lower_fixture() -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse registered-name monitor fixture");
    lower(&repr, &fixture_bifs()).expect("lower registered-name monitor fixture")
}

fn fixture_bifs() -> BifTable {
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    table
}

fn tuple_atoms(term: &EtfTerm) -> Vec<String> {
    let EtfTerm::Tuple(tuple) = term else {
        panic!("fixture result must be a tuple, got {term:?}");
    };
    tuple
        .iter()
        .map(|element| match element {
            EtfTerm::Atom(atom) => atom.as_str().to_owned(),
            other => panic!("fixture result element must be an atom, got {other:?}"),
        })
        .collect()
}

fn owned_pid(sched: &mut Scheduler, identity: Pid) -> OwnedTerm {
    let coroutine = dreamvm_fiber::TestCoroutine::new(move |_yielder, ()| {
        dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
            let value = builder.pid(identity)?;
            builder.select_result(value)
        }))
    });
    let pid = dreamvm_sched::fiber::spawn_fiber(
        sched,
        dreamvm_fiber::FiberFuture::new(coroutine, "route-pid-input".to_owned()),
    );
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(exited, dreamvm_sched::SchedulerExitReason::Normal, value)
                if exited == pid =>
            {
                return value;
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("PID producer raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("PID producer exceeded 2000 slots")
}
fn run_dream_two_home() -> EtfTerm {
    let primary =
        Scheduler::new(AtomTable::default(), fixture_bifs()).expect("qualified test VM clock");
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 0));
    let mut schedulers = set.into_schedulers();
    let module = Arc::new(lower_fixture());
    for scheduler in &mut schedulers {
        // Demonitor's optional flush receive is the genuine preloaded body,
        // including the sibling cancellation path exercised by this fixture.
        {
            let repr =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
                    .unwrap();
            let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
            scheduler
                .activate_portable_module(Arc::new(module))
                .unwrap();
        }
    }
    let mut owners = Vec::new();
    for scheduler in &mut schedulers {
        owners.push(
            scheduler
                .activate_portable_module(Arc::clone(&module))
                .expect("activate exact fixture owner"),
        );
    }

    let target_fn = schedulers[1]
        .atom_table()
        .intern("target")
        .expect("intern target/0");
    let target = schedulers[1].spawn_activated_module(
        Arc::clone(&owners[1]),
        EntryPoint {
            function: target_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        let _ = schedulers[1].run_one();
    }

    let run_fn = schedulers[0]
        .atom_table()
        .intern("run")
        .expect("intern run/1");
    let target_argument = owned_pid(&mut schedulers[0], target);
    let watcher = schedulers[0].spawn_activated_module(
        Arc::clone(&owners[0]),
        EntryPoint {
            function: run_fn,
            args: vec![target_argument],
        },
        SpawnOpts::default(),
    );

    for _ in 0..50_000 {
        for scheduler in &mut schedulers {
            match scheduler.run_one() {
                RunResult::Exited(pid, _, value) if pid == watcher => {
                    return dreamvm_etf::owned_to_etf(value).expect("project exact fixture result");
                }
                RunResult::Exception(pid, error) if pid == watcher => match error {
                    dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) => {
                        let (class, _, reason, stack) = exception.into_parts();
                        let stack = format!("{:?}", dreamvm_etf::owned_to_etf(stack));
                        panic!(
                            "registered-name monitor raised {class:?}: {:?}; stack={}",
                            dreamvm_etf::owned_to_etf(reason),
                            stack.chars().take(1200).collect::<String>()
                        );
                    }
                    other => panic!("registered-name monitor fault: {other:?}"),
                },
                RunResult::NodeTerminated(reason) => {
                    panic!("registered-name monitor fixture terminated the node: {reason:?}")
                }
                _ => {}
            }
        }
    }
    panic!("registered-name monitor fixture exceeded its slot budget")
}

fn run_otp_two_scheduler() -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,registered_name_monitor_identity}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [registered_name_monitor_identity:otp()]), halt().",
        fixture_stem.display()
    );
    let output = Command::new(erl)
        .args(["+S", "2:2", "-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP registered-name monitor oracle");
    assert!(
        output.status.success(),
        "OTP registered-name monitor oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn registered_name_monitor_identity_matches_pinned_otp_at_two_schedulers() {
    let dream = run_dream_two_home();
    assert_eq!(
        tuple_atoms(&dream),
        vec![
            "ok",
            "name_shape",
            "reassigned_exit",
            "one_down",
            "replacement_alive",
            "demonitor_flush",
        ]
    );

    let Some(otp) = run_otp_two_scheduler() else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), EXPECTED);
}
