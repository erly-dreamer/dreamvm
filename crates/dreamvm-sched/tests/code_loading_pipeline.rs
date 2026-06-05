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

/// `code:root_dir/0` returns a non-empty charlist.
///
/// We cannot assert an exact path (it varies by machine and install), but
/// the result must be a non-empty charlist -- not an error tuple, not an atom.
/// The test also verifies that `code:lib_dir/0` is root_dir ++ "/lib".
#[test]
fn code_root_dir_and_lib_dir_return_strings() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
        return;
    };
    let dir = unique_tmpdir("root-dir");

    compile(
        &erlc,
        &dir,
        "root_dir_caller",
        "-module(root_dir_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Root = code:root_dir(),\n\
             Lib  = code:lib_dir(),\n\
             %% Root must be a non-empty list (charlist) and Lib = Root ++ \"/lib\".\n\
             true = is_list(Root),\n\
             true = length(Root) > 0,\n\
             true = is_list(Lib),\n\
             true = Lib =:= Root ++ \"/lib\",\n\
             ok.\n",
    );

    let value = drive_caller(&dir, "root_dir_caller");
    match &value.0 {
        Repr::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "ok",
            "code:root_dir/0 and code:lib_dir/0 must return non-empty charlists"
        ),
        _ => panic!("expected ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `code:load_binary/3` loads a module from an in-memory binary.
///
/// The caller compiles a target module, reads its BEAM bytes, then calls
/// `code:load_binary/3` to load it. After the call, `code:is_loaded/1`
/// must return `{file, _}` (truthy) for that module.
#[test]
fn code_load_binary_loads_module_from_bytes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
        return;
    };
    let dir = unique_tmpdir("load-binary");

    compile(
        &erlc,
        &dir,
        "lb_target",
        "-module(lb_target).\n\
         -export([ping/0]).\n\
         ping() -> pong.\n",
    );

    let target_bytes = std::fs::read(dir.join("lb_target.beam")).expect("read target .beam");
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
        "-module(lb_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Bytes = <<{byte_list}>>,\n\
             {{module, lb_target}} = code:load_binary(lb_target, \"lb_target.beam\", Bytes),\n\
             {{file, _}} = code:is_loaded(lb_target),\n\
             loaded_ok.\n"
    );
    compile(&erlc, &dir, "lb_caller", &caller_src);

    let value = drive_caller(&dir, "lb_caller");
    match &value.0 {
        Repr::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "loaded_ok",
            "code:load_binary/3 must load the module and make is_loaded return {{file,_}}"
        ),
        _ => panic!("expected loaded_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `code:load_binary/3`, `code:soft_purge/1`, `erlang:check_old_code/1` lifecycle.
///
/// After `code:load_binary/3` installs a module:
///   1. `erlang:check_old_code/1` -> `false` (no old gen yet).
///   2. `code:load_binary/3` again to upgrade it (curr -> old).
///   3. `erlang:check_old_code/1` -> `true` (old gen present).
///   4. `code:soft_purge/1` -> `true` (no processes in old code).
///   5. `erlang:check_old_code/1` -> `false` (old gen cleared).
///
/// This exercises the two-version model round-trip from Erlang.
#[test]
fn code_soft_purge_and_check_old_code_lifecycle() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
        return;
    };
    let dir = unique_tmpdir("purge-lifecycle");

    // v1 of the target module.
    compile(
        &erlc,
        &dir,
        "purge_target",
        "-module(purge_target).\n\
         -export([version/0]).\n\
         version() -> v1.\n",
    );
    let v1_bytes = std::fs::read(dir.join("purge_target.beam")).expect("read v1");

    // v2 of the same module (same name, different export body).
    compile(
        &erlc,
        &dir,
        "purge_target",
        "-module(purge_target).\n\
         -export([version/0]).\n\
         version() -> v2.\n",
    );
    let v2_bytes = std::fs::read(dir.join("purge_target.beam")).expect("read v2");

    let v1_list: String = v1_bytes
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
    let v2_list: String = v2_bytes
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
        "-module(purge_lifecycle_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             V1 = <<{v1_list}>>,\n\
             V2 = <<{v2_list}>>,\n\
             %% Load v1.\n\
             {{module, purge_target}} = code:load_binary(purge_target, \"purge_target.beam\", V1),\n\
             false = erlang:check_old_code(purge_target),\n\
             %% Load v2: v1 -> old, v2 -> curr.\n\
             {{module, purge_target}} = code:load_binary(purge_target, \"purge_target.beam\", V2),\n\
             true  = erlang:check_old_code(purge_target),\n\
             %% Soft purge the old (v1) generation.\n\
             true  = code:soft_purge(purge_target),\n\
             false = erlang:check_old_code(purge_target),\n\
             lifecycle_ok.\n"
    );
    compile(&erlc, &dir, "purge_lifecycle_caller", &caller_src);

    let value = drive_caller(&dir, "purge_lifecycle_caller");
    match &value.0 {
        Repr::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "lifecycle_ok",
            "two-version lifecycle (load -> upgrade -> check_old -> soft_purge) must work"
        ),
        _ => panic!("expected lifecycle_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `code:atomic_load/1` commits a list of modules atomically.
///
/// Loads two independent modules as a batch. Both should be visible via
/// `code:is_loaded/1` after the call returns `ok`.
#[test]
fn code_atomic_load_commits_batch() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-load");

    compile(
        &erlc,
        &dir,
        "al_mod_a",
        "-module(al_mod_a).\n\
         -export([hello/0]).\n\
         hello() -> a.\n",
    );
    compile(
        &erlc,
        &dir,
        "al_mod_b",
        "-module(al_mod_b).\n\
         -export([hello/0]).\n\
         hello() -> b.\n",
    );

    let a_bytes = std::fs::read(dir.join("al_mod_a.beam")).expect("read al_mod_a");
    let b_bytes = std::fs::read(dir.join("al_mod_b.beam")).expect("read al_mod_b");

    let a_list: String = a_bytes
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
    let b_list: String = b_bytes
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
        "-module(al_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             BA = <<{a_list}>>,\n\
             BB = <<{b_list}>>,\n\
             ok = code:atomic_load([{{al_mod_a, \"al_mod_a.beam\", BA}},\n\
                                     {{al_mod_b, \"al_mod_b.beam\", BB}}]),\n\
             {{file, _}} = code:is_loaded(al_mod_a),\n\
             {{file, _}} = code:is_loaded(al_mod_b),\n\
             atomic_ok.\n"
    );
    compile(&erlc, &dir, "al_caller", &caller_src);

    let value = drive_caller(&dir, "al_caller");
    match &value.0 {
        Repr::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "atomic_ok",
            "code:atomic_load/1 must commit all modules and make them is_loaded"
        ),
        _ => panic!("expected atomic_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
