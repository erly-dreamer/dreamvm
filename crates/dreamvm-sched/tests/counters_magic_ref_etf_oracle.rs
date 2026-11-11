//! Real-BEAM differential for the complete ETF BIF family and counters
//! MagicRef identity.
//!
//! The committed fixture exercises every `term_to_binary/1,2` and
//! `binary_to_term/1,2` call shape against the pinned OTP. The selected
//! composition additionally proves that the resident continuation yields,
//! permits same-home progress, and preserves one live counters allocation
//! across physical scheduler owners.

#[path = "support/atom_key_maps.rs"]
mod atom_key_maps;

use std::process::Command;
use std::sync::Arc;

use std::collections::HashMap;

use std::sync::Mutex;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;

use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};

use dreamvm_code_server::ActivatedExecutionModule;

use dreamvm_bif_traits::BifVisibility;
use dreamvm_ir::{DreamModule, Instruction, lower};

use dreamvm_process::ProcessStatus;
use dreamvm_process::SpawnOpts;

use dreamvm_sched::Scheduler;

use dreamvm_sched::{RunResult, SchedulerExitReason, SchedulerSet};

use dreamvm_term::{BifResolver, Pid as DreamPid, VmIdentityDomain};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "counters_magic_ref_etf";

const DRIVE_BUDGET: usize = 500_000;

/// Large enough that the codec outlasts a scheduler slot at OTP's own rates:
/// `binary_to_term` spends 128 work units a reduction, so a slot (4,000
/// reductions) decodes about 100,000 list cells before it yields. The
/// continuation is billed for the term it walks, not the memory it builds.
const LARGE_TERM_COUNT: usize = 262_144;

const CALLER_HOME: usize = 0;

const TARGET_HOME: usize = 1;

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("fixture atom"))
}

fn unexpected_fixture_bif<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(ExceptionSpec::Badarg)
        .expect("the fixture-only selected terminal installs")
}

fn fixture_bif_table() -> BifTable {
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();

    {
        for (function, arity) in [
            ("term_to_binary", 1),
            ("term_to_binary", 2),
            ("binary_to_term", 1),
            ("binary_to_term", 2),
        ] {
            let module = Atom::known("erlang");
            let function_atom = Atom::from_utf8(function.as_bytes()).unwrap();
            assert!(
                table.resolve_bif(&module, &function_atom, arity).is_some(),
                "the selected lexical BIF table must own erlang:{function}/{arity}",
            );
            assert!(
                table
                    .resolve_process_bif_index(&module, &function_atom, arity)
                    .is_none(),
                "erlang:{function}/{arity} must not enter the process-BIF registry",
            );
        }

        // Scheduler construction also lowers embedded support modules. Every
        // canonical row absent from both production registries fails closed;
        // the four ETF rows above always resolve to their production owners.
        let missing = dreamvm_bif_erlang::CANONICAL_BIFS
            .iter()
            .copied()
            .filter(|&(module, function, arity)| {
                let module = Atom::from_utf8(module.as_bytes()).unwrap();
                let function = Atom::from_utf8(function.as_bytes()).unwrap();
                table.resolve_bif(&module, &function, arity).is_none()
                    && table
                        .resolve_process_bif_index(&module, &function, arity)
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
    }
    table
}

fn lower_fixture(bifs: &BifTable) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse counters MagicRef ETF fixture");
    lower(&repr, bifs).expect("lower counters MagicRef ETF fixture")
}

fn function_instructions<'a>(module: &'a DreamModule, name: &str, arity: u32) -> &'a [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function atom");
    let start = module
        .resolve_function(&name, arity)
        .unwrap_or_else(|| panic!("fixture defines {name}/{arity}"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

fn assert_external_call_shape(
    module: &DreamModule,
    wrapper: &str,
    target: &str,
    arity: u32,
    tail: bool,
) {
    let sites = function_instructions(module, wrapper, arity)
        .iter()
        .filter_map(|instruction| match instruction {
            Instruction::CallExt { dest, .. } if !tail => Some(dest),
            Instruction::CallExtOnly { dest, .. } if tail => Some(dest),
            _ => None,
        })
        .filter(|dest| {
            module
                .atom(dest.module)
                .is_some_and(|atom| atom.as_str() == "erlang")
                && module
                    .atom(dest.function)
                    .is_some_and(|atom| atom.as_str() == target)
                && dest.arity == arity
                && dest.bif_ref().is_some()
                && dest.process_bif_index().is_none()
        })
        .count();
    assert_eq!(
        sites,
        1,
        "{wrapper}/{arity} has one resolved {} erlang:{target}/{arity} site",
        if tail { "CallExtOnly" } else { "CallExt" },
    );
}

fn assert_all_call_shapes(module: &DreamModule) {
    for (wrapper, target, arity, tail) in [
        ("encode1_call", "term_to_binary", 1, false),
        ("encode1_tail", "term_to_binary", 1, true),
        ("encode2_call", "term_to_binary", 2, false),
        ("encode2_tail", "term_to_binary", 2, true),
        ("decode1_call", "binary_to_term", 1, false),
        ("decode1_tail", "binary_to_term", 1, true),
        ("decode2_call", "binary_to_term", 2, false),
        ("decode2_tail", "binary_to_term", 2, true),
    ] {
        assert_external_call_shape(module, wrapper, target, arity, tail);
    }
}

fn run_pinned_otp(function: &str) -> Option<EtfTerm> {
    run_pinned_otp_call(&format!("{function}()"))
}

fn run_pinned_otp_call(call: &str) -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().ok()?;
    let erl = otp.root().join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), Result={FIXTURE}:{call}, ok=file:write_file(\"/dev/stdout\",term_to_binary(Result)), halt().",
        fixture.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP ETF oracle");
    assert!(
        output.status.success(),
        "OTP ETF oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout).expect("pinned OTP ETF oracle emits one term"),
    )
}

struct Scenario {
    scheduler: Scheduler,
    module: Arc<ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let bifs = fixture_bif_table();
        let module = lower_fixture(&bifs);
        let mut scheduler =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate selected ETF fixture");
        Self { scheduler, module }
    }

    fn spawn(&mut self, function: &str, args: &[EtfTerm]) -> DreamPid {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern selected ETF fixture function");
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(function, args)
            .expect("prepare selected ETF fixture arguments");
        self.scheduler
            .spawn_activated_module(Arc::clone(&self.module), entry, SpawnOpts::default())
    }

    fn drive_until_exit(&mut self, pid: &DreamPid) -> EtfTerm {
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(exited, reason, value) if &exited == pid => {
                    assert!(matches!(reason, SchedulerExitReason::Normal));
                    return dreamvm_etf::owned_to_etf(value)
                        .expect("selected ETF result projects to ETF");
                }
                RunResult::Exception(
                    exited,
                    dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
                ) if &exited == pid => {
                    let (class, _, reason, stack) = exception.into_parts();
                    panic!(
                        "selected ETF fixture raised {class:?}: reason={:?} stack={:?}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(stack),
                    )
                }
                RunResult::Exception(exited, error) if &exited == pid => {
                    panic!("selected ETF fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected ETF fixture")
                }
                _ => {}
            }
        }
        panic!("selected ETF fixture exceeded its scheduler budget")
    }
}

fn run_dream(function: &str) -> EtfTerm {
    let mut scenario = Scenario::new();
    let pid = scenario.spawn(function, &[]);
    scenario.drive_until_exit(&pid)
}

fn run_expired_dream(backend: &str) -> EtfTerm {
    let mut scenario = Scenario::new();
    let options = EtfTerm::List {
        elements: vec![atom(backend)],
        tail: Box::new(EtfTerm::Nil),
    };
    let encoder = scenario.spawn("encode_and_release", &[options]);
    let encoded = scenario.drive_until_exit(&encoder);
    let decoder = scenario.spawn("decode_expired", &[encoded]);
    scenario.drive_until_exit(&decoder)
}

#[test]
fn complete_etf_family_call_shapes_resolve_to_production_bifs() {
    let bifs = fixture_bif_table();
    let module = lower_fixture(&bifs);
    assert_all_call_shapes(&module);
}

#[test]
fn complete_etf_family_matches_pinned_otp() {
    let dream = run_dream("run");
    let EtfTerm::Tuple(rows) = &dream else {
        panic!("ETF fixture result is not a tuple: {dream:?}");
    };
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[0],
        EtfTerm::Tuple(vec![atom("true"), EtfTerm::SmallInteger(42)])
    );
    assert_eq!(rows[1], rows[0]);
    assert_eq!(rows[2], EtfTerm::Tuple(vec![atom("true"), atom("true")]));
    let Some(otp) = run_pinned_otp("run") else {
        eprintln!("pinned OTP unavailable; complete ETF differential excluded precisely");
        return;
    };
    assert_eq!(dream, otp);
}

#[test]
fn borrowed_safe_builtin_export_without_code_index_matches_pinned_otp() {
    let mut scenario = Scenario::new();
    for name in ["erlang", "abs"] {
        scenario.scheduler.atom_table().intern(name).unwrap();
    }
    let bytes = erly_etf::encode_with_prefix(&EtfTerm::Export(erly_etf::Export {
        module: Atom::known("erlang"),
        function: Atom::known("abs"),
        arity: 1,
    }));
    let wire = bytes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let Some(otp) = run_pinned_otp_call(&format!("decode2_call(<<{wire}>>, [safe])")) else {
        eprintln!("pinned OTP unavailable; bare builtin export differential excluded precisely");
        return;
    };
    let options = EtfTerm::List {
        elements: vec![atom("safe")],
        tail: Box::new(EtfTerm::Nil),
    };
    let pid = scenario.spawn("decode2_call", &[EtfTerm::Binary(bytes), options]);
    assert_eq!(scenario.drive_until_exit(&pid), otp);
}

#[test]
fn raw_scalar_wire_normalization_matches_pinned_otp() {
    let mut inputs = vec![
        vec![131, 110, 3, 1, 0, 0, 0],                       // Negative zero.
        vec![131, 110, 10, 0, 3, 0, 0, 0, 0, 0, 0, 0, 1, 0], // 2^64 + 3.
    ];
    for len in [1u32, 64, 65] {
        let mut bytes = vec![131, 77];
        bytes.extend_from_slice(&len.to_be_bytes());
        bytes.push(1);
        bytes.resize(bytes.len() + len as usize, 255);
        inputs.push(bytes);
    }
    let mut scenario = Scenario::new();
    for bytes in inputs {
        let wire = bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let Some(otp) = run_pinned_otp_call(&format!("decode1_call(<<{wire}>>)")) else {
            eprintln!("pinned OTP unavailable; raw scalar differential excluded precisely");
            return;
        };
        let pid = scenario.spawn("decode1_call", &[EtfTerm::Binary(bytes)]);
        let dream = scenario.drive_until_exit(&pid);
        assert_eq!(dream, otp, "wire input <<{wire}>>");
    }
}

#[test]
fn borrowed_flat_and_hamt_map_decoding_matches_pinned_otp() {
    let mut scenario = Scenario::new();
    let mut inputs = Vec::new();
    for count in [0, 1, 32, 33, 128] {
        let pairs = (0..count)
            .rev()
            .map(|key| {
                (
                    EtfTerm::Integer(key),
                    EtfTerm::Tuple(vec![EtfTerm::Integer(key * 2)]),
                )
            })
            .collect();
        inputs.push(EtfTerm::Map(pairs));
    }
    // A map key must be sealed before the containing map hashes it. A wide
    // tuple key also exercises hashing beyond the bounded scalar shortcut.
    let nested = EtfTerm::Map(
        (0..33)
            .map(|key| (EtfTerm::Integer(key), EtfTerm::Integer(key)))
            .collect(),
    );
    let wide = EtfTerm::Tuple((0..100).map(EtfTerm::Integer).collect());
    let mut pairs = vec![
        (nested, EtfTerm::Integer(777)),
        (wide, EtfTerm::Integer(888)),
    ];
    pairs.extend((0..33).map(|key| (EtfTerm::Integer(key), EtfTerm::Integer(key))));
    inputs.push(EtfTerm::Map(pairs));
    for input in inputs {
        let bytes = erly_etf::encode_with_prefix(&input);
        let wire = bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",");
        // ETF map pair order is representation-dependent. Compare the
        // decoded values through each VM's deterministic encoder instead.
        let Some(otp) = run_pinned_otp_call(&format!(
            "encode2_tail({FIXTURE}:decode1_call(<<{wire}>>), [deterministic])"
        )) else {
            eprintln!("pinned OTP unavailable; borrowed map differential excluded precisely");
            return;
        };
        let pid = scenario.spawn("decode1_call", &[EtfTerm::Binary(bytes)]);
        let decoded = scenario.drive_until_exit(&pid);
        let options = EtfTerm::List {
            elements: vec![atom("deterministic")],
            tail: Box::new(EtfTerm::Nil),
        };
        let encoder = scenario.spawn("encode2_tail", &[decoded, options]);
        let dream = scenario.drive_until_exit(&encoder);
        assert_eq!(dream, otp, "decoded map input {input:?}");
    }
}

#[test]
fn borrowed_identity_wire_forms_match_receiving_vm_classification_on_pinned_otp() {
    let mut scenario = Scenario::new();
    for node in ["nonode@nohost", "cursor_remote@host"] {
        for tag in [103, 88, 102, 89, 120, 101, 114, 90] {
            let mut bytes = vec![131, tag];
            if tag == 114 || tag == 90 {
                bytes.extend_from_slice(&[0, if tag == 90 { 5 } else { 3 }]);
            }
            bytes.extend_from_slice(&[119, node.len() as u8]);
            bytes.extend_from_slice(node.as_bytes());
            match tag {
                103 | 88 => {
                    bytes.extend_from_slice(&19_u32.to_be_bytes());
                    bytes.extend_from_slice(&2_u32.to_be_bytes());
                    if tag == 103 {
                        bytes.push(0);
                    } else {
                        bytes.extend_from_slice(&0_u32.to_be_bytes());
                    }
                }
                102 | 89 | 120 => {
                    if tag == 120 {
                        bytes.extend_from_slice(&31_u64.to_be_bytes());
                    } else {
                        bytes.extend_from_slice(&31_u32.to_be_bytes());
                    }
                    if tag == 102 {
                        bytes.push(0);
                    } else {
                        bytes.extend_from_slice(&0_u32.to_be_bytes());
                    }
                }
                101 => {
                    bytes.extend_from_slice(&0x1234_u32.to_be_bytes());
                    bytes.push(0);
                }
                114 | 90 => {
                    if tag == 114 {
                        bytes.push(0);
                    } else {
                        bytes.extend_from_slice(&0_u32.to_be_bytes());
                    }
                    let ids = [1_u32, 2, 3, 0, 0];
                    for id in &ids[..if tag == 90 { 5 } else { 3 }] {
                        bytes.extend_from_slice(&id.to_be_bytes());
                    }
                }
                _ => unreachable!(),
            }
            let wire = bytes
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let Some(otp) = run_pinned_otp_call(&format!("decode1_call(<<{wire}>>)")) else {
                eprintln!("pinned OTP unavailable; identity wire differential excluded precisely");
                return;
            };
            let pid = scenario.spawn("decode1_call", &[EtfTerm::Binary(bytes)]);
            assert_eq!(
                scenario.drive_until_exit(&pid),
                otp,
                "identity wire tag={tag}, node={node}"
            );
        }
    }
}

#[test]
fn borrowed_local_fun_wire_preserves_captures_and_ignores_faulty_size_on_pinned_otp() {
    let mut scenario = Scenario::new();
    for environment in [0, 1, 65, 255] {
        let value = EtfTerm::new_fun(erly_etf::NewFun {
            size: 0,
            arity: 2,
            uniq: [3; 16],
            index: 7,
            module: Atom::known("cursor_fun_fixture"),
            old_index: -5,
            old_uniq: -7,
            pid: erly_symbols::Pid::new(Atom::known("creator@remote"), 19, 2, 7),
            free_vars: (0..environment)
                .map(|value| EtfTerm::Tuple(vec![EtfTerm::SmallInteger(value)]))
                .collect(),
        });
        let mut bytes = erly_etf::encode_with_prefix(&value);
        bytes[2..6].copy_from_slice(&u32::MAX.to_be_bytes());
        let wire = bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let Some(otp) = run_pinned_otp_call(&format!(
            "encode2_tail({FIXTURE}:decode1_call(<<{wire}>>), [deterministic])"
        )) else {
            eprintln!("pinned OTP unavailable; local fun differential excluded precisely");
            return;
        };
        let pid = scenario.spawn("decode1_call", &[EtfTerm::Binary(bytes)]);
        let decoded = scenario.drive_until_exit(&pid);
        let options = EtfTerm::List {
            elements: vec![atom("deterministic")],
            tail: Box::new(EtfTerm::Nil),
        };
        let encoder = scenario.spawn("encode2_tail", &[decoded, options]);
        assert_eq!(
            scenario.drive_until_exit(&encoder),
            otp,
            "local fun captures={environment}"
        );
    }
}

#[test]
fn borrowed_native_record_wire_preserves_definition_order_on_pinned_otp() {
    let mut scenario = Scenario::new();
    for fields in [0, 1, 3, 65] {
        let mut names: Vec<_> = (0..fields)
            .map(|index| Atom::from_utf8(format!("native_wire_field_{index}").as_bytes()).unwrap())
            .collect();
        if fields > 1 {
            names.rotate_left(1);
        }
        let record = EtfTerm::native_record(erly_etf::NativeRecord {
            module: Atom::known("fixture"),
            name: Atom::known("native_wire"),
            is_exported: true,
            fields: names
                .into_iter()
                .enumerate()
                .map(|(index, name)| (name, EtfTerm::Integer(index as i32)))
                .collect(),
        });
        let bytes = erly_etf::encode_with_prefix(&record);
        let wire = bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let Some(otp) = run_pinned_otp_call(&format!(
            "encode2_tail({FIXTURE}:decode1_call(<<{wire}>>), [deterministic])"
        )) else {
            eprintln!("pinned OTP unavailable; native record differential excluded precisely");
            return;
        };
        let pid = scenario.spawn("decode1_call", &[EtfTerm::Binary(bytes)]);
        let decoded = scenario.drive_until_exit(&pid);
        let options = EtfTerm::List {
            elements: vec![atom("deterministic")],
            tail: Box::new(EtfTerm::Nil),
        };
        let encoder = scenario.spawn("encode2_tail", &[decoded, options]);
        assert_eq!(
            scenario.drive_until_exit(&encoder),
            otp,
            "native record fields={fields}"
        );
    }
}

#[test]
fn expired_magic_refs_fall_back_to_ordinary_references() {
    for (backend, otp_function) in [
        ("atomics", "expired_atomics"),
        ("write_concurrency", "expired_write_concurrency"),
    ] {
        let dream = run_expired_dream(backend);
        assert_eq!(dream, atom("badarg"));
        let Some(otp) = run_pinned_otp(otp_function) else {
            eprintln!("pinned OTP unavailable; expired MagicRef differential excluded precisely");
            continue;
        };
        assert_eq!(dream, otp, "expired {backend} reference matches pinned OTP");
    }
}

#[test]
fn etf_options_match_pinned_otp_exactly() {
    let dream = run_dream("options");
    let Some(otp) = run_pinned_otp("options") else {
        eprintln!("pinned OTP unavailable; ETF options differential excluded precisely");
        return;
    };
    assert_eq!(dream, otp, "options/0 must match pinned OTP exactly");
}

// MAP_EXT specifies alternating keys/values and forbids duplicate keys, but
// does not require a key order (OTP erts/doc/guides/erl_ext_dist.md). The
// generic ETF tree retains pair order, while the VM orders atoms by registry
// rank. Normalize only this fixture's error_info maps, retaining structural
// equality for every exception class, reason, frame, arity, key and value.
fn ordered_error_info(mut result: EtfTerm) -> EtfTerm {
    let EtfTerm::Tuple(errors) = &mut result else {
        panic!("normalized errors must be a tuple");
    };
    for error in errors {
        let EtfTerm::Tuple(fields) = error else {
            panic!("normalized error must be a tuple");
        };
        let [_, _, EtfTerm::Tuple(frame)] = fields.as_mut_slice() else {
            panic!("normalized error must contain class, reason and frame");
        };
        let [_, _, _, EtfTerm::Map(info)] = frame.as_mut_slice() else {
            panic!("normalized frame must contain module, function, arity and error_info");
        };
        atom_key_maps::order_atom_key_pairs(info);
    }
    result
}

#[test]
fn error_info_order_preserves_exact_fields_and_rejects_invalid_maps() {
    let result = |info| {
        EtfTerm::Tuple(vec![EtfTerm::Tuple(vec![
            atom("error"),
            atom("badarg"),
            EtfTerm::Tuple(vec![
                atom("erlang"),
                atom("binary_to_term"),
                EtfTerm::SmallInteger(2),
                EtfTerm::Map(info),
            ]),
        ])])
    };
    let pairs = vec![
        (atom("module"), atom("erl_erts_errors")),
        (atom("cause"), atom("badopt")),
    ];
    let expected = ordered_error_info(result(pairs.clone()));
    let mut reversed = pairs.clone();
    reversed.reverse();
    assert_eq!(ordered_error_info(result(reversed)), expected);
    let mut wrong_value = pairs.clone();
    wrong_value[1].1 = atom("wrong_cause");
    assert_ne!(ordered_error_info(result(wrong_value)), expected);
    let mut wrong_type = expected.clone();
    let EtfTerm::Tuple(errors) = &mut wrong_type else {
        unreachable!()
    };
    let EtfTerm::Tuple(fields) = &mut errors[0] else {
        unreachable!()
    };
    let EtfTerm::Tuple(frame) = &mut fields[2] else {
        unreachable!()
    };
    frame[2] = EtfTerm::Float(erly_etf::EtfFloat::try_from(2.0).unwrap());
    assert_ne!(ordered_error_info(wrong_type), expected);
    for invalid in [
        vec![pairs[0].clone(), pairs[0].clone()],
        vec![(EtfTerm::SmallInteger(1), atom("value"))],
    ] {
        assert!(std::panic::catch_unwind(|| ordered_error_info(result(invalid))).is_err());
    }
    assert!(std::panic::catch_unwind(|| ordered_error_info(atom("wrong_shape"))).is_err());
}

#[test]
fn etf_normalized_errors_match_pinned_otp_exactly() {
    let dream = run_dream("errors");
    let Some(otp) = run_pinned_otp("errors") else {
        eprintln!("pinned OTP unavailable; ETF error differential excluded precisely");
        return;
    };
    assert_eq!(
        ordered_error_info(dream),
        ordered_error_info(otp),
        "errors/0 must match pinned OTP exactly",
    );
}

type LocalPidKey = (u32, u32);

type Placement = Arc<Mutex<HashMap<LocalPidKey, usize>>>;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the ETF placement table contains only local pids")
}

struct CrossScenario {
    schedulers: Vec<Scheduler>,
    placement: Placement,
    module: Arc<ActivatedExecutionModule>,
}

impl CrossScenario {
    fn new() -> Self {
        let bifs = fixture_bif_table();
        let module = lower_fixture(&bifs);
        let mut primary =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        let module = primary
            .activate_portable_module(Arc::new(module))
            .expect("activate cross-owner ETF fixture");
        let placement: Placement = Arc::new(Mutex::new(HashMap::new()));
        let resolver_placement = Arc::clone(&placement);
        let identity_domain = primary.vm_identity_domain().clone();
        let schedulers = SchedulerSet::build_with_home_of(
            primary,
            2,
            Arc::new(move |pid| {
                *resolver_placement
                    .lock()
                    .expect("placement table poisoned")
                    .get(&local_pid_key(pid, &identity_domain))
                    .unwrap_or(&CALLER_HOME)
            }),
        )
        .into_schedulers();
        {
            let mut homes = placement.lock().expect("placement table poisoned");
            for (home, scheduler) in schedulers.iter().enumerate() {
                for pid in scheduler.test_resident_pids() {
                    homes.insert(local_pid_key(&pid, scheduler.vm_identity_domain()), home);
                }
            }
        }
        Self {
            schedulers,
            placement,
            module,
        }
    }

    fn spawn(&mut self, home: usize, function: &str, args: &[EtfTerm]) -> DreamPid {
        let function = self.schedulers[home]
            .atom_table()
            .intern(function)
            .expect("intern cross-owner ETF fixture function");
        let entry = self.schedulers[home]
            .prepare_selected_direct_entry(function, args)
            .expect("prepare cross-owner ETF fixture arguments");
        let pid = self.schedulers[home].spawn_activated_module(
            Arc::clone(&self.module),
            entry,
            SpawnOpts::default(),
        );
        self.placement
            .lock()
            .expect("placement table poisoned")
            .insert(
                local_pid_key(&pid, self.schedulers[home].vm_identity_domain()),
                home,
            );
        pid
    }

    fn drive_until_status(&mut self, home: usize, pid: &DreamPid, wanted: ProcessStatus) {
        for _ in 0..DRIVE_BUDGET {
            if self.schedulers[home]
                .test_with_resident(pid, |process| process.status.clone())
                .is_some_and(|status| status == wanted)
            {
                return;
            }
            match self.schedulers[home].run_one() {
                RunResult::Exception(exited, error) if &exited == pid => {
                    panic!("ETF fixture raised before {wanted:?}: {error:?}")
                }
                RunResult::Exited(exited, reason, _) if &exited == pid => {
                    panic!("ETF fixture exited before {wanted:?}: {reason:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while waiting for ETF fixture")
                }
                _ => {}
            }
        }
        panic!("ETF fixture did not reach {wanted:?}")
    }

    fn drive_until_exits(&mut self, awaited: &[DreamPid]) -> Vec<(DreamPid, EtfTerm)> {
        let mut exits = Vec::new();
        for _ in 0..DRIVE_BUDGET {
            for scheduler in &mut self.schedulers {
                match scheduler.run_one() {
                    RunResult::Exited(pid, reason, value)
                        if awaited.iter().any(|awaited| awaited == &pid) =>
                    {
                        assert!(matches!(reason, SchedulerExitReason::Normal));
                        if exits.iter().all(|(exited, _)| exited != &pid) {
                            exits.push((
                                pid,
                                dreamvm_etf::owned_to_etf(value)
                                    .expect("cross-owner ETF result projects to ETF"),
                            ));
                        }
                    }
                    RunResult::Exception(pid, error)
                        if awaited.iter().any(|awaited| awaited == &pid) =>
                    {
                        panic!("cross-owner ETF fixture raised: {error:?}")
                    }
                    RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                        panic!("node terminated while driving cross-owner ETF fixture")
                    }
                    _ => {}
                }
            }
            if awaited
                .iter()
                .all(|pid| exits.iter().any(|(exited, _)| exited == pid))
            {
                return exits;
            }
        }
        panic!("cross-owner ETF fixtures did not exit")
    }
}

fn exit_value<'a>(exits: &'a [(DreamPid, EtfTerm)], pid: &DreamPid) -> &'a EtfTerm {
    &exits
        .iter()
        .find(|(exited, _)| exited == pid)
        .unwrap_or_else(|| panic!("missing ETF fixture exit for {pid:?}"))
        .1
}

#[test]
fn selected_etf_preserves_live_magic_ref_across_physical_owners() {
    for backend in ["atomics", "write_concurrency"] {
        let mut scenario = CrossScenario::new();
        let observer = scenario.spawn(CALLER_HOME, "wait", &[]);
        scenario.drive_until_status(CALLER_HOME, &observer, ProcessStatus::Waiting);
        let decoder = scenario.spawn(
            TARGET_HOME,
            "cross_decoder",
            &[EtfTerm::Pid(observer.to_erly())],
        );
        scenario.drive_until_status(TARGET_HOME, &decoder, ProcessStatus::Waiting);
        let encoder = scenario.spawn(
            CALLER_HOME,
            "cross_encoder",
            &[EtfTerm::Pid(decoder.to_erly()), atom(backend)],
        );
        let exits =
            scenario.drive_until_exits(&[encoder.clone(), decoder.clone(), observer.clone()]);
        assert_eq!(
            exit_value(&exits, &encoder),
            &EtfTerm::Tuple(vec![
                atom(backend),
                EtfTerm::SmallInteger(42),
                EtfTerm::SmallInteger(42),
            ]),
        );
        assert_eq!(exit_value(&exits, &decoder), &atom("decoded"));
        assert_eq!(
            exit_value(&exits, &observer),
            &EtfTerm::Tuple(vec![atom("decoded"), EtfTerm::Pid(decoder.to_erly())]),
        );
    }
}

fn assert_large_codec_interleaves(
    function: &str,
    args: Vec<EtfTerm>,
    expected_tag: &str,
) -> EtfTerm {
    let mut scenario = Scenario::new();
    scenario
        .scheduler
        .test_surrender_slot_per_yielded_slice(true);
    let observer = scenario.spawn("wait", &[]);
    let worker_args = std::iter::once(EtfTerm::Pid(observer.to_erly()))
        .chain(args)
        .collect::<Vec<_>>();
    let worker = scenario.spawn(function, &worker_args);
    let mut marker = None;
    let mut started = false;
    let mut holder_observed = false;
    for _ in 0..DRIVE_BUDGET {
        match scenario.scheduler.run_one() {
            RunResult::Exited(pid, reason, _) if pid == worker => {
                panic!("large {function} completed before interleaving marker: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == worker => {
                panic!("large {function} raised before interleaving marker: {error:?}")
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == observer => {
                let started_value = dreamvm_etf::owned_to_etf(value)
                    .expect("large-codec start marker projects to ETF");
                let EtfTerm::Tuple(fields) = &started_value else {
                    panic!("large-codec start marker is not a tuple: {started_value:?}");
                };
                assert_eq!(fields[0], atom("started"));
                assert_eq!(fields[1], EtfTerm::Pid(worker.to_erly()));
                started = true;
            }
            RunResult::Waiting(pid) | RunResult::Yielded(pid) if pid == worker && started => {
                let live = scenario.scheduler.test_has_resident_yielding_bif(&worker);
                holder_observed |= live;
                if live && marker.is_none() {
                    marker = Some(scenario.spawn("marker", &[]));
                }
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value)
                if marker.as_ref().is_some_and(|marker| marker == &pid) =>
            {
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("marker result projects to ETF"),
                    atom("marker"),
                );
                let result = scenario.drive_until_exit(&worker);
                let EtfTerm::Tuple(fields) = &result else {
                    panic!("large {function} result is not a tuple: {result:?}");
                };
                assert_eq!(fields[0], atom(expected_tag));
                assert!(
                    holder_observed,
                    "the real ETF holder yielded before completion"
                );
                return result;
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while proving ETF interleaving")
            }
            _ => {}
        }
    }
    panic!("large {function} did not interleave with a same-home marker")
}

fn large_etf_term() -> EtfTerm {
    EtfTerm::List {
        elements: (0..LARGE_TERM_COUNT)
            .map(|value| match value {
                0..=255 => EtfTerm::SmallInteger(value as u8),
                _ => EtfTerm::Integer(value as i32),
            })
            .collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

#[test]
fn selected_large_encode_and_decode_interleave_across_yields() {
    let large = large_etf_term();
    let encoded = assert_large_codec_interleaves("large_encode", vec![large.clone()], "encoded");
    let EtfTerm::Tuple(encoded_fields) = &encoded else {
        unreachable!();
    };
    assert!(
        matches!(&encoded_fields[1], EtfTerm::Binary(bytes) if !bytes.is_empty()),
        "large encode reports a nonempty binary",
    );

    let binary = EtfTerm::Binary(erly_etf::encode_with_prefix(&large));
    let decoded = assert_large_codec_interleaves("large_decode", vec![binary], "decoded");
    assert_eq!(decoded, EtfTerm::Tuple(vec![atom("decoded"), large]));
}

fn assert_large_codec_survives_major_gc(
    function: &str,
    args: Vec<EtfTerm>,
    expected_tag: &str,
) -> EtfTerm {
    let mut scenario = Scenario::new();
    scenario
        .scheduler
        .test_surrender_slot_per_yielded_slice(true);
    let observer = scenario.spawn("wait", &[]);
    let worker_args = std::iter::once(EtfTerm::Pid(observer.to_erly()))
        .chain(args)
        .collect::<Vec<_>>();
    let worker = scenario.spawn(function, &worker_args);
    let collections_before = scenario.scheduler.vm_registries().gc_accounting.totals().0;
    let mut started = false;
    let mut holder_observed = false;
    let mut requested = false;
    let mut requester = None;
    let mut requester_exited = false;
    let mut worker_result = None;

    for _ in 0..DRIVE_BUDGET {
        match scenario.scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == observer => {
                let value = dreamvm_etf::owned_to_etf(value)
                    .expect("large-codec start marker projects to ETF");
                let EtfTerm::Tuple(fields) = &value else {
                    panic!("large-codec start marker is not a tuple: {value:?}");
                };
                assert_eq!(fields[0], atom("started"));
                assert_eq!(fields[1], EtfTerm::Pid(worker.to_erly()));
                started = true;
            }
            RunResult::Waiting(pid) | RunResult::Yielded(pid) if pid == worker && started => {
                let live = scenario.scheduler.test_has_resident_yielding_bif(&worker);
                holder_observed |= live;
                if live && !requested {
                    requester =
                        Some(scenario.spawn("gc_requester", &[EtfTerm::Pid(worker.to_erly())]));
                    requested = true;
                }
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, _)
                if requester
                    .as_ref()
                    .is_some_and(|requester| requester == &pid) =>
            {
                requester_exited = true;
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == worker => {
                assert!(requested, "major GC is requested before codec completion");
                worker_result = Some(
                    dreamvm_etf::owned_to_etf(value)
                        .expect("post-GC selected ETF result projects to ETF"),
                );
            }
            RunResult::Exited(pid, reason, _)
                if pid == worker
                    || requester
                        .as_ref()
                        .is_some_and(|requester| requester == &pid) =>
            {
                panic!("large ETF GC participant exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error)
                if pid == worker
                    || requester
                        .as_ref()
                        .is_some_and(|requester| requester == &pid) =>
            {
                panic!("large ETF GC participant raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while forcing selected ETF collection")
            }
            _ => {}
        }
        if requester_exited && worker_result.is_some() {
            break;
        }
    }

    assert!(
        holder_observed,
        "the real ETF holder is live before collection"
    );
    assert!(requested, "the large codec yields before completion");
    assert!(requester_exited, "the requested major collection replies");
    assert!(
        scenario.scheduler.vm_registries().gc_accounting.totals().0 > collections_before,
        "the requested major collection runs while codec state is retained",
    );
    let result = worker_result.expect("the post-GC codec operation completes");
    let EtfTerm::Tuple(fields) = &result else {
        panic!("large {function} result is not a tuple: {result:?}");
    };
    assert_eq!(fields[0], atom(expected_tag));
    result
}

#[test]
fn selected_large_encode_and_decode_survive_major_gc() {
    let large = large_etf_term();
    let encoded =
        assert_large_codec_survives_major_gc("large_encode", vec![large.clone()], "encoded");
    let EtfTerm::Tuple(encoded_fields) = &encoded else {
        unreachable!();
    };
    assert!(
        matches!(&encoded_fields[1], EtfTerm::Binary(bytes) if !bytes.is_empty()),
        "post-GC large encode reports a nonempty binary",
    );

    let binary = EtfTerm::Binary(erly_etf::encode_with_prefix(&large));
    let decoded = assert_large_codec_survives_major_gc("large_decode", vec![binary], "decoded");
    assert_eq!(decoded, EtfTerm::Tuple(vec![atom("decoded"), large]));
}
