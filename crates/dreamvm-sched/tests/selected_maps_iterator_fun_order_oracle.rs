#![cfg(feature = "beam")]

//! Real-BEAM differential for `maps:iterator/2` fun-order admission.

use std::process::Command;

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;

use dreamvm_bif_erlang::BifTable;

use dreamvm_ir::{DreamModule, lower};

use dreamvm_process::SpawnOpts;

use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};

use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};

const FIXTURE: &str = "maps_iterator_fun";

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

#[derive(Default)]
struct ListVisitor(Vec<i64>);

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

fn decode_list(value: OwnedTerm) -> Vec<i64> {
    let mut visitor = ListVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("selected maps iterator result is one small-integer list"));
    visitor.0
}

struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse maps_iterator_fun.beam");
        let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower iterator fixture");
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        // Fun comparators run through the real OTP maps body and lists:sort/2.
        for name in ["maps", "lists"] {
            let bytes = dreamvm_test_fixtures::otp_fixture_bytes(name)
                .unwrap_or_else(|| panic!("committed pinned OTP {name} fixture"));
            let repr = dreamvm_loader::parse_beam(bytes)
                .unwrap_or_else(|error| panic!("parse pinned {name}.beam: {error:?}"));
            let module = lower(&repr, &BifTable::new())
                .unwrap_or_else(|error| panic!("lower pinned {name}.beam: {error:?}"));
            scheduler
                .activate_portable_module(Arc::new(module))
                .unwrap_or_else(|error| panic!("activate pinned {name} owner: {error:?}"));
        }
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
                args: vec![OwnedTerm::portable_small(0).expect("small iterator argument")],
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
                    if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) =
                        &error
                    {
                        panic!(
                            "selected maps iterator fixture raised {:?}: {:?}, stack {:?}",
                            exception.class(),
                            dreamvm_etf::owned_to_etf(exception.reason().clone()),
                            dreamvm_etf::owned_to_etf(exception.stacktrace().clone()),
                        );
                    }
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
