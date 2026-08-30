//! Real-BEAM differential for selected bare-node application environment reads.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, Scheduler};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{RunResult, SchedulerExitReason};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::ReprView;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};

const FIXTURE: &str = "application_get_env_probe";
#[cfg(feature = "term-heap-kernel-migration")]
const DRIVE_BUDGET: usize = 100_000;

fn scenario() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse application_get_env_probe.beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower get-env fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact get-env fixture owner");
    (scheduler, owner)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_bare_node_get_env_preserves_otp_result_shapes() {
    let (mut scheduler, owner) = scenario();
    let function = scheduler
        .atom_table()
        .intern("run")
        .expect("intern get-env probe function");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let result = scheduler.run_entry(&entry).expect("get-env probe must run");
    assert!(
        matches!(
            result.view(),
            ReprView::Tuple(items)
                if items.len() == 2
                    && matches!(items[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "undefined")
                    && matches!(items[1].view(), ReprView::Atom(atom) if atom.atom().as_str() == "fallback")
        ),
        "bare-node get_env results must be {{undefined,fallback}}, got {result:?}",
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, PartialEq, Eq)]
enum Token {
    BeginTuple(usize),
    Atom(String),
    End,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct TokenVisitor(Vec<Token>);

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedTermVisitor for TokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        let token = match event {
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::Atom(atom) => Token::Atom(atom.as_str().to_owned()),
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected selected get-env result family"),
        };
        self.0.push(token);
        Ok(())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .expect("selected get-env result has one portable tuple shape");
    visitor.0
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_bare_node_get_env_preserves_otp_result_shapes() {
    let (mut scheduler, owner) = scenario();
    let function = scheduler
        .atom_table()
        .intern("run")
        .expect("intern get-env probe function");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                assert_eq!(
                    decode(value),
                    vec![
                        Token::BeginTuple(2),
                        Token::Atom("undefined".to_owned()),
                        Token::Atom("fallback".to_owned()),
                        Token::End,
                    ],
                );
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected get-env probe exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected get-env probe raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected get-env probe")
            }
            _ => {}
        }
    }
    panic!("selected get-env probe exceeded its scheduler budget");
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
        "{{module,application_get_env_probe}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [application_get_env_probe:run()]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP get-env oracle");
    assert!(
        output.status.success(),
        "OTP get-env oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn unknown_application_get_env_matches_pinned_otp() {
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; get-env oracle excluded precisely");
        return;
    };
    assert_eq!(output, "{undefined,fallback}\n");
}
