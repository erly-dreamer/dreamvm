//! Real-BEAM differential for selected `erlang:list_to_tuple/1`.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::BifVisibility;
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{BifResolver, OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use erly_symbols::Atom;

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
    table.extend_process_bif_resolver();
    assert!(
        table.lookup("erlang", "list_to_tuple", 1).is_some(),
        "the normal selected BIF table links erlang:list_to_tuple/1"
    );
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|&(module, function, arity)| {
            table.lookup(module, function, arity).is_none()
                && table
                    .resolve_process_bif_index(&Atom::known(module), &Atom::known(function), arity)
                    .is_none()
        })
        .map(|(module, function, arity)| BifRegistration {
            module,
            function,
            arity,
            cost_model: BifCostModel::Constant(1),
            func: unexpected_fixture_bif,
            cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        })
        .collect::<Vec<_>>();
    table.extend_entries(missing);
    table
}

fn function_body<'module>(
    module: &'module DreamModule,
    name: &str,
    arity: u32,
) -> &'module [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function name is an atom");
    let start = module
        .resolve_function(&name, arity)
        .unwrap_or_else(|| panic!("fixture must define {name}/{arity}"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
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
        let list_to_tuple = table
            .lookup("erlang", "list_to_tuple", 1)
            .expect("the selected stateless BIF table owns erlang:list_to_tuple/1");
        for function in ["convert", "catch_convert"] {
            assert_eq!(
                function_body(&module, function, 1)
                    .iter()
                    .filter(|instruction| {
                        let Instruction::CallExt { arity: 1, dest } = instruction else {
                            return false;
                        };
                        module
                            .atom(dest.module)
                            .is_some_and(|atom| atom.as_str() == "erlang")
                            && module
                                .atom(dest.function)
                                .is_some_and(|atom| atom.as_str() == "list_to_tuple")
                            && dest.bif_ref() == Some(list_to_tuple)
                            && dest.process_bif_index().is_none()
                    })
                    .count(),
                1,
                "{function}/1 executes one real selected list_to_tuple/1 CallExt",
            );
        }
        let mut scheduler =
            Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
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

#[cfg(feature = "test-observability")]
#[test]
fn ordinary_and_direct_process_bif_report_injected_term_build_retirement_after_terminals() {
    assert_eq!(
        Scheduler::test_take_selected_resident_build_retirement_reports(),
        0,
    );

    let mut ordinary = Scenario::new();
    let function = ordinary
        .scheduler
        .atom_table()
        .intern("convert")
        .expect("intern list_to_tuple fixture function");
    let pid = ordinary.scheduler.spawn_activated_module(
        Arc::clone(&ordinary.owner),
        EntryPoint {
            function,
            args: vec![OwnedTerm::portable_nil()],
        },
        SpawnOpts::default(),
    );
    ordinary
        .scheduler
        .test_arm_process_region_term_build_retirement_incident();
    assert_eq!(
        Scheduler::test_take_selected_resident_build_retirement_reports(),
        0,
    );
    let result = (0..DRIVE_BUDGET)
        .find_map(|_| match ordinary.scheduler.run_one() {
            RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                Some(decode(value))
            }
            RunResult::Exited(exited, reason, _) if exited == pid => {
                panic!("selected list_to_tuple fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("selected list_to_tuple fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected list_to_tuple fixture")
            }
            _ => None,
        })
        .expect("selected list_to_tuple retirement-incident fixture did not finish");
    assert_eq!(
        result,
        vec![
            Token::BeginTuple(2),
            Token::Atom("value".to_owned()),
            Token::BeginTuple(0),
            Token::End,
            Token::End,
        ],
    );
    assert_eq!(
        Scheduler::test_take_selected_resident_build_retirement_reports(),
        1,
        "the ordinary ReturnBuild terminal publishes before one incident report",
    );
    assert_eq!(
        Scheduler::test_take_selected_resident_build_retirement_reports(),
        0,
        "the ordinary retirement incident is reported exactly once",
    );

    for (target, bif_name, expected_reports) in [
        ("target_self", "self", 0),
        ("target_make_ref", "make_ref", 1),
    ] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "convergence_apply_identity",
        ))
        .expect("parse the real identity fixture");
        let table = fixture_bif_table();
        let module = lower(&repr, &table).expect("lower the real identity fixture");
        let process_bif = table
            .resolve_process_bif_index(&Atom::known("erlang"), &Atom::known(bif_name), 0)
            .expect("the selected process-BIF resolver owns the identity BIF");
        let sites = function_body(&module, target, 0)
            .iter()
            .filter_map(|instruction| match instruction {
                Instruction::Bif0 { dest, .. } if bif_name == "self" => Some(dest),
                Instruction::CallExtOnly { arity: 0, dest } if bif_name == "make_ref" => Some(dest),
                _ => None,
            })
            .filter(|dest| {
                module
                    .atom(dest.module)
                    .is_some_and(|atom| atom.as_str() == "erlang")
                    && module
                        .atom(dest.function)
                        .is_some_and(|atom| atom.as_str() == bif_name)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            sites.len(),
            1,
            "the identity target has one expected BIF instruction"
        );
        assert!(sites[0].bif_ref().is_none());
        assert_eq!(
            sites[0].process_bif_index(),
            Some(process_bif),
            "the identity instruction retains the real process-BIF table slot",
        );
        let mut scheduler =
            Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate the real identity fixture");
        let function = scheduler
            .atom_table()
            .intern(target)
            .expect("intern identity target");
        let pid = scheduler.spawn_activated_module(
            owner,
            EntryPoint {
                function,
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        if expected_reports != 0 {
            scheduler.test_arm_process_region_term_build_retirement_incident();
        }
        assert_eq!(
            Scheduler::test_take_selected_resident_build_retirement_reports(),
            0,
        );
        let direct_result = (0..DRIVE_BUDGET)
            .find_map(|_| match scheduler.run_one() {
                RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                    Some(value)
                }
                RunResult::Exited(exited, reason, _) if exited == pid => {
                    panic!("selected {bif_name}/0 fixture exited abnormally: {reason:?}")
                }
                RunResult::Exception(exited, error) if exited == pid => {
                    panic!("selected {bif_name}/0 fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected {bif_name}/0 fixture")
                }
                _ => None,
            })
            .expect("selected identity retirement-incident fixture did not finish");
        let result = dreamvm_etf::owned_to_etf(direct_result)
            .expect("the identity BIF result projects to ETF");
        if bif_name == "self" {
            assert_eq!(result, erly_etf::Term::Pid(pid.to_erly()));
        } else {
            assert!(matches!(result, erly_etf::Term::Reference(_)));
        }
        assert_eq!(
            Scheduler::test_take_selected_resident_build_retirement_reports(),
            expected_reports,
            "only the building ProcessBIF terminal reports its injected incident",
        );
        assert_eq!(
            Scheduler::test_take_selected_resident_build_retirement_reports(),
            0,
            "the direct ProcessBIF retirement incident is reported exactly once",
        );
    }
}
