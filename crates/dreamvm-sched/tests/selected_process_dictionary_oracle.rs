//! Real-BEAM differential for the selected seven-MFA process dictionary.

use std::process::Command;

#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::Arc;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::BifVisibility;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_ir::{DreamModule, Instruction, lower};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::SpawnOpts;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::ReprView;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTermVisitEvent, OwnedTermVisitor};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_test_harness::Harness;

const FIXTURE: &str = "selected_process_dictionary";
#[cfg(feature = "term-heap-kernel-migration")]
const DRIVE_BUDGET: usize = 100_000;
#[cfg(feature = "term-heap-kernel-migration")]
const PROCESS_DICTIONARY_MFAS: [(&str, &str, u32); 7] = [
    ("erlang", "get", 0),
    ("erlang", "get", 1),
    ("erlang", "put", 2),
    ("erlang", "erase", 0),
    ("erlang", "erase", 1),
    ("erlang", "get_keys", 0),
    ("erlang", "get_keys", 1),
];

#[cfg(feature = "term-heap-kernel-migration")]
fn fixture_bif_table() -> BifTable {
    fn unexpected_fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> dreamvm_bif_traits::NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut table = BifTable::new();
    let canonical_pdict_refs = PROCESS_DICTIONARY_MFAS.map(|(module, function, arity)| {
        let bif = table.lookup(module, function, arity).unwrap_or_else(|| {
            panic!("selected inventory must register {module}:{function}/{arity}")
        });
        assert!(
            table.is_pdict_bif(bif),
            "selected inventory must classify {module}:{function}/{arity} as pdict"
        );
        bif
    });
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|mfa| !PROCESS_DICTIONARY_MFAS.contains(mfa))
        .filter(|&(module, function, arity)| table.lookup(module, function, arity).is_none())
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
    for ((module, function, arity), expected) in PROCESS_DICTIONARY_MFAS
        .into_iter()
        .zip(canonical_pdict_refs)
    {
        let actual = table
            .lookup(module, function, arity)
            .expect("the canonical pdict row survives unrelated fixture extensions");
        assert_eq!(actual, expected);
        assert!(table.is_pdict_bif(actual));
    }
    table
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
        "{{module,selected_process_dictionary}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [[selected_process_dictionary:run(), \
         selected_process_dictionary:run_direct()]]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP process-dictionary oracle");
    assert!(
        output.status.success(),
        "OTP process-dictionary oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_process_dictionary_matches_exact_otp_semantics() {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("process-dictionary fixture must load");
    for function in ["run", "run_direct"] {
        let result = harness
            .run_scheduled(FIXTURE, function, &[])
            .result
            .unwrap_or_else(|error| panic!("default {function} pdict fixture failed: {error:?}"));
        assert!(
            matches!(result.view(), ReprView::Atom(atom) if atom.atom().as_str() == "ok"),
            "default {function} pdict fixture must return ok, got {result:?}",
        );
    }
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; process-dictionary oracle excluded precisely");
        return;
    };
    assert_eq!(output, "[ok,ok]\n");
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct AtomVisitor(Option<String>);

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedTermVisitor for AtomVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::Atom(atom) if self.0.is_none() => {
                self.0 = Some(atom.as_str().to_owned());
                Ok(())
            }
            _ => Err("selected process-dictionary result is not one atom"),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_process_dictionary_matches_exact_otp_semantics() {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse process-dictionary fixture");
    let bifs = fixture_bif_table();
    let module: DreamModule = lower(&repr, &bifs).expect("lower pdict fixture");
    for (function, arity) in [
        ("get", 0),
        ("get", 1),
        ("put", 2),
        ("erase", 0),
        ("erase", 1),
        ("get_keys", 0),
        ("get_keys", 1),
    ] {
        assert!(
            module
                .imports
                .iter()
                .any(|(module_name, function_name, candidate_arity)| {
                    module
                        .atom(*module_name)
                        .is_some_and(|atom| atom.as_str() == "erlang")
                        && module
                            .atom(*function_name)
                            .is_some_and(|atom| atom.as_str() == function)
                        && *candidate_arity == arity
                }),
            "the pinned OTP fixture must retain the lexical erlang:{function}/{arity} import"
        );
    }
    assert!(
        module.instructions.iter().any(|instruction| {
            let Instruction::Bif1 { bif, .. } = instruction else {
                return false;
            };
            bifs.entry_view(*bif).is_some_and(|entry| {
                entry.module == "erlang" && entry.function == "get" && entry.arity == 1
            })
        }),
        "the pinned OTP fixture must contain the real Bif1 erlang:get/1 route"
    );
    let mut scheduler = Scheduler::new(AtomTable::default(), bifs);
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact process-dictionary owner");
    let mut pending = ["run", "run_direct"]
        .map(|function| {
            let function = scheduler
                .atom_table()
                .intern(function)
                .expect("intern process-dictionary entry");
            scheduler.spawn_activated_module(
                owner.clone(),
                EntryPoint {
                    function,
                    args: Vec::new(),
                },
                SpawnOpts::default(),
            )
        })
        .into_iter()
        .collect::<Vec<_>>();
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value)
                if pending.iter().any(|entry| *entry == pid) =>
            {
                let mut visitor = AtomVisitor::default();
                assert!(
                    value.visit_consuming(&mut visitor).is_ok(),
                    "selected process-dictionary result is one atom"
                );
                assert_eq!(visitor.0.as_deref(), Some("ok"));
                let index = pending
                    .iter()
                    .position(|entry| *entry == pid)
                    .expect("the exiting process remains pending");
                pending.remove(index);
                if pending.is_empty() {
                    let Some(output) = run_pinned_otp() else {
                        eprintln!(
                            "pinned OTP unavailable; process-dictionary oracle excluded precisely"
                        );
                        return;
                    };
                    assert_eq!(output, "[ok,ok]\n");
                    return;
                }
            }
            RunResult::Exited(pid, reason, _) if pending.iter().any(|entry| *entry == pid) => {
                panic!("selected process-dictionary fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pending.iter().any(|entry| *entry == pid) => {
                panic!("selected process-dictionary fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected process-dictionary fixture")
            }
            _ => {}
        }
    }
    panic!("selected process-dictionary fixture exceeded its scheduler budget")
}
