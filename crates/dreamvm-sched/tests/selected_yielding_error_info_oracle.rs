//! Real-BEAM oracle for selected yielding-BIF exception metadata.

#![cfg(feature = "term-heap-kernel-migration")]

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_bif_traits::BifVisibility;
use dreamvm_error::Class;
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::BifResolver;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const DRIVE_BUDGET: usize = 100_000;
const FIXTURE: &str = "bif_reduction_cost";

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("fixture atom is UTF-8"))
}

fn list(elements: impl IntoIterator<Item = EtfTerm>) -> EtfTerm {
    EtfTerm::List {
        elements: elements.into_iter().collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

fn expected() -> EtfTerm {
    EtfTerm::Tuple(vec![
        atom("error"),
        atom("badarg"),
        EtfTerm::Tuple(vec![
            atom("binary"),
            atom("longest_common_suffix"),
            list([EtfTerm::Nil]),
            list([EtfTerm::Tuple(vec![
                atom("error_info"),
                EtfTerm::Map(vec![(atom("module"), atom("erl_stdlib_errors"))]),
            ])]),
        ]),
    ])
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
    assert!(
        table.lookup("binary", "longest_common_suffix", 1).is_some(),
        "the production selected table owns binary:longest_common_suffix/1",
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

fn function_body<'module>(module: &'module DreamModule) -> &'module [Instruction] {
    let name = Atom::known("common_suffix_tail");
    let start = module
        .resolve_function(&name, 1)
        .expect("fixture defines common_suffix_tail/1");
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

fn run_dream() -> EtfTerm {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse committed bif_reduction_cost.beam");
    let table = fixture_bif_table();
    let target = table
        .lookup("binary", "longest_common_suffix", 1)
        .expect("selected longest_common_suffix provider remains linked");
    let module: DreamModule = lower(&repr, &table).expect("lower bif_reduction_cost fixture");
    assert_eq!(
        function_body(&module)
            .iter()
            .filter(|instruction| {
                let Instruction::CallExtOnly { arity: 1, dest } = instruction else {
                    return false;
                };
                module
                    .atom(dest.module)
                    .is_some_and(|module| module.as_str() == "binary")
                    && module
                        .atom(dest.function)
                        .is_some_and(|function| function.as_str() == "longest_common_suffix")
                    && dest.bif_ref() == Some(target)
                    && dest.process_bif_index().is_none()
            })
            .count(),
        1,
        "common_suffix_tail/1 executes one real selected yielding BIF",
    );

    let mut scheduler = Scheduler::new(AtomTable::default(), table);
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact bif_reduction_cost owner");
    let function = scheduler
        .atom_table()
        .intern("common_suffix_tail")
        .expect("intern common_suffix_tail/1");
    let entry = scheduler
        .prepare_selected_direct_entry(function, &[EtfTerm::Nil])
        .expect("prepare exact empty-list argument");
    let pid = scheduler.spawn_activated_module(owner, entry, SpawnOpts::default());

    for slot in 0..DRIVE_BUDGET {
        let result = scheduler.run_one();
        if slot == 0 {
            // OTP erl_bif_binary.c::start_longest_common rejects [] before
            // entering the trapping loop, so the holder handoff cannot add a
            // scheduler turn before this exception.
            assert!(
                matches!(&result, RunResult::Exception(exited, _) if exited == &pid),
                "an immediate selected yielding BIF error must finish in its invoking slot: {result:?}",
            );
        }
        match result {
            RunResult::Exception(
                exited,
                dreamvm_interp::InterpError::OwnedUncaughtException(exception),
            ) if exited == pid => {
                let (class, _flags, reason, stack) = exception.into_parts();
                assert_eq!(class, Class::Error);
                let reason = dreamvm_etf::owned_to_etf(reason)
                    .expect("selected yielding reason projects to ETF");
                let stack = dreamvm_etf::owned_to_etf(stack)
                    .expect("selected yielding stack projects to ETF");
                let EtfTerm::List { elements, tail } = &stack else {
                    panic!("selected yielding stack is not a list")
                };
                assert_eq!(tail.as_ref(), &EtfTerm::Nil);
                let top = elements
                    .first()
                    .expect("selected yielding stack retains its BIF frame")
                    .clone();
                return EtfTerm::Tuple(vec![atom("error"), reason, top]);
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("selected yielding fixture raised the wrong terminal: {error:?}")
            }
            RunResult::Exited(exited, reason, _) if exited == pid => {
                panic!("selected yielding fixture exited without its exception: {reason:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected yielding metadata")
            }
            _ => {}
        }
    }
    panic!("selected yielding metadata fixture exceeded its drive budget")
}

fn run_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().ok()?;
    let erl = otp.root().join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), Result=try {FIXTURE}:common_suffix_tail([]) of Value -> {{returned,Value}} catch Class:Reason:Stack -> {{Class,Reason,hd(Stack)}} end, ok=file:write_file(\"/dev/stdout\",term_to_binary(Result)), halt().",
        fixture.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP yielding metadata oracle");
    assert!(
        output.status.success(),
        "OTP yielding metadata oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("pinned OTP yielding metadata oracle emits one ETF term"),
    )
}

#[test]
fn selected_binary_longest_common_suffix_uses_stdlib_error_info_module() {
    let expected = expected();
    let otp = run_pinned_otp().expect("pinned OTP 29.0.5 is required for this differential");
    assert_eq!(otp, expected, "the pinned OTP frame remains exact");
    assert_eq!(
        run_dream(),
        expected,
        "selected yielding errors preserve the BIF module's EEP-54 formatter",
    );
}
