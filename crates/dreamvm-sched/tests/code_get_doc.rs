//! Differential regression for `code:get_doc/1` (parity gap #179).
//!
//! `code:get_doc/1` (used by `edlin_expand:expand_name/5` for remsh tab
//! completion) is pure Erlang in OTP: `which(Mod)` -> `beam_lib:chunks(Fn,
//! ["Docs"])` -> `{ok, binary_to_term(Bin)}` (lib/kernel/src/code.erl:1860,
//! 1896-1902). On DREAM the bytecode path reaches `code_server:is_loaded/1`
//! (code_server.erl:75) via *local* calls, so the `code:is_loaded/1`
//! interception never fires; the real `ets:lookup(code_server, Mod)` runs
//! against a moddb table DREAM never populates and the call reports
//! `{error, non_existing}` for every loaded module (or an `ets:lookup` BADARG
//! when the table is absent). DREAM intercepts `code:get_doc/1` in
//! `dispatch_code_bif` and reads the "Docs" chunk on demand instead.
//!
//! This drives `code:get_doc/1` from real interpreted Erlang through the
//! scheduler + CallExt dispatch path and asserts the three OTP-verified
//! outcomes:
//!   * module WITH a Docs chunk    -> `{ok, #docs_v1{}}`
//!   * module WITHOUT a Docs chunk -> `{error, missing}`
//!   * non-existent module         -> `{error, non_existing}`
//!
//! Skips when the `mise`-pinned OTP 29.0.1 `erlc` is absent.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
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

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Drive `caller:run/0` through the scheduler and return its result Term.
fn drive_caller(dir: &Path, caller: &str) -> (Scheduler, Term) {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower caller");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..8_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => return (sched, value),
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("entry raised: {err:?}")
            }
            RunResult::Drained => panic!("scheduler drained with no exit"),
            _ => {}
        }
    }
    panic!("entry did not reach a terminal state in 8000 slots")
}

/// `code:get_doc/1` returns the OTP-matching outcome for all three cases:
/// docs present, docs absent, module absent -- with no `ets:lookup` BADARG.
#[test]
fn code_get_doc_matches_otp_three_cases() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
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
    let ReprView::Tuple(t) = result.view() else {
        panic!("run/0 did not return a tuple: {result:?}");
    };
    assert_eq!(t.len(), 3, "expected a 3-tuple, got {result:?}");

    let atom_str = |term: &Term| -> Option<String> {
        match term.view() {
            ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
            _ => None,
        }
    };
    let error_reason = |term: &Term| -> Option<String> {
        let ReprView::Tuple(inner) = term.view() else {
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
