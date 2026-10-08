//! Real-BEAM selected `erlang:yield/0` settlement and scheduling oracle.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::BifVisibility;
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{BifResolver, OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid};
use erly_symbols::Atom;

const FIXTURE: &str = "selected_yield_settlement";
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
    assert!(
        table.lookup("erlang", "yield", 0).is_none(),
        "selected erlang:yield/0 must not retain a stateless dispatch row",
    );
    table.extend_process_bif_resolver();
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

fn function_body<'module>(module: &'module DreamModule, name: &str) -> &'module [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function name is an atom");
    let start = module
        .resolve_function(&name, 0)
        .unwrap_or_else(|| panic!("fixture must define {name}/0"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

fn is_yield_call(
    module: &DreamModule,
    instruction: &Instruction,
    tail: bool,
    process_bif_index: u32,
) -> bool {
    let dest = match (instruction, tail) {
        (Instruction::CallExtOnly { arity: 0, dest }, true)
        | (Instruction::CallExt { arity: 0, dest }, false) => dest,
        _ => return false,
    };
    module
        .atom(dest.module)
        .is_some_and(|atom| atom.as_str() == "erlang")
        && module
            .atom(dest.function)
            .is_some_and(|atom| atom.as_str() == "yield")
        && dest.arity == 0
        && dest.bif_ref().is_none()
        && dest.process_bif_index() == Some(process_bif_index)
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Atom(String),
    BeginTuple(usize),
    End,
}

#[derive(Default)]
struct TokenVisitor(Vec<Token>);

impl OwnedTermVisitor for TokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        self.0.push(match event {
            OwnedTermVisitEvent::Atom(value) => Token::Atom(value.as_str().to_owned()),
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected selected yield result family"),
        });
        Ok(())
    }
}

fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    assert!(
        value.visit_consuming(&mut visitor).is_ok(),
        "selected yield result has the expected portable shape",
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
            .expect("parse selected_yield_settlement.beam");
        let table = fixture_bif_table();
        let process_bif_index = table
            .resolve_process_bif_index(&Atom::known("erlang"), &Atom::known("yield"), 0)
            .expect("selected process-BIF resolver links erlang:yield/0");
        let module: DreamModule = lower(&repr, &table).expect("lower selected yield fixture");
        assert_eq!(
            function_body(&module, "non_tail")
                .iter()
                .filter(|instruction| {
                    is_yield_call(&module, instruction, false, process_bif_index)
                })
                .count(),
            1,
            "non_tail/0 retains one direct ProcessBIF CallExt",
        );
        assert_eq!(
            function_body(&module, "tail")
                .iter()
                .filter(|instruction| {
                    is_yield_call(&module, instruction, true, process_bif_index)
                })
                .count(),
            1,
            "tail/0 retains one direct ProcessBIF CallExtOnly",
        );

        let mut scheduler =
            Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact selected yield owner");
        Self { scheduler, owner }
    }

    fn spawn(&mut self, function: &str, args: Vec<OwnedTerm>) -> Pid {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern selected yield fixture function");
        self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            EntryPoint { function, args },
            SpawnOpts::default(),
        )
    }

    fn next_for(&mut self, selected: &[&Pid]) -> RunResult {
        for _ in 0..DRIVE_BUDGET {
            let result = self.scheduler.run_one();
            let belongs = match &result {
                RunResult::Exited(pid, _, _)
                | RunResult::Exception(pid, _)
                | RunResult::Waiting(pid)
                | RunResult::Yielded(pid) => selected.contains(&pid),
                _ => false,
            };
            if belongs {
                return result;
            }
            match &result {
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected yield fixture")
                }
                RunResult::ProcessCapacityWait(_) => {
                    panic!("selected yield fixture exhausted process capacity")
                }
                RunResult::ResidentActionWait(_)
                | RunResult::ProfileDeliveryWait
                | RunResult::TraceLifecycleWait
                | RunResult::Drained => {
                    self.scheduler.park_for_io_public(10);
                }
                _ => {}
            }
        }
        panic!("selected yield fixture exceeded its drive budget")
    }

    fn drive_to_exit(&mut self, pid: &Pid) -> (OwnedTerm, usize) {
        let mut yielded = 0;
        for _ in 0..DRIVE_BUDGET {
            match self.next_for(&[pid]) {
                RunResult::Exited(exit_pid, SchedulerExitReason::Normal, value)
                    if &exit_pid == pid =>
                {
                    return (value, yielded);
                }
                RunResult::Yielded(_) => yielded += 1,
                RunResult::Waiting(_) => {}
                result => panic!("selected yield fixture did not exit normally: {result:?}"),
            }
        }
        panic!("selected yield fixture exceeded its exit drive budget")
    }

    fn run_to_exit(&mut self, function: &str, args: Vec<OwnedTerm>) -> (OwnedTerm, usize) {
        let pid = self.spawn(function, args);
        self.drive_to_exit(&pid)
    }
}

// A source/build yield is a dispatch of the same original process. It
// cannot permit another fixture process to cross the asserted order boundary.
fn ordered_exit(scheduler: &mut Scheduler, expected: &Pid) -> RunResult {
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Yielded(pid) | RunResult::Waiting(pid) if &pid == expected => {}
            RunResult::Exited(pid, reason, value) if &pid == expected => {
                return RunResult::Exited(pid, reason, value);
            }
            RunResult::Drained
            | RunResult::ResidentActionWait(_)
            | RunResult::ProfileDeliveryWait
            | RunResult::TraceLifecycleWait => {
                scheduler.park_for_io_public(10);
            }
            result => panic!("original dispatch order requires {expected:?}: {result:?}"),
        }
    }
    panic!("original ordered process exceeded its existing drive budget")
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
         io:format(\"~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n\", \
         [{FIXTURE}:non_tail(), {FIXTURE}:tail(), {FIXTURE}:peer(), \
          {FIXTURE}:dynamic_non_tail(erlang,yield), \
          {FIXTURE}:dynamic_tail(erlang,yield), \
          {FIXTURE}:async_cancel_no_info()]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["+S", "1:1", "-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP yield oracle");
    assert!(
        output.status.success(),
        "OTP yield oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn selected_async_cancel_without_info_preserves_the_return_and_cancels_once() {
    let mut scenario = Scenario::new();
    let (result, _) = scenario.run_to_exit("async_cancel_no_info", Vec::new());
    assert_eq!(decode(result), vec![Token::Atom("ok".to_owned())]);
    let otp = run_pinned_otp().expect("the pinned OTP timer oracle is available");
    assert_eq!(otp.lines().last(), Some("ok"));
}

#[test]
fn selected_yield_returns_true_and_reschedules_before_both_continuations() {
    let mut scenario = Scenario::new();
    let yielder = scenario.spawn("non_tail", Vec::new());
    let peer = scenario.spawn("peer", Vec::new());

    let first = scenario.next_for(&[&yielder, &peer]);
    assert!(
        matches!(&first, RunResult::Yielded(pid) if pid == &yielder),
        "the first scheduled process must surrender at yield/0: {first:?}",
    );
    assert_eq!(
        scenario.scheduler.test_with_resident(&yielder, |process| {
            (process.reductions, process.status.clone())
        }),
        Some((2, ProcessStatus::Runnable)),
        "the call instruction and one selected yield callback each charge once before the caller returns to the runnable queue",
    );

    // Explicit yield puts the caller behind its runnable peer. A peer's
    // result construction may itself yield, so terminal completion does not
    // establish the order of their first subsequent dispatches.
    let second = scenario.next_for(&[&yielder, &peer]);
    assert!(
        matches!(&second, RunResult::Yielded(pid) | RunResult::Waiting(pid)
            | RunResult::Exited(pid, _, _) if pid == &peer),
        "the same-priority peer must dispatch before the yielder resumes: {second:?}",
    );
    let mut peer_value = None;
    let mut third_value = None;
    let (third_value, replay_callbacks) = Scheduler::test_observe_direct_yields(&yielder, || {
        let mut next = Some(second);
        for _ in 0..DRIVE_BUDGET {
            let result = next
                .take()
                .unwrap_or_else(|| scenario.next_for(&[&yielder, &peer]));
            match result {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == peer => {
                    peer_value = Some(value);
                }
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == yielder => {
                    third_value = Some(value);
                }
                RunResult::Yielded(_) | RunResult::Waiting(_) => {}
                result => panic!("selected yield fixture did not exit normally: {result:?}"),
            }
            if peer_value.is_some() && third_value.is_some() {
                break;
            }
        }
        assert_eq!(
            decode(peer_value.expect("the peer exits within its existing drive budget")),
            vec![Token::Atom("peer_ran".to_owned())]
        );
        third_value.expect("the yielder exits within its existing drive budget")
    });
    assert_eq!(replay_callbacks, 0, "the non-tail callback must not replay");
    assert_eq!(
        decode(third_value),
        vec![
            Token::BeginTuple(2),
            Token::Atom("after_yield".to_owned()),
            Token::Atom("true".to_owned()),
            Token::End,
        ],
    );

    let mut tail_scenario = Scenario::new();
    let tail = tail_scenario.spawn("tail", Vec::new());
    let first = tail_scenario.next_for(&[&tail]);
    assert!(
        matches!(&first, RunResult::Yielded(pid) if pid == &tail),
        "the tail call must surrender before tail-returning: {first:?}",
    );
    assert_eq!(
        tail_scenario
            .scheduler
            .test_with_resident(&tail, |process| {
                (process.reductions, process.status.clone())
            }),
        Some((2, ProcessStatus::Runnable)),
        "the tail call instruction and one callback each charge once before the caller returns to the runnable queue",
    );
    let (second, replay_callbacks) = Scheduler::test_observe_direct_yields(&tail, || {
        ordered_exit(&mut tail_scenario.scheduler, &tail)
    });
    assert_eq!(replay_callbacks, 0, "the tail callback must not replay");
    let RunResult::Exited(exit_pid, SchedulerExitReason::Normal, value) = second else {
        panic!("the deferred tail return must exit directly without replay: {second:?}")
    };
    assert_eq!(exit_pid, tail);
    assert_eq!(decode(value), vec![Token::Atom("true".to_owned())]);

    let dynamic_args = || {
        vec![
            OwnedTerm::portable_atom(Atom::known("erlang")),
            OwnedTerm::portable_atom(Atom::known("yield")),
        ]
    };
    assert_eq!(
        {
            let pid = tail_scenario.spawn("dynamic_non_tail", dynamic_args());
            let ((value, _), yields) =
                Scheduler::test_observe_direct_yields(&pid, || tail_scenario.drive_to_exit(&pid));
            assert_eq!(yields, 1, "dynamic non-tail yield runs exactly once");
            decode(value)
        },
        vec![
            Token::BeginTuple(2),
            Token::Atom("dynamic_after".to_owned()),
            Token::Atom("true".to_owned()),
            Token::End,
        ],
        "dynamic Apply reaches the direct ProcessBIF resolver after the stateless row is deleted",
    );
    assert_eq!(
        {
            let pid = tail_scenario.spawn("dynamic_tail", dynamic_args());
            let ((value, _), yields) =
                Scheduler::test_observe_direct_yields(&pid, || tail_scenario.drive_to_exit(&pid));
            assert_eq!(yields, 1, "dynamic tail yield runs exactly once");
            decode(value)
        },
        vec![Token::Atom("true".to_owned())],
        "dynamic ApplyLast reaches the direct ProcessBIF resolver after the stateless row is deleted",
    );
    let Some(otp) = run_pinned_otp() else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    let mut lines = otp.lines();
    assert_eq!(lines.next(), Some("{after_yield,true}"));
    assert_eq!(lines.next(), Some("true"));
    assert_eq!(lines.next(), Some("peer_ran"));
    assert_eq!(lines.next(), Some("{dynamic_after,true}"));
    assert_eq!(lines.next(), Some("true"));
    assert_eq!(lines.next(), Some("ok"));
    assert_eq!(lines.next(), None);
}

#[test]
fn selected_process_flag_priority_controls_the_next_requeue() {
    let table = fixture_bif_table();
    let process_flag = table
        .resolve_process_bif_index(&Atom::known("erlang"), &Atom::known("process_flag"), 2)
        .expect("selected process_flag/2 resolves to its process slot");
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "process_flag_selected",
    ))
    .expect("parse selected process_flag fixture");
    let module = lower(&repr, &table).expect("lower selected priority fixture");
    assert!(
        function_body(&module, "priority_consumer")
            .iter()
            .any(|instruction| {
                let Instruction::CallExt { arity: 2, dest } = instruction else {
                    return false;
                };
                module
                    .atom(dest.module)
                    .is_some_and(|atom| atom.as_str() == "erlang")
                    && module
                        .atom(dest.function)
                        .is_some_and(|atom| atom.as_str() == "process_flag")
                    && dest.process_bif_index() == Some(process_flag)
            }),
        "the real BEAM caller retains its selected process_flag/2 external call",
    );

    let mut scheduler =
        Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate selected priority fixture");
    let raise = scheduler.spawn_activated_module(
        Arc::clone(&owner),
        EntryPoint {
            function: scheduler
                .atom_table()
                .intern("priority_consumer")
                .expect("intern raise entry"),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let peer = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function: scheduler
                .atom_table()
                .intern("priority_peer")
                .expect("intern peer entry"),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );

    let mut yielded = false;
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Yielded(pid) if pid == raise => {
                yielded = true;
                break;
            }
            RunResult::Exited(pid, reason, value) if pid == raise => {
                panic!("the priority caller exited before its explicit yield: {reason:?} {value:?}")
            }
            RunResult::Exception(pid, error) if pid == raise => {
                panic!("the priority caller raised before its explicit yield: {error:?}")
            }
            _ => continue,
        }
    }
    assert!(yielded, "the priority caller reaches its explicit yield");
    assert_eq!(
        scheduler.test_with_resident(&raise, |process| process.flags.priority),
        Some(dreamvm_process::ProcessPriority::High),
        "the real process_flag call commits high priority before requeue",
    );
    let second = ordered_exit(&mut scheduler, &raise);
    let RunResult::Exited(second_pid, SchedulerExitReason::Normal, second_value) = second else {
        panic!("the high-priority caller must run again before its normal peer: {second:?}")
    };
    assert_eq!(second_pid, raise);
    assert_eq!(decode(second_value), vec![Token::Atom("raised".to_owned())]);
    let third = ordered_exit(&mut scheduler, &peer);
    let RunResult::Exited(third_pid, SchedulerExitReason::Normal, third_value) = third else {
        panic!("the normal peer must run after the high-priority caller exits: {third:?}")
    };
    assert_eq!(third_pid, peer);
    assert_eq!(decode(third_value), vec![Token::Atom("peer".to_owned())]);
}
