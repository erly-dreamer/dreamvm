//! Real-BEAM selected Flat, promotion, and HAMT map-update oracle.
//!
//! The fixture separates resident Flat replacement, a raw-same exact no-op,
//! loader-ordered missing insertion, 32-to-33 Flat promotion, and a following
//! HAMT point update. Two long compound-key cases inject major-GC system tasks
//! while the opcode is parked in semantic service. Together
//! they exercise the production running-root inventory and post-rewrite
//! map-update refresh before either a Flat or Hybrid update may resume.
//!
//! OTP 29 authority:
//!
//! - `erts_gc_update_map_assoc` in `beam_common.c:1960` applies the assoc
//!   updates.
//! - `erts_internal_request_system_task_3` in `erl_process.c:11576` and the
//!   process signal path perform a requested major collection before replying.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::BifVisibility;
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_ir::{DreamModule, Instruction, Operand, Register, lower};
use dreamvm_process::{ProcessPriority, SpawnOpts};
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason, SchedulerSet};
use dreamvm_term::{BifResolver, OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "map_ops_test";
const DRIVE_BUDGET: usize = 100_000;
const COMPOUND_MAP_PAIRS: i64 = 4_096;
const FLAT_MAP_PAIRS: i64 = 32;
const REQUESTED_COLLECTIONS: usize = 1;

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::known(name))
}

fn integer(value: i64) -> EtfTerm {
    match value {
        0..=255 => EtfTerm::SmallInteger(value as u8),
        value => EtfTerm::Integer(i32::try_from(value).expect("fixture integer fits INTEGER_EXT")),
    }
}

fn compound_key() -> EtfTerm {
    EtfTerm::Tuple(vec![
        atom("resident_key"),
        EtfTerm::Map(
            (0..COMPOUND_MAP_PAIRS)
                .map(|value| (integer(value), integer(value * 3)))
                .collect(),
        ),
        EtfTerm::Binary(vec![0x5a; 192]),
    ])
}

fn integer_map(pair_count: i64) -> EtfTerm {
    EtfTerm::Map(
        (0..pair_count)
            .map(|value| (integer(value), integer(value)))
            .collect(),
    )
}

fn compound_flat_map(key: EtfTerm) -> EtfTerm {
    EtfTerm::Map(vec![(key, atom("first"))])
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
             map_ops_test:gc_overlay(Make(),Make()), \
             map_ops_test:literal_compound_update(), \
             map_ops_test:tail_map_bif_replay(#{{tail_key=>original}},tail_key), \
             {{map_ops_test:term_control_replay(#{{key=>{{type,41}}}},key), \
               map_ops_test:term_control_replay(#{{}},key), \
               map_ops_test:term_control_replay(#{{Make()=>{{type,47}}}},Make())}}, \
             map_ops_test:flat_gc_replace(#{{<<\"id\">>=>first}},binary:copy(<<\"id\">>,1)), \
             map_ops_test:flat_gc_replace(#{{{{zz_map_loader_first,7}}=>first}}, \
               list_to_tuple([zz_map_loader_first,7])), \
             map_ops_test:flat_promote( \
               maps:from_list([{{<<I:16>>,I}} || I <- lists:seq(0,31)]), \
               {{zz_map_loader_first,7}},list_to_tuple([zz_map_loader_first,7])) \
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
    assert!(
        value.visit_consuming(&mut visitor).is_ok(),
        "selected map-update result has one portable shape",
    );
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

fn configured_scheduler() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse map_ops_test.beam");
    let bif_table = fixture_bif_table();
    let request_system_task_index = bif_table
        .resolve_process_bif_index(
            &Atom::from_utf8(b"erts_internal").expect("erts_internal atom"),
            &Atom::from_utf8(b"request_system_task").expect("request_system_task atom"),
            3,
        )
        .expect("selected process-BIF resolver links request_system_task/3");
    let module: DreamModule = lower(&repr, &bif_table).expect("lower map-update fixture");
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
    assert!(
        function_body(&module, "literal_compound_update", 0)
            .iter()
            .any(|instruction| matches!(
                instruction,
                Instruction::PutMapAssoc { pairs, .. }
                    if matches!(pairs.as_slice(), [(Operand::Literal(_), Operand::Literal(_))])
            )),
        "compound key and value must remain activated literal operands",
    );
    for (function, target) in [("tail_map_put", "put"), ("tail_map_update", "update")] {
        let body = function_body(&module, function, 3);
        assert!(map_update_kinds(body).is_empty());
        assert!(
            body.iter().any(|instruction| {
                let Instruction::CallExtOnly { dest, .. } = instruction else {
                    return false;
                };
                module
                    .atom(dest.module)
                    .is_some_and(|atom| atom.as_str() == "maps")
                    && module
                        .atom(dest.function)
                        .is_some_and(|atom| atom.as_str() == target)
                    && dest.arity == 3
                    && dest.bif_ref().is_some()
            }),
            "the untyped helper must exercise the actual selected tail map BIF"
        );
    }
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
    assert!(
        function_body(&module, "gc_requester", 1)
            .iter()
            .any(|instruction| {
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
                    && dest.process_bif_index() == Some(request_system_task_index)
            }),
        "GC requester must use the selected process-BIF system-task route",
    );
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bif_table).expect("qualified test VM clock");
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
    args: Vec<EtfTerm>,
) -> Vec<Token> {
    let function = scheduler
        .atom_table()
        .intern(function)
        .unwrap_or_else(|_| panic!("intern map-update fixture function {function}"));
    let entry = scheduler
        .prepare_selected_direct_entry(function, &args)
        .expect("prepare selected map-update arguments");
    let entry = scheduler.spawn_activated_module(Arc::clone(owner), entry, SpawnOpts::default());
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

fn run_with_forced_major_collections(function: &str, args: Vec<EtfTerm>) -> Vec<Token> {
    let (scheduler, owner) = configured_scheduler();
    let mut schedulers =
        SchedulerSet::build_with_home_of(scheduler, 2, Arc::new(|_| 0)).into_schedulers();
    let mut scheduler = schedulers.remove(0);
    let _sibling = schedulers.remove(0);
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("intern map-update fixture function");
    let entry_point = scheduler
        .prepare_selected_direct_entry(function, &args)
        .expect("prepare selected map-update GC arguments");
    let entry = scheduler.spawn_activated_module(owner.clone(), entry_point, SpawnOpts::default());
    let collections_before = scheduler.vm_registries().gc_accounting.totals().0;
    let mut requested = 0usize;
    let mut completed = 0usize;
    let mut collected_while_parked = false;
    let mut requesters = Vec::new();
    let mut result = None;

    for _ in 0..DRIVE_BUDGET {
        let collections_before_step = scheduler.vm_registries().gc_accounting.totals().0;
        let outcome = scheduler.run_one();
        if requested != 0
            && !collected_while_parked
            && scheduler.vm_registries().gc_accounting.totals().0 > collections_before_step
        {
            assert_eq!(
                scheduler.test_with_resident(&entry, |process| {
                    process.status == dreamvm_process::ProcessStatus::Waiting
                        && process.synchronous_port_call
                }),
                Some(true),
                "the requested collection completes while the target remains service-parked",
            );
            collected_while_parked = true;
        }
        match outcome {
            RunResult::Waiting(ref pid) if pid == &entry && requested == 0 => {
                assert_eq!(
                    scheduler.test_with_resident(&entry, |process| {
                        process.status == dreamvm_process::ProcessStatus::Waiting
                            && process.synchronous_port_call
                    }),
                    Some(true),
                    "inject collection only at the map operation's service park",
                );
                let requester_function = scheduler
                    .atom_table()
                    .intern("gc_requester")
                    .expect("intern GC requester fixture function");
                for _ in 0..REQUESTED_COLLECTIONS {
                    let requester_entry = scheduler
                        .prepare_selected_direct_entry(
                            requester_function.clone(),
                            &[EtfTerm::Pid(entry.to_erly())],
                        )
                        .expect("prepare selected GC requester arguments");
                    let requester = scheduler.spawn_activated_module(
                        owner.clone(),
                        requester_entry,
                        SpawnOpts {
                            priority: Some(ProcessPriority::High),
                            ..SpawnOpts::default()
                        },
                    );
                    requesters.push(requester);
                    requested += 1;
                }
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value)
                if requesters.iter().any(|requester| requester == &pid) =>
            {
                // Collection and reply publication precede this receive, but
                // the requester may run after further target service returns.
                assert_eq!(decode(value), [Token::Atom("ok".to_owned())]);
                assert!(
                    scheduler.vm_registries().gc_accounting.totals().0
                        >= collections_before.saturating_add(1),
                    "the requester's true reply follows the requested collection",
                );
                completed += 1;
            }
            RunResult::Exited(pid, reason, _)
                if requesters.iter().any(|requester| requester == &pid) =>
            {
                panic!("selected GC requester exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error)
                if requesters.iter().any(|requester| requester == &pid) =>
            {
                panic!("selected GC requester raised: {error:?}")
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                assert_eq!(
                    requested, REQUESTED_COLLECTIONS,
                    "fixture must remain in semantic service long enough for every GC request",
                );
                assert_eq!(
                    completed, REQUESTED_COLLECTIONS,
                    "every requested major collection must publish one completion reply",
                );
                let collections_after = scheduler.vm_registries().gc_accounting.totals().0;
                assert!(
                    collections_after
                        >= collections_before.saturating_add(REQUESTED_COLLECTIONS as u64),
                    "every requested major collection must complete before the result",
                );
                assert!(
                    collected_while_parked,
                    "collection must interrupt parked map service before its result",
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
    result.expect("selected map-update fixture exceeded its scheduler budget")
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
fn selected_adjacent_same_register_overlay_updates_settle_in_order() {
    let (mut scheduler, owner) = configured_scheduler();
    assert_eq!(
        run_to_exit(
            &mut scheduler,
            &owner,
            "gc_overlay",
            vec![compound_key(), compound_key()],
        ),
        pair_result("second", 34),
    );
}

#[test]
fn selected_map_update_flat_promotion_and_gc_match_pinned_otp() {
    let Some(otp) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; map-update differential excluded precisely");
        return;
    };
    assert_eq!(
        otp,
        "{{{4,updated,2,3,4},{second,33},{second,1},{second,34},{literal_value,31,47},{first,second,original,true},{{{updated,41},1,true},{{inserted,none},1,true},{{updated,47},1,true}},{second,1},{second,1},{second,33}},[11,15,16,17]}\n",
    );

    let (mut scheduler, owner) = configured_scheduler();
    for (map, key, tag, value) in [
        (
            EtfTerm::Map(vec![(
                atom("key"),
                EtfTerm::Tuple(vec![atom("type"), integer(41)]),
            )]),
            atom("key"),
            "updated",
            Token::Small(41),
        ),
        (
            EtfTerm::Map(vec![]),
            atom("key"),
            "inserted",
            Token::Atom("none".to_owned()),
        ),
        (
            EtfTerm::Map(vec![(
                compound_key(),
                EtfTerm::Tuple(vec![atom("type"), integer(47)]),
            )]),
            compound_key(),
            "updated",
            Token::Small(47),
        ),
    ] {
        assert_eq!(
            run_to_exit(
                &mut scheduler,
                &owner,
                "term_control_replay",
                vec![map, key]
            ),
            vec![
                Token::BeginTuple(3),
                Token::BeginTuple(2),
                Token::Atom(tag.to_owned()),
                value,
                Token::End,
                Token::Small(1),
                Token::Atom("true".to_owned()),
                Token::End,
            ],
            "combined map lookup, tuple dispatch and update must preserve the input alias",
        );
    }
    assert_eq!(
        run_to_exit(
            &mut scheduler,
            &owner,
            "tail_map_bif_replay",
            vec![
                EtfTerm::Map(vec![(atom("tail_key"), atom("original"))]),
                atom("tail_key"),
            ]
        ),
        vec![
            Token::BeginTuple(4),
            Token::Atom("first".to_owned()),
            Token::Atom("second".to_owned()),
            Token::Atom("original".to_owned()),
            Token::Atom("true".to_owned()),
            Token::End
        ],
        "tail map calls must return before subsequent lookups and preserve aliases",
    );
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
    assert_eq!(
        run_to_exit(&mut scheduler, &owner, "literal_compound_update", vec![]),
        vec![
            Token::BeginTuple(3),
            Token::Atom("literal_value".to_owned()),
            Token::Small(31),
            Token::Small(47),
            Token::End,
        ],
    );
    // Separately admitted equal keys must replace instead of adding a pair.
    // The binary-key promotion also retains those original keys across the
    // Flat-to-HAMT boundary before the equal tuple key is updated again.
    for key in [
        EtfTerm::Binary(b"id".to_vec()),
        EtfTerm::Tuple(vec![atom("zz_map_loader_first"), integer(7)]),
    ] {
        assert_eq!(
            run_to_exit(
                &mut scheduler,
                &owner,
                "flat_gc_replace",
                vec![compound_flat_map(key.clone()), key]
            ),
            pair_result("second", 1),
        );
    }
    let tuple_key = EtfTerm::Tuple(vec![atom("zz_map_loader_first"), integer(7)]);
    let binary_map = EtfTerm::Map(
        (0_u16..32)
            .map(|key| {
                (
                    EtfTerm::Binary(key.to_be_bytes().to_vec()),
                    integer(i64::from(key)),
                )
            })
            .collect(),
    );
    assert_eq!(
        run_to_exit(
            &mut scheduler,
            &owner,
            "flat_promote",
            vec![binary_map, tuple_key.clone(), tuple_key]
        ),
        pair_result("second", 33)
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
