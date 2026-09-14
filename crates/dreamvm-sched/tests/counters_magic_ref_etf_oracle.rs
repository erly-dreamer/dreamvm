//! Default-profile real-BEAM differential for counters MagicRef ETF identity.
//!
//! Both counters backends encode as canonical references. A same-VM decode
//! recovers the exact live allocation; after the original allocation is
//! collected, the same bytes decode as an ordinary reference that counters
//! operations reject. `encode_and_release/1` deliberately uses a source
//! `call_ext_last`: the dead case also proves that the arena collector does not
//! retain its deallocated MagicRef through the physical Y-stack allocation.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{Instruction, Operand, Register, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, Scheduler};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "counters_magic_ref_etf";

fn assert_release_uses_source_atomic_tail_call(module: &dreamvm_ir::DreamModule) {
    let function_name = Atom::from_utf8(b"encode_and_release").expect("fixture function atom");
    let function = module
        .resolve_function(&function_name, 1)
        .expect("fixture defines encode_and_release/1");
    let end = module.instructions[function..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| function + offset);
    let sites = module.instructions[function..end]
        .windows(3)
        .enumerate()
        .filter_map(|(offset, pair)| match pair {
            [
                Instruction::Move {
                    src: Operand::Register(Register::Y(0)),
                    dst: Register::X(0),
                },
                Instruction::Deallocate { n: 1 },
                Instruction::CallExtOnly { dest, .. },
            ] if module
                .atom(dest.module)
                .is_some_and(|atom| atom.as_str() == "erlang")
                && module
                    .atom(dest.function)
                    .is_some_and(|atom| atom.as_str() == "term_to_binary")
                && dest.arity == 1
                && dest.bif_ref().is_some() =>
            {
                Some(function + offset + 1)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        sites.len(),
        1,
        "fixture has one exact Y0 release tail-call window"
    );
    assert!(module.is_source_atomic_tail_call_deallocation(sites[0]));
}

fn run_dream() -> EtfTerm {
    let bifs = BifTable::new();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse counters MagicRef ETF fixture");
    let module = lower(&repr, &bifs).expect("lower counters MagicRef ETF fixture");
    assert_release_uses_source_atomic_tail_call(&module);
    let mut scheduler = Scheduler::new(AtomTable::default(), bifs);
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate counters MagicRef ETF fixture");
    let function = scheduler
        .atom_table()
        .intern("run")
        .expect("intern counters MagicRef ETF entry");
    let pid = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let result = scheduler
        .run_entry(&pid)
        .expect("the counters MagicRef ETF fixture must complete");
    dreamvm_etf::dream_to_etf(&result).expect("the fixture result is portable")
}

fn run_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().ok()?;
    let erl = otp.root().join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), Result={FIXTURE}:run(), ok=file:write_file(\"/dev/stdout\",term_to_binary(Result)), halt().",
        fixture.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP counters MagicRef ETF oracle");
    assert!(
        output.status.success(),
        "OTP counters MagicRef ETF oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("pinned OTP counters MagicRef ETF oracle emits one term"),
    )
}

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).unwrap())
}

#[test]
fn both_backends_match_otp_for_live_and_expired_etf_identity() {
    let dream = run_dream();
    let expected = EtfTerm::Tuple(vec![
        EtfTerm::Tuple(vec![atom("true"), atom("true"), EtfTerm::SmallInteger(42)]),
        EtfTerm::Tuple(vec![atom("true"), atom("true"), EtfTerm::SmallInteger(42)]),
        EtfTerm::Tuple(vec![atom("true"), atom("badarg")]),
        EtfTerm::Tuple(vec![atom("true"), atom("badarg")]),
    ]);
    assert_eq!(dream, expected);
    if let Some(otp) = run_pinned_otp() {
        assert_eq!(dream, otp);
    }
}
