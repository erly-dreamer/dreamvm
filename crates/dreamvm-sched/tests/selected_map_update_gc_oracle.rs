//! Real-BEAM selected Flat, promotion, and HAMT map-update oracle.
//!
//! The fixture separates resident Flat replacement, a raw-same exact no-op,
//! loader-ordered missing insertion, 32-to-33 Flat promotion, and a following
//! HAMT point update. Two long compound-key cases inject major-GC system tasks
//! while the opcode is parked or has yielded from semantic service. Together
//! they exercise the production running-root inventory and post-rewrite
//! map-update refresh before either a Flat or Hybrid update may resume.
//!
//! OTP 29 authority:
//!
//! - `erts_gc_update_map_assoc` in `beam_common.c:1960` applies the assoc
//!   updates.
//! - `erts_internal_request_system_task_3` in `erl_process.c:11576` and the
//!   process signal path perform a requested major collection before replying.

#![cfg(feature = "term-heap-kernel-migration")]

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, Instruction, Operand, Register, lower};
use dreamvm_process::{GcRequest, Signal, SpawnOpts, SystemTaskKind};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Term};
use erly_symbols::Atom;

const FIXTURE: &str = "map_ops_test";
const DRIVE_BUDGET: usize = 100_000;
const COMPOUND_MAP_PAIRS: i64 = 4_096;
const FLAT_MAP_PAIRS: i64 = 32;
const REQUESTED_COLLECTIONS: usize = 2;

fn atom(name: &str) -> Term {
    Term::atom(Atom::known(name))
}

fn compound_key() -> Term {
    Term::tuple(vec![
        atom("resident_key"),
        Term::map_from_pairs(
            (0..COMPOUND_MAP_PAIRS)
                .map(|value| (Term::int(value), Term::int(value * 3)))
                .collect(),
        ),
        Term::binary(vec![0x5a; 192]),
    ])
}

fn integer_map(pair_count: i64) -> Term {
    Term::map_from_pairs(
        (0..pair_count)
            .map(|value| (Term::int(value), Term::int(value)))
            .collect(),
    )
}

fn compound_flat_map(key: Term) -> Term {
    Term::map_from_pairs(vec![(key, atom("first"))])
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
        "Beam = \"{}\", \
         {{module,map_ops_test}} = code:load_abs(\"{}\"), \
         {{ok,{{map_ops_test,[{{atoms,Atoms}}]}}}} = beam_lib:chunks(Beam,[atoms]), \
         Index = fun(Name) -> \
             {{Ordinal,Name}} = lists:keyfind(Name,2,Atoms), Ordinal \
         end, \
         Make = fun() -> \
             {{resident_key, \
               maps:from_list([{{I,I*3}} || I <- lists:seq(0,{last})]), \
               binary:copy(<<16#5a>>,192)}} \
         end, \
         Flat = maps:from_list([{{I,I}} || I <- lists:seq(0,{flat_last})]), \
         Results = {{ \
             map_ops_test:flat_update_matrix(), \
             map_ops_test:flat_promote(Flat,Make(),Make()), \
             map_ops_test:flat_gc_replace(#{{Make()=>first}},Make()), \
             map_ops_test:gc_overlay(Make(),Make()) \
         }}, \
         LoaderOrder = [ \
             Index(zz_map_loader_first), \
             Index(bb_map_loader_inserted), \
             Index(aa_map_loader_second), \
             Index(mm_map_loader_third) \
         ], \
         io:format(\"~0p~n\", [{{Results,LoaderOrder}}]), halt().",
        fixture.display(),
        fixture_stem.display(),
        last = COMPOUND_MAP_PAIRS - 1,
        flat_last = FLAT_MAP_PAIRS - 1,
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP map-update GC oracle");
    assert!(
        output.status.success(),
        "OTP map-update GC oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Small(i64),
    Atom(String),
    BeginTuple(usize),
    End,
}

#[derive(Default)]
struct TokenVisitor(Vec<Token>);

impl OwnedTermVisitor for TokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        let token = match event {
            OwnedTermVisitEvent::Small(value) => Token::Small(value),
            OwnedTermVisitEvent::Atom(value) => Token::Atom(value.as_str().to_owned()),
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected selected map-update result family"),
        };
        self.0.push(token);
        Ok(())
    }
}

fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .expect("selected map-update result has one portable shape");
    visitor.0
}

fn function_body<'module>(
    module: &'module DreamModule,
    name: &str,
    arity: u32,
) -> &'module [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function names are valid atoms");
    let start = module
        .resolve_function(&name, arity)
        .unwrap_or_else(|| panic!("fixture must export {name}/{arity}"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

fn map_update_kinds(body: &[Instruction]) -> Vec<&'static str> {
    body.iter()
        .filter_map(|instruction| match instruction {
            Instruction::PutMapAssoc { .. } => Some("assoc"),
            Instruction::PutMapExact { .. } => Some("exact"),
            _ => None,
        })
        .collect()
}

fn configured_scheduler() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse map_ops_test.beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower map-update fixture");
    assert_eq!(
        map_update_kinds(function_body(&module, "flat_update_matrix", 0)),
        ["exact", "exact", "assoc"],
        "fixture must retain separate Flat replace, no-op, and insertion opcodes",
    );
    assert_eq!(
        map_update_kinds(function_body(&module, "flat_promote", 3)),
        ["assoc", "assoc"],
        "fixture must retain promotion and following HAMT point opcodes",
    );
    assert_eq!(
        map_update_kinds(function_body(&module, "flat_gc_replace", 2)),
        ["assoc"],
        "fixture must retain the compound-key Flat point opcode",
    );
    assert_eq!(
        map_update_kinds(function_body(&module, "gc_overlay", 2)),
        ["assoc", "assoc"],
        "fixture must retain both Hybrid overlay point opcodes",
    );
    let has_required_pair = module.instructions.windows(2).any(|instructions| {
        matches!(
            instructions,
            [
                Instruction::PutMapAssoc {
                    src: Operand::Register(Register::X(0)),
                    dst: Register::X(0),
                    live: 1,
                    pairs: first,
                    ..
                },
                Instruction::PutMapAssoc {
                    src: Operand::Register(Register::X(0)),
                    dst: Register::X(0),
                    live: 1,
                    pairs: second,
                    ..
                },
            ] if matches!(first.as_slice(), [(Operand::Register(Register::Y(1)), _)])
                && matches!(second.as_slice(), [(Operand::Register(Register::Y(0)), _)])
        )
    });
    assert!(
        has_required_pair,
        "fixture must retain adjacent X0-result assoc updates with Y keys",
    );
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact selected map-update owner");
    let loader_indices = [
        "zz_map_loader_first",
        "bb_map_loader_inserted",
        "aa_map_loader_second",
        "mm_map_loader_third",
    ]
    .map(|name| {
        scheduler
            .atom_table()
            .by_name(name)
            .unwrap_or_else(|| panic!("activated fixture must intern {name}"))
            .index()
    });
    assert!(
        loader_indices.windows(2).all(|pair| pair[0] < pair[1]),
        "fixture atom-image order must differ from lexical insertion order",
    );
    (scheduler, owner)
}

fn run_to_exit(
    scheduler: &mut Scheduler,
    owner: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: &str,
    args: Vec<Term>,
) -> Vec<Token> {
    let function = scheduler
        .atom_table()
        .intern(function)
        .unwrap_or_else(|_| panic!("intern map-update fixture function {function}"));
    let entry = scheduler.spawn_activated_module(
        Arc::clone(owner),
        EntryPoint { function, args },
        SpawnOpts::default(),
    );
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                return decode(value);
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected map-update fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected map-update fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected map-update fixture")
            }
            _ => {}
        }
    }
    panic!("selected map-update fixture exceeded its scheduler budget")
}

fn stop_requester(scheduler: &mut Scheduler, requester: &dreamvm_term::Pid) {
    assert!(
        scheduler.test_with_resident_ops(|residents| residents.send(requester, atom("stop"))),
        "GC requester must remain alive until the evidence is complete",
    );
    scheduler.wake_for_signal(requester.clone());
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, _) if &pid == requester => return,
            RunResult::Exited(pid, reason, _) if &pid == requester => {
                panic!("GC requester exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if &pid == requester => {
                panic!("GC requester raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while draining the GC requester")
            }
            _ => {}
        }
    }
    panic!("GC requester exceeded its cleanup budget")
}

fn run_with_forced_major_collections(function: &str, args: Vec<Term>) -> Vec<Token> {
    let (mut scheduler, owner) = configured_scheduler();
    let requester_function = scheduler
        .atom_table()
        .intern("gc_requester")
        .expect("intern GC requester fixture function");
    let requester = scheduler.spawn_activated_module(
        Arc::clone(&owner),
        EntryPoint {
            function: requester_function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    assert!(
        matches!(scheduler.run_one(), RunResult::Waiting(pid) if pid == requester),
        "GC requester must park before map-update execution",
    );
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("intern map-update fixture function");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint { function, args },
        SpawnOpts::default(),
    );
    let collections_before = scheduler.vm_registries().gc_accounting.totals().0;
    let mut requested = 0usize;
    let mut result = None;

    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Waiting(pid) | RunResult::Yielded(pid) if pid == entry => {
                let was_waiting = scheduler
                    .test_with_resident(&entry, |process| {
                        process.status == dreamvm_process::ProcessStatus::Waiting
                    })
                    .unwrap_or(false);
                let completed = scheduler
                    .test_with_resident(&requester, |process| process.inbox.message_len())
                    .expect("GC requester remains resident");
                if requested < REQUESTED_COLLECTIONS && completed >= requested {
                    let reply_to = requester.clone();
                    scheduler
                        .test_with_resident_mut_preserving_membership(&entry, |process| {
                            process.push_signal(Signal::SystemTask {
                                request_id: Term::int(10_000 + requested as i64),
                                requester: reply_to,
                                kind: SystemTaskKind::GarbageCollect {
                                    mode: GcRequest::Major,
                                },
                            });
                        })
                        .expect("parked map-update process remains resident");
                    if was_waiting {
                        scheduler.wake_for_signal(entry.clone());
                    }
                    requested += 1;
                }
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                assert_eq!(
                    requested, REQUESTED_COLLECTIONS,
                    "fixture must remain in semantic service long enough for every GC request",
                );
                assert_eq!(
                    scheduler.test_with_resident(&requester, |process| process.inbox.message_len()),
                    Some(REQUESTED_COLLECTIONS),
                    "every requested major collection must publish one completion reply",
                );
                let collections_after = scheduler.vm_registries().gc_accounting.totals().0;
                assert!(
                    collections_after
                        >= collections_before.saturating_add(REQUESTED_COLLECTIONS as u64),
                    "every requested major collection must complete before the result",
                );
                result = Some(decode(value));
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected map-update fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected map-update fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected map-update fixture")
            }
            _ => {}
        }
    }
    let result = result.expect("selected map-update fixture exceeded its scheduler budget");
    stop_requester(&mut scheduler, &requester);
    result
}

fn pair_result(value: &str, size: i64) -> Vec<Token> {
    vec![
        Token::BeginTuple(2),
        Token::Atom(value.to_owned()),
        Token::Small(size),
        Token::End,
    ]
}

#[test]
fn selected_map_update_flat_promotion_and_gc_match_pinned_otp() {
    let Some(otp) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; map-update differential excluded precisely");
        return;
    };
    assert_eq!(
        otp,
        "{{{4,updated,2,3,4},{second,33},{second,1},{second,34}},[11,15,17,18]}\n",
    );

    let (mut scheduler, owner) = configured_scheduler();
    assert_eq!(
        run_to_exit(&mut scheduler, &owner, "flat_update_matrix", vec![]),
        vec![
            Token::BeginTuple(5),
            Token::Small(4),
            Token::Atom("updated".to_owned()),
            Token::Small(2),
            Token::Small(3),
            Token::Small(4),
            Token::End,
        ],
    );
    assert_eq!(
        run_to_exit(
            &mut scheduler,
            &owner,
            "flat_promote",
            vec![integer_map(FLAT_MAP_PAIRS), compound_key(), compound_key(),],
        ),
        pair_result("second", 33),
    );

    let first_key = compound_key();
    assert_eq!(
        run_with_forced_major_collections(
            "flat_gc_replace",
            vec![compound_flat_map(first_key), compound_key()],
        ),
        pair_result("second", 1),
    );
    assert_eq!(
        run_with_forced_major_collections("gc_overlay", vec![compound_key(), compound_key()]),
        pair_result("second", 34),
    );
}
