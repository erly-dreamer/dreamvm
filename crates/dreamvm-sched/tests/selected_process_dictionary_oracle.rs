#![cfg(feature = "beam")]

//! Real-BEAM differential for the selected seven-MFA process dictionary.

use std::process::Command;

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;

use dreamvm_bif_erlang::BifTable;

use dreamvm_ir::{DreamModule, Instruction, lower};

use dreamvm_process::SpawnOpts;

use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};

use dreamvm_term::{OwnedTermVisitEvent, OwnedTermVisitor};

const FIXTURE: &str = "selected_process_dictionary";

const DRIVE_BUDGET: usize = 100_000;

const PROCESS_DICTIONARY_MFAS: [(&str, &str, u32); 7] = [
    ("erlang", "get", 0),
    ("erlang", "get", 1),
    ("erlang", "put", 2),
    ("erlang", "erase", 0),
    ("erlang", "erase", 1),
    ("erlang", "get_keys", 0),
    ("erlang", "get_keys", 1),
];

fn fixture_bif_table() -> BifTable {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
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
         selected_process_dictionary:run_direct(), \
         selected_process_dictionary:run_graph()]]), halt().",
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

#[derive(Default)]
struct AtomVisitor(Option<String>);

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
    // OTP implements garbage_collect/0 in erlang.beam over the selected
    // erts_internal:garbage_collect/1 provider used by run_graph/0.
    let erlang = dreamvm_test_fixtures::otp_fixture_bytes("erlang")
        .expect("committed pinned OTP erlang fixture");
    let erlang = dreamvm_loader::parse_beam(erlang).expect("parse pinned erlang.beam");
    let erlang = lower(&erlang, &bifs).expect("lower real OTP garbage_collect/0 wrapper");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    scheduler
        .activate_portable_module(Arc::new(erlang))
        .expect("activate pinned erlang owner for explicit collection");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact process-dictionary owner");
    let entrypoints = ["run", "run_direct", "run_graph"];
    let spawned = entrypoints.map(|function| {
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
    });
    let mut pending = spawned.to_vec();
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value)
                if pending.contains(&pid) =>
            {
                let entry = entrypoints[spawned
                    .iter()
                    .position(|candidate| *candidate == pid)
                    .expect("the exiting process is an entrypoint")];
                let mut visitor = AtomVisitor::default();
                assert!(
                    value.visit_consuming(&mut visitor).is_ok(),
                    "selected process-dictionary {entry} pid {pid:?} result is one atom"
                );
                assert_eq!(visitor.0.as_deref(), Some("ok"), "{entry} pid {pid:?}");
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
                    assert_eq!(output, "[ok,ok,ok]\n");
                    return;
                }
            }
            RunResult::Exited(pid, reason, _) if pending.contains(&pid) => {
                let entry = entrypoints[spawned
                    .iter()
                    .position(|candidate| *candidate == pid)
                    .expect("the exiting process is an entrypoint")];
                panic!(
                    "selected process-dictionary fixture {entry} pid {pid:?} exited abnormally: {reason:?}"
                )
            }
            RunResult::Exception(pid, error) if pending.contains(&pid) => {
                let entry = entrypoints[spawned
                    .iter()
                    .position(|candidate| *candidate == pid)
                    .expect("the raising process is an entrypoint")];
                match error {
                    dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) => {
                        let (class, flags, reason, stacktrace) = exception.into_parts();
                        let reason = dreamvm_etf::owned_to_etf(reason);
                        let stacktrace = dreamvm_etf::owned_to_etf(stacktrace);
                        panic!(
                            "selected process-dictionary fixture {entry} pid {pid:?} raised class={class:?} flags={flags:?} reason={reason:?} stacktrace={stacktrace:?}"
                        );
                    }
                    other => panic!(
                        "selected process-dictionary fixture {entry} pid {pid:?} raised: {other:?}"
                    ),
                }
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected process-dictionary fixture")
            }
            _ => {}
        }
    }
    panic!("selected process-dictionary fixture exceeded its scheduler budget")
}
