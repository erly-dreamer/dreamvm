//! Real-BEAM differential for `maps:iterator/2` fun-order admission.

use std::process::Command;

#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::Arc;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_ir::{DreamModule, lower};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::SpawnOpts;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Term};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_test_harness::Harness;

const FIXTURE: &str = "maps_iterator_fun";
#[cfg(feature = "term-heap-kernel-migration")]
const DRIVE_BUDGET: usize = 100_000;

fn run_pinned_otp() -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,maps_iterator_fun}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n~0p~n\", \
         [maps_iterator_fun:descending(0), maps_iterator_fun:ascending(0)]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP maps iterator oracle");
    assert!(
        output.status.success(),
        "OTP maps iterator oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn list(values: impl IntoIterator<Item = i64>) -> Term {
    let mut values = values.into_iter().collect::<Vec<_>>();
    let mut result = Term::nil();
    while let Some(value) = values.pop() {
        result = Term::cons(Term::int(value), result);
    }
    result
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_default(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("maps_iterator_fun fixture must load");
    harness
        .run_scheduled(FIXTURE, function, &[Term::int(0)])
        .result
        .unwrap_or_else(|error| panic!("{function}/1 raised: {error:?}"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_maps_iterator_fun_order_matches_pinned_otp() {
    assert_eq!(run_default("descending"), list([3, 2, 1]));
    assert_eq!(run_default("ascending"), list([1, 2, 3]));
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maps iterator oracle excluded precisely");
        return;
    };
    assert_eq!(output, "[3,2,1]\n[1,2,3]\n");
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct ListVisitor(Vec<i64>);

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedTermVisitor for ListVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::Small(value) => self.0.push(value),
            OwnedTermVisitEvent::BeginCons
            | OwnedTermVisitEvent::Nil
            | OwnedTermVisitEvent::End => {}
            _ => return Err("unexpected selected maps iterator result family"),
        }
        Ok(())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn decode_list(value: OwnedTerm) -> Vec<i64> {
    let mut visitor = ListVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .expect("selected maps iterator result is one small-integer list");
    visitor.0
}

#[cfg(feature = "term-heap-kernel-migration")]
struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Scenario {
    fn new() -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse maps_iterator_fun.beam");
        let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower iterator fixture");
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact maps iterator owner");
        Self { scheduler, owner }
    }

    fn run(&mut self, function: &str) -> Vec<i64> {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern maps iterator function");
        let entry = self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            EntryPoint {
                function,
                args: vec![Term::int(0)],
            },
            SpawnOpts::default(),
        );
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                    return decode_list(value);
                }
                RunResult::Exited(pid, reason, _) if pid == entry => {
                    panic!("selected maps iterator fixture exited abnormally: {reason:?}")
                }
                RunResult::Exception(pid, error) if pid == entry => {
                    panic!("selected maps iterator fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected maps iterator fixture")
                }
                _ => {}
            }
        }
        panic!("selected maps iterator fixture exceeded its scheduler budget")
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_maps_iterator_fun_order_matches_pinned_otp() {
    let mut scenario = Scenario::new();
    assert_eq!(scenario.run("descending"), vec![3, 2, 1]);
    assert_eq!(scenario.run("ascending"), vec![1, 2, 3]);
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maps iterator oracle excluded precisely");
        return;
    };
    assert_eq!(output, "[3,2,1]\n[1,2,3]\n");
}
