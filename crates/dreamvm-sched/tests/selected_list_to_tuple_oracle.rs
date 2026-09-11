//! Real-BEAM differential for selected `erlang:list_to_tuple/1`.

#![cfg(feature = "term-heap-kernel-migration")]

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_error::BifVisibility;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};

const FIXTURE: &str = "list_to_tuple_selected";
const DRIVE_BUDGET: usize = 100_000;

fn fixture_bif_table() -> BifTable {
    fn unexpected_fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> dreamvm_bif_traits::NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut table = BifTable::new();
    assert!(
        table.lookup("erlang", "list_to_tuple", 1).is_some(),
        "the normal selected BIF table links erlang:list_to_tuple/1"
    );
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|&(module, function, arity)| table.lookup(module, function, arity).is_none())
        .map(|(module, function, arity)| BifRegistration {
            module,
            function,
            arity,
            cost_model: BifCostModel::Constant(1),
            func: unexpected_fixture_bif,
            cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        })
        .collect::<Vec<_>>();
    table.extend_entries(missing);
    table
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Atom(String),
    Small(i64),
    BeginTuple(usize),
    End,
}

#[derive(Default)]
struct TokenVisitor(Vec<Token>);

impl OwnedTermVisitor for TokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        let token = match event {
            OwnedTermVisitEvent::Atom(value) => Token::Atom(value.as_str().to_owned()),
            OwnedTermVisitEvent::Small(value) => Token::Small(value),
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected selected list_to_tuple result family"),
        };
        self.0.push(token);
        Ok(())
    }
}

fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    assert!(
        value.visit_consuming(&mut visitor).is_ok(),
        "selected list_to_tuple result has the expected portable shape"
    );
    visitor.0
}

struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse list_to_tuple_selected.beam");
        let table = fixture_bif_table();
        let module: DreamModule = lower(&repr, &table).expect("lower list_to_tuple fixture");
        let mut scheduler = Scheduler::new(AtomTable::default(), table);
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact selected list_to_tuple owner");
        Self { scheduler, owner }
    }

    fn run(&mut self, function: &str) -> Vec<Token> {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern list_to_tuple fixture function");
        let entry = self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            EntryPoint {
                function,
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );

        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                    return decode(value);
                }
                RunResult::Exited(pid, reason, _) if pid == entry => {
                    panic!("selected list_to_tuple fixture exited abnormally: {reason:?}")
                }
                RunResult::Exception(pid, error) if pid == entry => {
                    panic!("selected list_to_tuple fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected list_to_tuple fixture")
                }
                _ => {}
            }
        }
        panic!("selected list_to_tuple fixture did not finish")
    }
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
        "{{module,list_to_tuple_selected}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n~0p~n~0p~n~0p~n\", \
         [list_to_tuple_selected:empty(), \
          list_to_tuple_selected:mixed(), \
          list_to_tuple_selected:improper(), \
          list_to_tuple_selected:non_list()]), halt().",
        fixture_stem.display()
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP list_to_tuple oracle");
    assert!(
        output.status.success(),
        "OTP list_to_tuple oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn selected_list_to_tuple_matches_pinned_otp_for_values_and_badarg() {
    let mut scenario = Scenario::new();
    assert_eq!(
        scenario.run("empty"),
        vec![Token::BeginTuple(0), Token::End]
    );
    assert_eq!(
        scenario.run("mixed"),
        vec![
            Token::BeginTuple(3),
            Token::Atom("ok".to_owned()),
            Token::Small(42),
            Token::BeginTuple(2),
            Token::Atom("nested".to_owned()),
            Token::Small(9),
            Token::End,
            Token::End,
        ]
    );
    for function in ["improper", "non_list"] {
        assert_eq!(
            scenario.run(function),
            vec![
                Token::BeginTuple(2),
                Token::Atom("error".to_owned()),
                Token::Atom("badarg".to_owned()),
                Token::End,
            ]
        );
    }

    let Some(otp) = run_pinned_otp() else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(
        otp,
        "{}\n{ok,42,{nested,9}}\n{error,badarg}\n{error,badarg}\n"
    );
}
