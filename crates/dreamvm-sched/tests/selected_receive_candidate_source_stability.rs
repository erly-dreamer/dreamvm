#![cfg(feature = "beam")]

//! Real-BEAM selected receive-candidate source-stability oracle.
//!
//! `run/2` receives a compound ID through a direct entry argument, embeds that
//! value in `{garbage_collect, Id, major}`, and executes the selected
//! `erts_internal:request_system_task/3` process BIF. The exact tagged reply
//! must carry the same ID once. OTP 29.0.5 authority is
//! `erts_internal_request_system_task_3` in `erts/emulator/beam/erl_process.c`.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::BifVisibility;
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_ir::{DreamModule, Instruction, Operand, Register, lower};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason, SchedulerSet};
use dreamvm_term::{BifResolver, OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "selected_receive_candidate_source_stability";
const DRIVE_BUDGET: usize = 20_000;

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::known(name))
}

fn request_id() -> EtfTerm {
    EtfTerm::Tuple(vec![
        atom("request_id"),
        EtfTerm::Tuple(vec![atom("alpha"), EtfTerm::SmallInteger(41)]),
    ])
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
        "{{module,{FIXTURE}}} = code:load_abs(\"{}\"), \
         Target = spawn({FIXTURE},target,[]), \
         Id = {{request_id,{{alpha,41}}}}, \
         Result = {FIXTURE}:run(Target,Id), \
         Target ! stop, io:format(\"~0p~n\",[Result]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP dynamic system-task ID oracle");
    assert!(
        output.status.success(),
        "OTP dynamic system-task ID oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Small(i64),
    Atom(String),
    Nil,
    BeginTuple(usize),
    BeginCons,
    BeginMap(usize),
    OtherScalar,
    End,
}

#[derive(Default)]
struct TokenVisitor(Vec<Token>);

impl OwnedTermVisitor for TokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        self.0.push(match event {
            OwnedTermVisitEvent::Small(value) => Token::Small(value),
            OwnedTermVisitEvent::Atom(value) => Token::Atom(value.as_str().to_owned()),
            OwnedTermVisitEvent::Nil => Token::Nil,
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::BeginCons => Token::BeginCons,
            OwnedTermVisitEvent::BeginMap { pair_count } => Token::BeginMap(pair_count),
            OwnedTermVisitEvent::End => Token::End,
            _ => Token::OtherScalar,
        });
        Ok(())
    }
}

fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    assert!(
        value.visit_consuming(&mut visitor).is_ok(),
        "dynamic system-task result must retain one portable tuple shape",
    );
    visitor.0
}

fn function_body<'module>(module: &'module DreamModule, name: &str) -> &'module [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function name is an atom");
    let start = module
        .resolve_function(&name, 2)
        .unwrap_or_else(|| panic!("fixture must export {name}/2"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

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

#[test]
fn selected_receive_removal_ignores_an_overwritten_match_register() {
    let otp = run_pinned_otp();
    assert_eq!(
        otp.as_deref(),
        Some("{ok,{request_id,{alpha,41}}}\n"),
        "pinned OTP must return one exact tagged request ID",
    );

    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse selected dynamic system-task fixture");
    let bifs = fixture_bif_table();
    let request_index = bifs
        .resolve_process_bif_index(
            &Atom::known("erts_internal"),
            &Atom::known("request_system_task"),
            3,
        )
        .expect("selected process-BIF resolver owns request_system_task/3");
    let module: DreamModule = lower(&repr, &bifs).expect("lower dynamic system-task fixture");
    let run = function_body(&module, "run");
    let loop_rec = run
        .iter()
        .position(|instruction| {
            matches!(
                instruction,
                Instruction::LoopRec {
                    dst: Register::X(0),
                    ..
                }
            )
        })
        .expect("run/2 must select the full reply into X0");
    let overwrite = run
        .iter()
        .position(|instruction| {
            matches!(
                instruction,
                Instruction::GetTupleElement {
                    src: Operand::Register(Register::X(0)),
                    index: 1,
                    dst: Register::X(0),
                }
            )
        })
        .expect("run/2 must overwrite X0 with the compound request identifier");
    let removal = run
        .iter()
        .position(|instruction| matches!(instruction, Instruction::RemoveMessage))
        .expect("run/2 must remove the selected reply after matching it");
    assert!(
        loop_rec < overwrite && overwrite < removal,
        "the real fixture must overwrite the match register before remove_message"
    );
    assert_eq!(
        run.iter()
            .filter(|instruction| {
                let dest = match instruction {
                    Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => {
                        dest
                    }
                    _ => return false,
                };
                module
                    .atom(dest.module)
                    .is_some_and(|atom| atom.as_str() == "erts_internal")
                    && module
                        .atom(dest.function)
                        .is_some_and(|atom| atom.as_str() == "request_system_task")
                    && dest.arity == 3
                    && dest.bif_ref().is_none()
                    && dest.process_bif_index() == Some(request_index)
            })
            .count(),
        1,
        "run/2 must execute exactly one selected process-BIF system-task call",
    );

    let mut primary = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    let owner = primary
        .activate_portable_module(Arc::new(module))
        .expect("activate dynamic system-task fixture");
    let mut schedulers =
        SchedulerSet::build_with_home_of(primary, 1, Arc::new(|_| 0)).into_schedulers();
    assert_eq!(schedulers.len(), 1, "the oracle uses the N=1 local lane");
    let mut scheduler = schedulers.remove(0);
    let target_function = scheduler
        .atom_table()
        .intern("target")
        .expect("intern target function");
    let target = scheduler.spawn_activated_module(
        Arc::clone(&owner),
        EntryPoint {
            function: target_function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    assert_eq!(
        scheduler.test_resolve_resident_route(&target),
        Err(dreamvm_process::PidMigrationError::RoutesDisabled),
        "N=1 publishes no shared route for the target",
    );
    for _ in 0..DRIVE_BUDGET {
        if scheduler
            .test_with_resident(&target, |process| process.status == ProcessStatus::Waiting)
            .unwrap_or(false)
        {
            break;
        }
        match scheduler.run_one() {
            RunResult::Exception(pid, error) if pid == target => {
                panic!("system-task target raised while parking: {error:?}")
            }
            RunResult::Exited(pid, reason, _) if pid == target => {
                panic!("system-task target exited while parking: {reason:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while parking system-task target")
            }
            _ => {}
        }
    }
    assert_eq!(
        scheduler.test_with_resident(&target, |process| process.status.clone()),
        Some(ProcessStatus::Waiting),
    );

    let run_function = scheduler
        .atom_table()
        .intern("run")
        .expect("intern dynamic system-task driver");
    let entry = scheduler
        .prepare_selected_direct_entry(
            run_function,
            &[EtfTerm::Pid(target.to_erly()), request_id()],
        )
        .expect("prepare target and compound request ID as direct-entry arguments");
    let requester = scheduler.spawn_activated_module(owner, entry, SpawnOpts::default());
    assert_eq!(
        scheduler.test_resolve_resident_route(&requester),
        Err(dreamvm_process::PidMigrationError::RoutesDisabled),
        "N=1 publishes no shared route for the requester",
    );
    let collections_before = scheduler.vm_registries().gc_accounting.totals().0;
    let mut result = None;
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == requester => {
                result = Some(value);
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == requester => {
                panic!("dynamic system-task requester exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == requester => match error {
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) => {
                    let (class, flags, reason, stacktrace) = exception.into_parts();
                    panic!(
                        "dynamic system-task requester raised: class={class:?} flags={flags:?} reason={:?} stacktrace={:?}",
                        decode(reason),
                        decode(stacktrace),
                    )
                }
                error => panic!("dynamic system-task requester raised: {error:?}"),
            },
            RunResult::Exited(pid, reason, _) if pid == target => {
                panic!("system-task target exited before its reply: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == target => {
                panic!("system-task target raised before its reply: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving dynamic system-task request")
            }
            _ => {}
        }
    }
    let result = result.expect("dynamic system-task requester exceeded its scheduler budget");
    assert_eq!(
        scheduler.vm_registries().gc_accounting.totals().0,
        collections_before + 1,
        "one request must perform exactly one major collection",
    );
    assert_eq!(
        decode(result),
        vec![
            Token::BeginTuple(2),
            Token::Atom("ok".to_owned()),
            Token::BeginTuple(2),
            Token::Atom("request_id".to_owned()),
            Token::BeginTuple(2),
            Token::Atom("alpha".to_owned()),
            Token::Small(41),
            Token::End,
            Token::End,
            Token::End,
        ],
        "DREAM must return the same exact compound ID and no duplicate reply",
    );
    assert_eq!(
        scheduler.test_with_resident(&target, |process| {
            process.has_pending_selected_system_tasks()
        }),
        Some(false),
        "the exact request must retire from the target after one reply",
    );
    assert_eq!(
        scheduler.test_resolve_resident_route(&target),
        Err(dreamvm_process::PidMigrationError::RoutesDisabled),
        "the owner-local request and reply install no shared route",
    );
}
