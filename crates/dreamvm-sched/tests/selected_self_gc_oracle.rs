#![cfg(feature = "beam")]

//! Real-BEAM selected process-local garbage-collection settlement oracle.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::BifVisibility;
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{BifResolver, OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid};
use erly_symbols::Atom;

const FIXTURE: &str = "selected_self_gc_settlement";
const DRIVE_BUDGET: usize = 1_000;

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
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|&(module, function, arity)| {
            let module = Atom::from_utf8(module.as_bytes()).expect("canonical module atom");
            let function = Atom::from_utf8(function.as_bytes()).expect("canonical function atom");
            table.resolve_bif(&module, &function, arity).is_none()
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

fn function_body<'module>(module: &'module DreamModule, name: &str) -> &'module [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function name is a valid atom");
    let start = module
        .resolve_function(&name, 0)
        .unwrap_or_else(|| panic!("fixture must define {name}/0"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

fn is_self_gc_call(
    module: &DreamModule,
    instruction: &Instruction,
    tail: bool,
    process_bif_index: u32,
) -> bool {
    let dest = match (instruction, tail) {
        (Instruction::CallExtOnly { arity: 1, dest }, true)
        | (Instruction::CallExt { arity: 1, dest }, false) => dest,
        _ => return false,
    };
    module
        .atom(dest.module)
        .is_some_and(|atom| atom.as_str() == "erts_internal")
        && module
            .atom(dest.function)
            .is_some_and(|atom| atom.as_str() == "garbage_collect")
        && dest.arity == 1
        && dest.bif_ref().is_none()
        && dest.process_bif_index() == Some(process_bif_index)
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Atom(String),
    Small(i64),
    Nil,
    BeginTuple(usize),
    BeginCons,
    End,
}

#[derive(Default)]
struct TokenVisitor(Vec<Token>);

impl OwnedTermVisitor for TokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        self.0.push(match event {
            OwnedTermVisitEvent::Atom(value) => Token::Atom(value.as_str().to_owned()),
            OwnedTermVisitEvent::Small(value) => Token::Small(value),
            OwnedTermVisitEvent::Nil => Token::Nil,
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::BeginCons => Token::BeginCons,
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected selected self-GC result family"),
        });
        Ok(())
    }
}

fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    assert!(
        value.visit_consuming(&mut visitor).is_ok(),
        "selected self-GC result has the expected portable shape",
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
            .expect("parse selected_self_gc_settlement.beam");
        let table = fixture_bif_table();
        let process_bif_index = table
            .resolve_process_bif_index(
                &Atom::from_utf8(b"erts_internal").expect("erts_internal atom"),
                &Atom::from_utf8(b"garbage_collect").expect("garbage_collect atom"),
                1,
            )
            .expect("selected process-BIF resolver links erts_internal:garbage_collect/1");
        let module: DreamModule = lower(&repr, &table).expect("lower selected self-GC fixture");
        assert_eq!(
            function_body(&module, "run")
                .iter()
                .filter(|instruction| {
                    is_self_gc_call(&module, instruction, false, process_bif_index)
                })
                .count(),
            1,
            "run/0 must retain one non-tail erts_internal:garbage_collect/1 call",
        );
        assert_eq!(
            function_body(&module, "tail_gc")
                .iter()
                .filter(|instruction| {
                    is_self_gc_call(&module, instruction, true, process_bif_index)
                })
                .count(),
            1,
            "tail_gc/0 must retain one tail erts_internal:garbage_collect/1 call",
        );
        let mut scheduler =
            Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact selected self-GC owner");
        Self { scheduler, owner }
    }

    fn spawn(&mut self, function: &str) -> Pid {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern selected self-GC fixture function");
        self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            EntryPoint {
                function,
                args: Vec::new(),
            },
            SpawnOpts::default(),
        )
    }
}

fn park_unproductive(scheduler: &mut Scheduler, result: &RunResult) {
    if matches!(
        result,
        RunResult::ResidentActionWait(_) | RunResult::ProfileDeliveryWait | RunResult::Drained
    ) {
        scheduler.park_for_io_public(10);
    }
}

fn drive_invalid_to_exit(scenario: &mut Scenario, function: &str) {
    let collections_before = scenario.scheduler.vm_registries().gc_accounting.totals().0;
    let entry = scenario.spawn(function);
    for _ in 0..DRIVE_BUDGET {
        let result = scenario.scheduler.run_one();
        match result {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                assert_eq!(decode(value), vec![Token::Atom("badarg".to_owned())]);
                assert_eq!(
                    scenario.scheduler.vm_registries().gc_accounting.totals().0,
                    collections_before,
                    "a rejected self-GC mode must not arm a collection",
                );
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("invalid selected self-GC entry exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("invalid selected self-GC entry raised outside its catcher: {error:?}")
            }
            RunResult::Yielded(pid) if pid == entry => {
                // Completed-return detachment of the caught badarg retains its
                // source before yielding. It must not arm or perform self-GC.
                assert!(
                    scenario
                        .scheduler
                        .test_with_resident(&entry, |process| {
                            process.flags.gc_request.is_none()
                        })
                        .expect("yielded entry remains resident"),
                    "a rejected self-GC mode must not arm a collection",
                );
                assert_eq!(
                    scenario.scheduler.vm_registries().gc_accounting.totals().0,
                    collections_before,
                    "a rejected self-GC mode must not collect at a yield boundary",
                );
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while closing invalid selected self-GC entry")
            }
            RunResult::ProcessCapacityWait(_) => {
                panic!("invalid selected self-GC entry exhausted process capacity")
            }
            _ => park_unproductive(&mut scenario.scheduler, &result),
        }
    }
    panic!("invalid selected self-GC entry {entry:?} exceeded its drive budget")
}

fn drive_entry_result(scenario: &mut Scenario, entry: &Pid) -> RunResult {
    for _ in 0..DRIVE_BUDGET {
        let result = scenario.scheduler.run_one();
        let belongs_to_entry = match &result {
            RunResult::Exited(pid, _, _)
            | RunResult::Exception(pid, _)
            | RunResult::Waiting(pid)
            | RunResult::Yielded(pid) => pid == entry,
            _ => false,
        };
        if belongs_to_entry {
            return result;
        }
        match &result {
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected self-GC entry")
            }
            RunResult::ProcessCapacityWait(_) => {
                panic!("selected self-GC entry exhausted process capacity")
            }
            _ => park_unproductive(&mut scenario.scheduler, &result),
        }
    }
    panic!("selected self-GC entry {entry:?} exceeded its drive budget")
}

fn drive_valid_to_exit(scenario: &mut Scenario, entry: &Pid) -> OwnedTerm {
    let collections_after_gc = scenario.scheduler.vm_registries().gc_accounting.totals().0;
    for _ in 0..DRIVE_BUDGET {
        let result = scenario.scheduler.run_one();
        match result {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                assert_eq!(
                    scenario.scheduler.vm_registries().gc_accounting.totals().0,
                    collections_after_gc,
                    "continuation completion must not replay the completed collection",
                );
                return value;
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                panic!("selected self-GC continuation exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if &pid == entry => {
                panic!("selected self-GC continuation raised: {error:?}")
            }
            RunResult::Yielded(pid) if &pid == entry => {
                // Completed-return detachment retains its exact source before
                // yielding; publication resumes without replaying self-GC.
                assert!(
                    scenario
                        .scheduler
                        .test_with_resident(entry, |process| { process.flags.gc_request.is_none() })
                        .expect("yielded continuation remains resident"),
                    "the completed self-GC continuation must not arm another collection",
                );
                assert_eq!(
                    scenario.scheduler.vm_registries().gc_accounting.totals().0,
                    collections_after_gc,
                    "continuation publication must not replay the completed collection",
                );
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while closing selected self-GC entry")
            }
            RunResult::ProcessCapacityWait(_) => {
                panic!("selected self-GC continuation exhausted process capacity")
            }
            _ => park_unproductive(&mut scenario.scheduler, &result),
        }
    }
    panic!("selected self-GC entry {entry:?} exceeded its close budget")
}

#[test]
fn selected_self_gc_rejects_bad_modes_and_collects_before_continuations() {
    let mut scenario = Scenario::new();

    for function in ["invalid_atom", "invalid_nonatom"] {
        drive_invalid_to_exit(&mut scenario, function);
    }

    let major_entry = scenario.spawn("run");
    let collections_before = scenario.scheduler.vm_registries().gc_accounting.totals().0;

    let major_result = drive_entry_result(&mut scenario, &major_entry);
    assert!(
        matches!(&major_result, RunResult::Yielded(pid) if pid == &major_entry),
        "non-tail major self-GC must end its physical scheduler slot, got {major_result:?}",
    );
    let after_major = scenario.scheduler.vm_registries().gc_accounting.totals().0;
    assert_eq!(after_major, collections_before + 1);

    let value = drive_valid_to_exit(&mut scenario, &major_entry);
    assert_eq!(
        decode(value),
        vec![
            Token::BeginTuple(2),
            Token::BeginTuple(3),
            Token::Atom("badarg".to_owned()),
            Token::Atom("badarg".to_owned()),
            Token::BeginCons,
            Token::Small(11),
            Token::BeginCons,
            Token::Small(13),
            Token::Nil,
            Token::End,
            Token::End,
            Token::End,
            Token::Atom("true".to_owned()),
            Token::End,
        ],
        "the marker's badarg atoms and live list survive the major collection",
    );

    let minor_entry = scenario.spawn("tail_gc");
    let minor_result = drive_entry_result(&mut scenario, &minor_entry);
    let after_minor = scenario.scheduler.vm_registries().gc_accounting.totals().0;
    assert!(
        matches!(&minor_result, RunResult::Yielded(pid) if pid == &minor_entry),
        "tail minor self-GC must defer its tail return across collection, got {minor_result:?}",
    );
    assert_eq!(after_minor, after_major + 1);

    let value = drive_valid_to_exit(&mut scenario, &minor_entry);
    assert_eq!(
        decode(value),
        vec![Token::Atom("true".to_owned())],
        "the tail return publishes true only after minor collection",
    );
}
