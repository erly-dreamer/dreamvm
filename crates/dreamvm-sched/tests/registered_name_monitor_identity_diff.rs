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
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{ReprView, Term};

const FIXTURE: &str = "registered_name_monitor_identity";
const EXPECTED: &str = "{ok,name_shape,reassigned_exit,one_down,replacement_alive,demonitor_flush}";

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn lower_fixture(scheduler: &Scheduler) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse registered-name monitor fixture");
    lower(
        &repr,
        &TableLowerer(scheduler.atom_table()),
        &BifTable::new(),
    )
    .expect("lower registered-name monitor fixture")
}

fn tuple_atoms(term: &Term) -> Vec<String> {
    let ReprView::Tuple(elements) = term.view() else {
        panic!("fixture result must be a tuple, got {term:?}");
    };
    elements
        .iter()
        .map(|element| match element.view() {
            ReprView::Atom(atom) => atom.atom().as_str().to_owned(),
            other => panic!("fixture result element must be an atom, got {other:?}"),
        })
        .collect()
}

fn run_dream_two_home() -> Term {
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 0));
    let mut schedulers = set.into_schedulers();
    let module = lower_fixture(&schedulers[0]);
    for scheduler in &mut schedulers {
        scheduler.register_module(Arc::new(module.clone()));
    }

    let target_fn = schedulers[1]
        .atom_table()
        .intern("target")
        .expect("intern target/0");
    let target = schedulers[1].spawn(
        module.clone(),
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
    let watcher = schedulers[0].spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![Term::pid(target)],
        },
        SpawnOpts::default(),
    );

    for _ in 0..50_000 {
        for scheduler in &mut schedulers {
            match scheduler.run_one() {
                RunResult::Exited(pid, _, value) if pid == watcher => return value,
                RunResult::Exception(pid, error) if pid == watcher => {
                    panic!("registered-name monitor fixture raised: {error:?}")
                }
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
