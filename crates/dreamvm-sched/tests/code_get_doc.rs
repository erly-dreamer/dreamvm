#![cfg(feature = "beam")]

//! Real-BEAM regression for the three documentation outcomes of `code:get_doc/1`.
//!
//! The pinned OTP code wrapper executes through the ordinary selected code
//! service, file and BEAM chunk readers. The test provides actual OTP code
//! paths for its dependencies and real files with and without a Docs chunk.
//! It checks documentation present, documentation missing and module absent.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use erly_etf::Term;

fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-code-get-doc-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

/// Drive the real caller and project its selected owned result for assertions.
fn drive_caller(dir: &Path, caller: &str) -> (Scheduler, Term) {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP runtime");
    for application in ["kernel", "stdlib", "erts"] {
        let ebin = otp
            .app_ebin(application)
            .expect("pinned OTP application path");
        sched.code_path_mut().add_pathz(ebin);
    }
    // Execute the public wrapper; its dependencies use ordinary code autoload.
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/code"))
        .expect("parse pinned code wrapper");
    let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
        .expect("lower pinned code wrapper");
    sched
        .activate_portable_module(Arc::new(module))
        .expect("activate pinned code wrapper");

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule =
        lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).expect("lower caller");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact caller owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..8_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                return (
                    sched,
                    dreamvm_etf::owned_to_etf(value).expect("project selected get_doc result"),
                );
            }
            RunResult::Exception(pid, err) if pid == entry => {
                if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = &err {
                    panic!(
                        "entry raised {:?}: {:?}, stack {:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone())
                    );
                }
                panic!("entry raised: {err:?}")
            }
            // A retained code-service future can be parked with no runnable
            // BEAM slot. Its canonical wake resumes this same entry.
            RunResult::Drained => sched.park_for_io_public(1),
            _ => {}
        }
    }
    panic!("entry did not reach a terminal state in 8000 slots")
}

/// `code:get_doc/1` returns the OTP-matching outcome for all three cases:
/// docs present, docs absent, module absent -- with no `ets:lookup` BADARG.
#[test]
fn code_get_doc_matches_otp_three_cases() {
    std::thread::Builder::new()
        .name("code-get-doc-oracle".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(code_get_doc_matches_otp_three_cases_on_stack)
        .expect("spawn BEAM interpreter thread")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}

fn code_get_doc_matches_otp_three_cases_on_stack() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("cases");

    // Module WITH a Docs chunk (a `-moduledoc`/`-doc` attribute makes erlc emit
    // the EEP-48 "Docs" chunk).
    compile(
        &erlc,
        &dir,
        "gd_hasdoc",
        "-module(gd_hasdoc).\n\
         -moduledoc \"A module carrying EEP-48 docs.\".\n\
         -export([g/0]).\n\
         -doc \"Returns ok.\".\n\
         g() -> ok.\n",
    );

    // Module WITHOUT a Docs chunk (no doc attributes, default erlc: no Docs,
    // no debug_info).
    compile(
        &erlc,
        &dir,
        "gd_nodoc",
        "-module(gd_nodoc).\n\
         -export([f/0]).\n\
         f() -> ok.\n",
    );

    // Caller classifies each of the three get_doc/1 outcomes into a stable atom
    // / tuple, projecting the opaque #docs_v1{} record to `ok_docs`.
    compile(
        &erlc,
        &dir,
        "gd_caller",
        "-module(gd_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
           A = case code:get_doc(gd_hasdoc) of\n\
                 {ok, {docs_v1, _, _, _, _, _, _}} -> ok_docs;\n\
                 Other -> Other\n\
               end,\n\
           B = code:get_doc(gd_nodoc),\n\
           C = code:get_doc(no_such_module_gd_zzz),\n\
           {A, B, C}.\n",
    );

    let (sched, result) = drive_caller(&dir, "gd_caller");

    // Expect {ok_docs, {error, missing}, {error, non_existing}}.
    let Term::Tuple(t) = &result else {
        panic!("run/0 did not return a tuple: {result:?}");
    };
    assert_eq!(t.len(), 3, "expected a 3-tuple, got {result:?}");

    let atom_str = |term: &Term| -> Option<String> {
        match term {
            Term::Atom(a) => Some(a.as_str().to_string()),
            _ => None,
        }
    };
    let error_reason = |term: &Term| -> Option<String> {
        let Term::Tuple(inner) = term else {
            return None;
        };
        if inner.len() != 2 || atom_str(&inner[0]).as_deref() != Some("error") {
            return None;
        }
        atom_str(&inner[1])
    };

    // (a) module WITH a Docs chunk -> {ok, #docs_v1{}} (projected to ok_docs).
    assert_eq!(
        atom_str(&t[0]).as_deref(),
        Some("ok_docs"),
        "get_doc(gd_hasdoc) must return {{ok, #docs_v1{{}}}}, got {:?}",
        t[0]
    );
    // (b) module WITHOUT a Docs chunk -> {error, missing}.
    assert_eq!(
        error_reason(&t[1]).as_deref(),
        Some("missing"),
        "get_doc(gd_nodoc) must return {{error, missing}}, got {:?}",
        t[1]
    );
    // (c) non-existent module -> {error, non_existing}.
    assert_eq!(
        error_reason(&t[2]).as_deref(),
        Some("non_existing"),
        "get_doc(no_such_module_gd_zzz) must return {{error, non_existing}}, got {:?}",
        t[2]
    );

    drop(sched);
}
