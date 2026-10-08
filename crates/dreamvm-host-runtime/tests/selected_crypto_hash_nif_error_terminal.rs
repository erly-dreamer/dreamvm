//! Active selected composition for crypto's private streaming-hash errors.

#![cfg(feature = "test-observability")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::BifResolver;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "crypto";
const DRIVE_BUDGET: usize = 100_000;

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("fixture atom"))
}

fn integer(value: i64) -> EtfTerm {
    match value {
        0..=255 => EtfTerm::SmallInteger(value as u8),
        value => EtfTerm::Integer(i32::try_from(value).expect("fixture integer fits ETF")),
    }
}

fn list(elements: Vec<EtfTerm>) -> EtfTerm {
    if elements.is_empty() {
        EtfTerm::Nil
    } else {
        EtfTerm::List {
            elements,
            tail: Box::new(EtfTerm::Nil),
        }
    }
}

fn charlist(value: &str) -> EtfTerm {
    list(value.bytes().map(EtfTerm::SmallInteger).collect::<Vec<_>>())
}

fn raw_private_error(
    function: &str,
    arguments: Vec<EtfTerm>,
    reason_id: &str,
    c_argument: i64,
    c_line: i64,
    message: &str,
) -> EtfTerm {
    let details = EtfTerm::Map(vec![
        (atom("c_file_line_num"), integer(c_line)),
        (atom("c_file_name"), charlist("hash.c")),
        (atom("c_function_arg_num"), integer(c_argument)),
    ]);
    let reason = EtfTerm::Tuple(vec![atom(reason_id), details, charlist(message)]);
    let top = EtfTerm::Tuple(vec![
        atom("crypto"),
        atom(function),
        list(arguments),
        EtfTerm::Nil,
    ]);
    EtfTerm::Tuple(vec![atom("error"), reason, top])
}

fn function_body<'module>(
    module: &'module DreamModule,
    name: &str,
    arity: u32,
) -> &'module [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function atom");
    let start = module
        .resolve_function(&name, arity)
        .unwrap_or_else(|| panic!("fixture must define {name}/{arity}"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

struct Scenario {
    scheduler: Scheduler,
    module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let table = dreamvm::build_bif_table();
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse minimal crypto fixture");
        let module: DreamModule = lower(&repr, &table).expect("lower minimal crypto fixture");

        for (function, arity) in [
            ("hash_init_nif", 1),
            ("hash_update_nif", 2),
            ("hash_final_nif", 1),
            ("hash_final_xof_nif", 2),
        ] {
            let expected = table
                .resolve_nif_intercept(&Atom::known("crypto"), &Atom::known(function), arity)
                .unwrap_or_else(|| panic!("selected table must resolve crypto:{function}/{arity}"));
            assert!(
                function_body(&module, function, arity)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::NifStartBifIntercept {
                            bif,
                            arity: found_arity,
                        } if *bif == expected && *found_arity == arity
                    )),
                "crypto:{function}/{arity} must execute through its local private-NIF marker",
            );
        }

        let mut scheduler =
            Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate minimal crypto fixture");
        Self { scheduler, module }
    }

    fn run(&mut self, function: &str) -> EtfTerm {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern crypto fixture function");
        let pid = self.scheduler.spawn_activated_module(
            Arc::clone(&self.module),
            EntryPoint {
                function,
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );

        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(found, SchedulerExitReason::Normal, value) if found == pid => {
                    let value = dreamvm_etf::owned_to_etf(value)
                        .expect("selected crypto result projects to ETF");
                    assert!(
                        !self.scheduler.test_contains_resident(&pid),
                        "terminal completion retires the fixture and every retained root",
                    );
                    return value;
                }
                RunResult::Exited(found, reason, _) if found == pid => {
                    panic!("selected crypto fixture exited abnormally: {reason:?}")
                }
                RunResult::Exception(found, error) if found == pid => {
                    panic!("selected crypto fixture failed to catch its private error: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected crypto fixture")
                }
                RunResult::Drained => {
                    let _ = self.scheduler.park_for_pending_trap(1);
                }
                _ => {}
            }
        }
        let state = self.scheduler.test_with_resident(&pid, |process| {
            (process.status.clone(), process.inbox.message_len())
        });
        panic!("selected crypto fixture exceeded its scheduler budget: {state:?}")
    }
}

#[test]
fn selected_private_hash_nifs_materialize_all_exact_raw_error_families() {
    let mut scenario = Scenario::new();
    for (function, expected) in [
        (
            "init_bad_digest",
            raw_private_error(
                "hash_init_nif",
                vec![atom("wat_hash")],
                "badarg",
                0,
                175,
                "Bad digest type",
            ),
        ),
        (
            "update_bad_state",
            raw_private_error(
                "hash_update_nif",
                vec![atom("not_a_state"), EtfTerm::Binary(Vec::new())],
                "badarg",
                0,
                219,
                "Bad state",
            ),
        ),
        (
            "final_bad_state",
            raw_private_error(
                "hash_final_nif",
                vec![atom("not_a_state")],
                "badarg",
                0,
                253,
                "Bad state",
            ),
        ),
        (
            "xof_bad_state",
            raw_private_error(
                "hash_final_xof_nif",
                vec![atom("not_a_state"), atom("bad_length")],
                "badarg",
                0,
                571,
                "Bad state",
            ),
        ),
        (
            "xof_bad_length",
            raw_private_error(
                "hash_final_xof_nif",
                vec![atom("hash_state"), atom("bad_length")],
                "badarg",
                1,
                573,
                "Bad len",
            ),
        ),
        (
            "xof_fixed_underlength",
            raw_private_error(
                "hash_final_xof_nif",
                vec![atom("hash_state"), integer(8)],
                "error",
                -1,
                583,
                "Low-level call EVP_DigestFinalXOF failed",
            ),
        ),
        (
            "xof_fixed_overlength",
            raw_private_error(
                "hash_final_xof_nif",
                vec![atom("hash_state"), integer(264)],
                "error",
                -1,
                583,
                "Low-level call EVP_DigestFinalXOF failed",
            ),
        ),
    ] {
        assert_eq!(
            scenario.run(function),
            expected,
            "exact {function}/0 result"
        );
    }
}

#[test]
fn selected_fixed_overlength_error_retries_prepublication_without_replay() {
    let mut scenario = Scenario::new();
    scenario
        .scheduler
        .test_force_next_crypto_hash_nif_error_refusal();

    assert_eq!(
        scenario.run("xof_fixed_overlength"),
        raw_private_error(
            "hash_final_xof_nif",
            vec![atom("hash_state"), integer(264)],
            "error",
            -1,
            583,
            "Low-level call EVP_DigestFinalXOF failed",
        ),
    );
    assert_eq!(
        Scheduler::test_take_crypto_hash_nif_error_attempts(),
        2,
        "one refused prepared terminal and one successful retry use the same retained error",
    );
}
