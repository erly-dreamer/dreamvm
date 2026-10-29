#![cfg(feature = "beam")]

//! Real-BEAM differential for selected `erlang:get_module_info/2` admission.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::Scheduler;

use dreamvm_sched::{RunResult, SchedulerExitReason};

use erly_etf::Term;

use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use erly_symbols::Atom;

const FIXTURE: &str = "bs_test_tail2_fixture";

const DRIVE_BUDGET: usize = 100_000;

fn scenario() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse bs_test_tail2_fixture.beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower module-info fixture");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact module-info fixture owner");
    (scheduler, owner)
}

fn entry(
    scheduler: &mut Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    key: &'static str,
) -> dreamvm_term::Pid {
    let function = scheduler
        .atom_table()
        .intern("module_info")
        .expect("intern module_info function");
    let entry = scheduler
        .prepare_selected_direct_entry(function, &[Term::Atom(Atom::known(key))])
        .expect("prepare module-info key in the exact scheduler VM");
    scheduler.spawn_activated_module(owner, entry, SpawnOpts::default())
}

enum ExpectedScalar {
    Atom(&'static str),
    Nil,
}

struct ScalarVisitor {
    expected: ExpectedScalar,
    seen: bool,
}

impl OwnedTermVisitor for ScalarVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        if self.seen {
            return Err("module-info result contains multiple values");
        }
        match (&self.expected, event) {
            (ExpectedScalar::Atom(expected), OwnedTermVisitEvent::Atom(atom))
                if atom.as_str() == *expected =>
            {
                self.seen = true;
                Ok(())
            }
            (ExpectedScalar::Nil, OwnedTermVisitEvent::Nil) => {
                self.seen = true;
                Ok(())
            }
            _ => Err("module-info result has the wrong scalar shape"),
        }
    }
}

fn assert_selected_scalar(value: OwnedTerm, expected: ExpectedScalar) {
    let mut visitor = ScalarVisitor {
        expected,
        seen: false,
    };
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("visit selected module-info result"));
    assert!(visitor.seen, "selected module-info result must visit once");
}

fn run_selected(
    scheduler: &mut Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    key: &'static str,
) -> OwnedTerm {
    let target = entry(scheduler, owner, key);
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == target => {
                return value;
            }
            RunResult::Exited(pid, reason, _) if pid == target => {
                panic!("module_info({key}) exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == target => {
                panic!("module_info({key}) raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving module_info({key})")
            }
            _ => {}
        }
    }
    panic!("module_info({key}) exceeded its scheduler budget");
}

#[test]
fn selected_module_info_fixture_preserves_exact_metadata_results() {
    let (mut scheduler, owner) = scenario();
    let module = run_selected(&mut scheduler, Arc::clone(&owner), "module");
    assert_selected_scalar(module, ExpectedScalar::Atom(FIXTURE));
    let native_addresses = run_selected(&mut scheduler, owner, "native_addresses");
    assert_selected_scalar(native_addresses, ExpectedScalar::Nil);
}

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
        "{{module,bs_test_tail2_fixture}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n~0p~n\", \
         [bs_test_tail2_fixture:module_info(module), \
          bs_test_tail2_fixture:module_info(native_addresses)]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP module-info oracle");
    assert!(
        output.status.success(),
        "OTP module-info oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn module_info_metadata_results_match_pinned_otp() {
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; module-info oracle excluded precisely");
        return;
    };
    assert_eq!(output, "bs_test_tail2_fixture\n[]\n");
}
