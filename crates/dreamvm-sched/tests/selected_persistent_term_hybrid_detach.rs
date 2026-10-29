#![cfg(feature = "beam")]

//! Real-BEAM selected persistent-term Hybrid detach and GC oracle.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::BifVisibility;
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::{ProcessPriority, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason, SchedulerSet};
use dreamvm_term::{BifResolver, OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid};
use erly_symbols::Atom;

const FIXTURE: &str = "selected_persistent_term_hybrid_detach";
const DRIVE_BUDGET: usize = 10_000;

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

fn function_body<'module>(
    module: &'module DreamModule,
    name: &str,
    arity: u32,
) -> &'module [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function name is a valid atom");
    let start = module
        .resolve_function(&name, arity)
        .unwrap_or_else(|| panic!("fixture must define {name}/{arity}"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

fn is_persistent_call(
    module: &DreamModule,
    instruction: &Instruction,
    function: &str,
    arity: u32,
) -> bool {
    let dest = match instruction {
        Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => dest,
        _ => return false,
    };
    module
        .atom(dest.module)
        .is_some_and(|atom| atom.as_str() == "persistent_term")
        && module
            .atom(dest.function)
            .is_some_and(|atom| atom.as_str() == function)
        && dest.arity == arity
}

fn is_process_bif_call(
    module: &DreamModule,
    instruction: &Instruction,
    expected_module: &str,
    expected_function: &str,
    arity: u32,
    process_bif_index: u32,
) -> bool {
    let dest = match instruction {
        Instruction::CallExt {
            arity: instruction_arity,
            dest,
        }
        | Instruction::CallExtOnly {
            arity: instruction_arity,
            dest,
        } if *instruction_arity == arity => dest,
        _ => return false,
    };
    module
        .atom(dest.module)
        .is_some_and(|atom| atom.as_str() == expected_module)
        && module
            .atom(dest.function)
            .is_some_and(|atom| atom.as_str() == expected_function)
        && dest.arity == arity
        && dest.bif_ref().is_none()
        && dest.process_bif_index() == Some(process_bif_index)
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
        self.0.push(match event {
            OwnedTermVisitEvent::Atom(value) => Token::Atom(value.as_str().to_owned()),
            OwnedTermVisitEvent::Small(value) => Token::Small(value),
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected persistent-term oracle result family"),
        });
        Ok(())
    }
}

fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    assert!(
        value.visit_consuming(&mut visitor).is_ok(),
        "selected persistent-term result has the expected portable shape",
    );
    visitor.0
}

struct Scenario {
    scheduler: Scheduler,
    _sibling: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse selected persistent-term fixture");
        let table = fixture_bif_table();
        let self_gc_index = table
            .resolve_process_bif_index(
                &Atom::from_utf8(b"erts_internal").expect("erts_internal atom"),
                &Atom::from_utf8(b"garbage_collect").expect("garbage_collect atom"),
                1,
            )
            .expect("selected process-BIF resolver links erts_internal:garbage_collect/1");
        let request_system_task_index = table
            .resolve_process_bif_index(
                &Atom::from_utf8(b"erts_internal").expect("erts_internal atom"),
                &Atom::from_utf8(b"request_system_task").expect("request_system_task atom"),
                3,
            )
            .expect("selected process-BIF resolver links erts_internal:request_system_task/3");
        let module: DreamModule = lower(&repr, &table).expect("lower persistent-term fixture");
        assert!(
            function_body(&module, "apply2", 2)
                .iter()
                .any(|instruction| {
                    matches!(instruction, Instruction::CallExtOnly { arity: 2, dest }
                    if module.atom(dest.module).is_some_and(|atom| atom.as_str() == "erlang")
                        && module.atom(dest.function).is_some_and(|atom| atom.as_str() == "apply"))
                }),
            "apply2/2 must retain the external-fun apply intercept",
        );
        assert!(
            function_body(&module, "apply3", 3).iter().any(|instruction| {
                matches!(instruction, Instruction::ApplyLast { arity: 3, .. })
                    || matches!(instruction, Instruction::CallExtOnly { arity: 3, dest }
                        if module.atom(dest.module).is_some_and(|atom| atom.as_str() == "erlang")
                            && module.atom(dest.function).is_some_and(|atom| atom.as_str() == "apply"))
            }),
            "apply3/3 must retain dynamic MFA dispatch",
        );
        let body = function_body(&module, "run", 0);
        let assoc = body
            .iter()
            .position(|instruction| matches!(instruction, Instruction::PutMapAssoc { .. }))
            .expect("run/0 must create one resident Hybrid overlay");
        let self_gc = body
            .iter()
            .position(|instruction| {
                is_process_bif_call(
                    &module,
                    instruction,
                    "erts_internal",
                    "garbage_collect",
                    1,
                    self_gc_index,
                )
            })
            .expect("run/0 must call selected erts_internal:garbage_collect/1");
        let put = body
            .iter()
            .position(|instruction| is_persistent_call(&module, instruction, "put", 2))
            .expect("run/0 must call persistent_term:put/2");
        assert!(
            assoc < self_gc && self_gc < put,
            "the Hybrid map and exact self-GC marker must precede persistent-term egress",
        );
        assert!(
            !body[self_gc + 1..put].iter().any(|instruction| matches!(
                instruction,
                Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
            )),
            "no external call may blur the self-GC marker and persistent-term boundary",
        );
        assert!(
            body[self_gc + 1..put].iter().all(|instruction| matches!(
                instruction,
                Instruction::Move { .. } | Instruction::Line { .. }
            )),
            "only register moves and line metadata may separate the self-GC marker from put/2",
        );
        for (function, arity) in [
            ("put_new", 2),
            ("get", 0),
            ("info", 0),
            ("get", 1),
            ("get", 2),
            ("erase", 1),
        ] {
            assert!(
                body.iter().any(|instruction| is_persistent_call(
                    &module,
                    instruction,
                    function,
                    arity
                )),
                "run/0 must retain persistent_term:{function}/{arity}"
            );
        }
        assert_eq!(
            function_body(&module, "gc_requester", 0)
                .iter()
                .filter(|instruction| {
                    is_process_bif_call(
                        &module,
                        instruction,
                        "erts_internal",
                        "request_system_task",
                        3,
                        request_system_task_index,
                    )
                })
                .count(),
            1,
            "gc_requester/0 must use the selected process-BIF system-task route",
        );
        let mut primary =
            Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
        // A dynamic `apply(erlang, apply, [Fun, Args])` enters the real
        // `erlang` wrapper, whose ingress and error frames are authoritative,
        // so a VM that runs it must have that module loaded as every booted
        // VM does.
        let erlang_repr =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
                .expect("parse pinned erlang wrapper");
        let erlang_module: DreamModule = lower(
            &erlang_repr,
            primary.arc_environment().bifs.bif_table.as_ref(),
        )
        .expect("lower pinned erlang wrapper");
        primary
            .activate_portable_module(Arc::new(erlang_module))
            .expect("activate pinned erlang wrapper");
        let owner = primary
            .activate_portable_module(Arc::new(module))
            .expect("activate selected persistent-term fixture");
        let mut schedulers =
            SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 0)).into_schedulers();
        let scheduler = schedulers.remove(0);
        let sibling = schedulers
            .pop()
            .expect("two-scheduler assembly retains one routed sibling");
        Self {
            scheduler,
            _sibling: sibling,
            owner,
        }
    }

    fn spawn_with_opts(&mut self, function: &str, opts: SpawnOpts) -> Pid {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern persistent-term fixture function");
        self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            EntryPoint {
                function,
                args: Vec::new(),
            },
            opts,
        )
    }

    fn table_is_empty(&self) -> bool {
        self.scheduler
            .persistent_term_table()
            .snapshot_version()
            .is_empty()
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
        "{{module,{FIXTURE}}} = code:load_abs(\"{}\"), io:format(\"~0p~n\", [{FIXTURE}:run()]), halt().",
        fixture_stem.display()
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP persistent-term oracle");
    assert!(
        output.status.success(),
        "OTP persistent-term oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn selected_persistent_term_detaches_one_hybrid_cohort_across_major_gc() {
    let mut scenario = Scenario::new();
    assert!(scenario.table_is_empty());

    let empty_entry = scenario.spawn_with_opts("empty_snapshot", SpawnOpts::default());
    let mut empty_snapshot = None;
    for _ in 0..DRIVE_BUDGET {
        match scenario.scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == empty_entry => {
                empty_snapshot = Some(value);
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == empty_entry => {
                panic!("empty persistent-term get/0 probe exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == empty_entry => {
                panic!("empty persistent-term get/0 probe raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while checking empty persistent-term get/0")
            }
            _ => {}
        }
    }
    assert_eq!(
        decode(empty_snapshot.expect("empty persistent-term get/0 probe exceeded its budget")),
        vec![Token::Small(0)],
    );
    assert!(scenario.table_is_empty());

    let entry = scenario.spawn_with_opts(
        "run",
        SpawnOpts {
            min_heap_size: Some(100_000),
            ..SpawnOpts::default()
        },
    );
    let target_name = scenario
        .scheduler
        .atom_table()
        .intern("selected_persistent_term_gc_target")
        .expect("intern persistent-term GC target name");
    scenario
        .scheduler
        .register_name(target_name, entry.clone())
        .expect("register the exact persistent-term GC target");
    let mut marker = None;
    for _ in 0..DRIVE_BUDGET {
        let collections_before = scenario.scheduler.vm_registries().gc_accounting.totals().0;
        let result = scenario.scheduler.run_one();
        let collections_after = scenario.scheduler.vm_registries().gc_accounting.totals().0;
        assert!(
            scenario.table_is_empty(),
            "the table cannot publish before the persistent-term boundary",
        );
        match &result {
            RunResult::Exited(pid, reason, _) if pid == &entry => {
                panic!("persistent-term fixture exited before detach: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == &entry => {
                panic!("persistent-term fixture raised before detach: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated before persistent-term detach")
            }
            _ => {}
        }
        if matches!(&result, RunResult::Yielded(pid) if pid == &entry)
            && collections_after == collections_before + 1
        {
            marker = Some(result);
            break;
        }
        assert_eq!(
            collections_after, collections_before,
            "no collection may precede the explicit post-Hybrid self-GC marker",
        );
    }
    let marker = marker.expect("fixture did not reach its exact post-Hybrid self-GC marker");
    assert!(
        matches!(marker, RunResult::Yielded(ref pid) if pid == &entry),
        "the post-Hybrid self-GC marker must yield, got {marker:?}",
    );

    let mut first = None;
    for _ in 0..DRIVE_BUDGET {
        let collections_before = scenario.scheduler.vm_registries().gc_accounting.totals().0;
        let result = scenario.scheduler.run_one();
        let collections_after = scenario.scheduler.vm_registries().gc_accounting.totals().0;
        assert!(
            scenario.table_is_empty(),
            "the table cannot publish before the complete cohort detach finishes",
        );
        let belongs_to_entry = matches!(
            &result,
            RunResult::Exited(pid, _, _)
                | RunResult::Exception(pid, _)
                | RunResult::Waiting(pid)
                | RunResult::Yielded(pid)
                if pid == &entry
        );
        if !belongs_to_entry {
            match &result {
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated before persistent-term detach")
                }
                _ => continue,
            }
        }
        assert!(
            matches!(&result, RunResult::Yielded(pid) if pid == &entry),
            "the next entry result after the self-GC marker must install the detach session, got {result:?}",
        );
        assert_eq!(
            collections_after, collections_before,
            "installing the persistent-term detach session must not perform another collection",
        );
        first = Some(result);
        break;
    }
    let first = first.expect("fixture did not install its persistent-term detach session");
    assert!(
        matches!(first, RunResult::Yielded(ref pid) if pid == &entry),
        "installing the persistent-term detach session must yield, got {first:?}",
    );
    assert!(
        scenario.table_is_empty(),
        "the table cannot publish before the complete cohort detach finishes",
    );

    let requester = scenario.spawn_with_opts(
        "gc_requester",
        SpawnOpts {
            priority: Some(ProcessPriority::High),
            ..SpawnOpts::default()
        },
    );
    let mut requested_collections = 0u64;
    let mut requester_exited = false;
    for _ in 0..DRIVE_BUDGET {
        let collections_before = scenario.scheduler.vm_registries().gc_accounting.totals().0;
        let result = scenario.scheduler.run_one();
        let collections_after = scenario.scheduler.vm_registries().gc_accounting.totals().0;
        let collection_delta = collections_after - collections_before;
        assert!(
            collection_delta <= 1,
            "one scheduler pass cannot perform multiple collections while serving one requested major GC",
        );
        requested_collections += collection_delta;
        assert!(
            scenario.table_is_empty(),
            "the table cannot publish before the GC requester receives the exact target's success reply",
        );
        if requested_collections > 1 {
            panic!("serving one requested major GC performed multiple collections");
        }
        match &result {
            RunResult::Exited(pid, SchedulerExitReason::Normal, _) if pid == &requester => {
                requester_exited = true;
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == &requester => {
                panic!("persistent-term GC requester exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == &requester => {
                panic!("persistent-term GC requester raised: {error:?}")
            }
            RunResult::Exited(pid, reason, _) if pid == &entry => {
                panic!("persistent-term process exited before forced GC: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == &entry => {
                panic!("persistent-term process raised before forced GC: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while forcing persistent-term GC")
            }
            _ => {}
        }
    }
    assert!(
        requester_exited,
        "persistent-term forced GC exceeded its drive budget",
    );
    assert_eq!(
        requested_collections, 1,
        "the requester's exact-target success reply must follow one requested major collection",
    );
    assert!(
        scenario.table_is_empty(),
        "major collection must not publish a partially detached table entry",
    );

    let mut value = None;
    for _ in 0..DRIVE_BUDGET {
        match scenario.scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, _) if pid == requester => {
                requester_exited = true;
            }
            RunResult::Exited(pid, reason, _) if pid == requester => {
                panic!("persistent-term GC requester exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == requester => {
                panic!("persistent-term GC requester raised: {error:?}")
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, result_value) if pid == entry => {
                value = Some(result_value);
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("persistent-term fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => match error {
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) => {
                    let (class, flags, reason, stacktrace) = exception.into_parts();
                    panic!(
                        "persistent-term fixture raised {class:?} {flags:?}: reason={:?}, stacktrace={:?}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(stacktrace),
                    )
                }
                error => panic!("persistent-term fixture raised: {error:?}"),
            },
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving persistent-term fixture")
            }
            _ => {}
        }
    }
    let value = value.expect("persistent-term fixture exceeded its drive budget");
    assert_eq!(
        decode(value),
        vec![
            Token::BeginTuple(4),
            Token::Atom("hybrid".to_owned()),
            Token::Small(34),
            Token::Atom("true".to_owned()),
            Token::Atom("missing".to_owned()),
            Token::End,
        ],
    );
    assert!(
        scenario.table_is_empty(),
        "get and erase must complete against the exact detached Hybrid key",
    );
    if !requester_exited {
        for _ in 0..DRIVE_BUDGET {
            match scenario.scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, _) if pid == requester => {
                    requester_exited = true;
                    break;
                }
                RunResult::Exited(pid, reason, _) if pid == requester => {
                    panic!("persistent-term GC requester exited abnormally: {reason:?}")
                }
                RunResult::Exception(pid, error) if pid == requester => {
                    panic!("persistent-term GC requester raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while draining persistent-term GC requester")
                }
                _ => {}
            }
        }
    }
    assert!(requester_exited, "persistent-term GC requester must retire");

    if let Some(otp) = run_pinned_otp() {
        assert_eq!(otp, "{hybrid,34,true,missing}\n");
    }
}
