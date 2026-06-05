//! v0.5 Phase 2 batch 4: end-to-end proof of the code-loading pipeline BIFs
//! in `dreamvm-interp::dispatch_erlang_runtime_bif`:
//!   `erlang:prepare_loading/2`, `erlang:has_prepared_code_on_load/1`,
//!   `erlang:finish_loading/1`, `erlang:finish_after_on_load/2`.
//!
//! Drives the BIFs from real interpreted Erlang so the test exercises the
//! full CallExt + dispatch path. Skips when the `mise`-pinned OTP 28.3 `erlc`
//! is absent.
//!
//! Pipeline under test:
//!   1. `erlang:prepare_loading(Mod, Binary)` -> Handle
//!   2. `erlang:has_prepared_code_on_load(Handle)` -> false
//!   3. `erlang:finish_loading([Handle])` -> ok
//!   4. `erlang:module_loaded(Mod)` -> true (verify the module landed)
//!
//! A separate test validates `finish_after_on_load/2` as a no-op stub.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Repr, Term};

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
        "dreamvm-code-loading-{tag}-{}-{:?}",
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

fn drive_caller(dir: &Path, caller: &str) -> Term {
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
    for _ in 0..4_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => return value,
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("entry raised: {err:?}")
            }
            RunResult::Drained => panic!("scheduler drained with no exit"),
            _ => {}
        }
    }
    panic!("entry did not reach a terminal state in 4000 slots")
}

/// Full pipeline: prepare -> has_on_load -> finish -> module_loaded.
///
/// The caller module reads the BEAM bytes of a second module off disk, runs
/// the pipeline BIFs, and returns the final `erlang:module_loaded/1` result.
/// We expect `true`.
///
/// NOTE: `finish_loading/1` commits the module to the `CodeServer`. The
/// `erlang:module_loaded/1` BIF checks both `module_table` (the dispatch
/// snapshot) and `code_server` (via `is_loaded`); the module lands in
/// `code_server` after `finish_loading`, so `module_loaded` must return
/// `true`.
#[test]
fn code_loading_pipeline_end_to_end() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("pipeline");

    // Target module: a tiny module that will be loaded via the pipeline.
    compile(
        &erlc,
        &dir,
        "target_mod_pipeline",
        "-module(target_mod_pipeline).\n\
         -export([hello/0]).\n\
         hello() -> pipeline_ok.\n",
    );

    // Caller module: drives the pipeline BIFs and returns module_loaded result.
    // Reads the target module's BEAM bytes from a hardcoded path via
    // file:read_file/1. Since prim_file BIFs are available in the daemon but
    // not necessarily in unit tests, we use erlang:prepare_loading/2 directly
    // with the bytes pre-supplied via a binary literal embedded in the source.
    //
    // To avoid `file:read_file` dependency in this test, we write the target's
    // bytes as a literal inside the Erlang source. That's verbose, so instead
    // we parameterise: compile the caller with the target bytes as a module
    // attribute encoded as a string.
    let target_bytes =
        std::fs::read(dir.join("target_mod_pipeline.beam")).expect("read target .beam");

    // Build the Erlang binary literal string from the bytes.
    let byte_list: String = target_bytes
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if i == 0 {
                b.to_string()
            } else {
                format!(",{b}")
            }
        })
        .collect();

    let caller_src = format!(
        "-module(code_pipeline_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Bytes = <<{byte_list}>>,\n\
             Handle = erlang:prepare_loading(target_mod_pipeline, Bytes),\n\
             _HasOnLoad = erlang:has_prepared_code_on_load(Handle),\n\
             ok = erlang:finish_loading([Handle]),\n\
             erlang:module_loaded(target_mod_pipeline).\n"
    );

    compile(&erlc, &dir, "code_pipeline_caller", &caller_src);

    let value = drive_caller(&dir, "code_pipeline_caller");
    match &value.0 {
        Repr::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "true",
            "module_loaded must return true after finish_loading"
        ),
        _ => panic!("expected true atom, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `finish_after_on_load/2` stub: called with a valid module atom and a
/// boolean Keep flag, returns ok without raising.
#[test]
fn finish_after_on_load_stub_returns_ok() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("finish-after-on-load");

    compile(
        &erlc,
        &dir,
        "finish_after_stub_caller",
        "-module(finish_after_stub_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             ok = erlang:finish_after_on_load(some_module, true),\n\
             ok = erlang:finish_after_on_load(some_module, false),\n\
             stub_ok.\n",
    );

    let value = drive_caller(&dir, "finish_after_stub_caller");
    match &value.0 {
        Repr::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "stub_ok",
            "finish_after_on_load stub must return ok"
        ),
        _ => panic!("expected stub_ok atom, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `finish_loading/1` with an invalid handle (non-sentinel tuple) causes the
/// BIF to raise badarg, which propagates as an exception to the calling process.
#[test]
fn finish_loading_badarg_on_non_handle_list() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("finish-loading-badarg");

    compile(
        &erlc,
        &dir,
        "finish_loading_badarg_caller",
        "-module(finish_loading_badarg_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             try erlang:finish_loading([{not_a_handle, foo, <<1,2,3>>}]) of\n\
                 V -> {unexpected, V}\n\
             catch\n\
                 error:badarg -> caught_badarg\n\
             end.\n",
    );

    let value = drive_caller(&dir, "finish_loading_badarg_caller");
    match &value.0 {
        Repr::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "caught_badarg",
            "finish_loading with invalid handle must raise badarg"
        ),
        _ => panic!("expected caught_badarg atom, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
