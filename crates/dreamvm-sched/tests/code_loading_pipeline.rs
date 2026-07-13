//! End-to-end proof of the code-loading pipeline BIFs:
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
//!   3. yield the running process so finish executes in a later scheduler slot
//!   4. `erlang:finish_loading([Handle])` -> ok
//!   5. `erlang:module_loaded(Mod)` -> true (verify the module landed)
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
use dreamvm_term::{ReprView, Term};

dreamvm_nif::inventory::submit! {
    dreamvm_nif::imports::BeamImportRegistration {
        module: "strict_reload_target",
        function: "required",
        arity: 0,
        inline: false,
    }
}

dreamvm_nif::inventory::submit! {
    dreamvm_nif::imports::BeamImportRegistration {
        module: "strict_ensure_target",
        function: "required",
        arity: 0,
        inline: false,
    }
}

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
    drive_caller_with(dir, caller, |_| {})
}

fn drive_caller_with(dir: &Path, caller: &str, configure: impl FnOnce(&mut Scheduler)) -> Term {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    configure(&mut sched);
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

#[test]
fn strict_load_binary_rejection_keeps_the_good_generation_everywhere() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("strict-load-binary");

    compile(
        &erlc,
        &dir,
        "strict_reload_target",
        "-module(strict_reload_target).\n\
         -export([required/0, version/0]).\n\
         required() -> ok.\n\
         version() -> good.\n",
    );
    let good = std::fs::read(dir.join("strict_reload_target.beam")).expect("read good beam");
    compile(
        &erlc,
        &dir,
        "strict_reload_target",
        "-module(strict_reload_target).\n\
         -export([version/0]).\n\
         version() -> bad.\n",
    );
    let bad = std::fs::read(dir.join("strict_reload_target.beam")).expect("read bad beam");
    let binary = |bytes: &[u8]| {
        bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",")
    };
    let caller_src = format!(
        "-module(strict_reload_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Good = <<{}>>,\n\
             Bad = <<{}>>,\n\
             {{module, strict_reload_target}} =\n\
                 code:load_binary(strict_reload_target, good, Good),\n\
             Rejected = code:load_binary(strict_reload_target, bad, Bad),\n\
             {{Rejected, strict_reload_target:version(),\n\
               erlang:check_old_code(strict_reload_target)}}.\n",
        binary(&good),
        binary(&bad),
    );
    compile(&erlc, &dir, "strict_reload_caller", &caller_src);

    let value = drive_caller_with(&dir, "strict_reload_caller", |sched| {
        sched.native_import_state().set_strict_imports(true);
    });
    let expected = Term::tuple(vec![
        Term::tuple(vec![
            Term::atom(erly_symbols::Atom::known("error")),
            Term::tuple(vec![
                Term::atom(erly_symbols::Atom::known("native_imports")),
                Term::cons(
                    Term::tuple(vec![
                        Term::atom(erly_symbols::Atom::known("strict_reload_target")),
                        Term::atom(erly_symbols::Atom::known("required")),
                        Term::int(0),
                    ]),
                    Term::nil(),
                ),
            ]),
        ]),
        Term::atom(erly_symbols::Atom::known("good")),
        Term::atom(erly_symbols::Atom::known("false")),
    ]);
    assert_eq!(value, expected);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn strict_ensure_loaded_rejection_removes_the_candidate_from_every_registry() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("strict-ensure-loaded");
    compile(
        &erlc,
        &dir,
        "strict_ensure_target",
        "-module(strict_ensure_target).\n\
         -export([wrong/0]).\n\
         wrong() -> bad.\n",
    );
    compile(
        &erlc,
        &dir,
        "strict_ensure_caller",
        "-module(strict_ensure_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Rejected = code:ensure_loaded(strict_ensure_target),\n\
             {Rejected, erlang:module_loaded(strict_ensure_target)}.\n",
    );

    let value = drive_caller_with(&dir, "strict_ensure_caller", |sched| {
        sched.native_import_state().set_strict_imports(true);
    });
    let expected = Term::tuple(vec![
        Term::tuple(vec![
            Term::atom(erly_symbols::Atom::known("error")),
            Term::tuple(vec![
                Term::atom(erly_symbols::Atom::known("native_imports")),
                Term::cons(
                    Term::tuple(vec![
                        Term::atom(erly_symbols::Atom::known("strict_ensure_target")),
                        Term::atom(erly_symbols::Atom::known("required")),
                        Term::int(0),
                    ]),
                    Term::nil(),
                ),
            ]),
        ]),
        Term::atom(erly_symbols::Atom::known("false")),
    ]);
    assert_eq!(value, expected);

    let _ = std::fs::remove_dir_all(&dir);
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
             _ = erlang:yield(),\n\
             ok = erlang:finish_loading([Handle]),\n\
             erlang:module_loaded(target_mod_pipeline).\n"
    );

    compile(&erlc, &dir, "code_pipeline_caller", &caller_src);

    let value = drive_caller(&dir, "code_pipeline_caller");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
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
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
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
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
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
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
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
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "loaded_ok",
            "code:load_binary/3 must load the module and make is_loaded return {{file,_}}"
        ),
        _ => panic!("expected loaded_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `code:load_binary/3` with an *atom* `Filename` preserves the atom verbatim.
///
/// OTP's `loaded_filename()` type is `file:filename() | 'cover_compiled' |
/// 'preloaded'` (`lib/kernel/src/code_server.erl:55`). When the filename
/// argument is an atom (the `cover` tool loads instrumented modules via
/// `code:load_binary(Mod, cover_compiled, Bin)` -- `lib/tools/src/cover.erl`
/// `?TAG` = the atom `cover_compiled`), `code:which/1` and `code:is_loaded/1`
/// must report that *atom* unchanged, NOT a charlist string of its name.
///
/// `cover` relies on this exact round-trip: `get_compiled_still_loaded`
/// (`cover.erl`) filters on `code:which(Module) =:= cover_compiled`. If DREAM
/// coerces the atom to a string, every cover-compiled module is filtered out of
/// `cover:modules/0` and `cover:is_compiled/1` returns `false`, breaking the
/// whole tool. Differential-verified on OTP 29.0.1:
///   `code:which(M)` => `cover_compiled` (atom)
///   `code:is_loaded(M)` => `{file, cover_compiled}`
#[test]
fn code_load_binary_atom_filename_round_trips_verbatim() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("load-binary-atom");

    compile(
        &erlc,
        &dir,
        "lba_target",
        "-module(lba_target).\n\
         -export([ping/0]).\n\
         ping() -> pong.\n",
    );

    let target_bytes = std::fs::read(dir.join("lba_target.beam")).expect("read target .beam");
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

    // Load with the *atom* `cover_compiled` as the filename (exactly what the
    // `cover` tool does), then assert which/is_loaded report the atom verbatim.
    let caller_src = format!(
        "-module(lba_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Bytes = <<{byte_list}>>,\n\
             {{module, lba_target}} =\n\
                 code:load_binary(lba_target, cover_compiled, Bytes),\n\
             cover_compiled = code:which(lba_target),\n\
             {{file, cover_compiled}} = code:is_loaded(lba_target),\n\
             atom_ok.\n"
    );
    compile(&erlc, &dir, "lba_caller", &caller_src);

    let value = drive_caller(&dir, "lba_caller");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "atom_ok",
            "code:load_binary/3 with an atom filename must make which/is_loaded \
             report the atom verbatim (cover relies on this)"
        ),
        _ => panic!("expected atom_ok, got {value:?}"),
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
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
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
             a = al_mod_a:hello(),\n\
             b = al_mod_b:hello(),\n\
             atomic_ok.\n"
    );
    compile(&erlc, &dir, "al_caller", &caller_src);

    let value = drive_caller(&dir, "al_caller");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "atomic_ok",
            "code:atomic_load/1 must commit all modules and make them is_loaded"
        ),
        _ => panic!("expected atomic_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A failing entry poisons the whole batch: the good module must NOT be
/// committed. Real OTP 29: `code:atomic_load([good, {bad, F, <<"garbage">>}])`
/// returns `{error,[{bad,badfile}]}` (only the failing entry listed) and
/// `code:is_loaded(good)` stays `false`.
#[test]
fn code_atomic_load_partial_failure_commits_nothing() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-partial");

    compile(
        &erlc,
        &dir,
        "al_pf_good",
        "-module(al_pf_good).\n\
         -export([hello/0]).\n\
         hello() -> good.\n",
    );

    // The good module loads by atom from the code path (`dir` is on it);
    // the bad entry supplies a binary that is not a BEAM file.
    compile(
        &erlc,
        &dir,
        "al_pf_caller",
        "-module(al_pf_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Garbage = <<\"this is not a beam file\">>,\n\
             {error, [{al_pf_bad, badfile}]} =\n\
                 code:atomic_load([al_pf_good, {al_pf_bad, \"x.beam\", Garbage}]),\n\
             false = code:is_loaded(al_pf_good),\n\
             partial_ok.\n",
    );

    let value = drive_caller(&dir, "al_pf_caller");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "partial_ok",
            "a failing entry must poison the batch; nothing committed"
        ),
        _ => panic!("expected partial_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A module listed twice is rejected. Real OTP 29:
/// `code:atomic_load([m, m])` returns `{error,[{m,duplicated}]}` (one
/// entry, not two) and loads nothing.
#[test]
fn code_atomic_load_rejects_duplicated_module() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-dup");

    compile(
        &erlc,
        &dir,
        "al_dup_mod",
        "-module(al_dup_mod).\n\
         -export([hello/0]).\n\
         hello() -> dup.\n",
    );
    compile(
        &erlc,
        &dir,
        "al_dup_caller",
        "-module(al_dup_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             {error, [{al_dup_mod, duplicated}]} =\n\
                 code:atomic_load([al_dup_mod, al_dup_mod]),\n\
             false = code:is_loaded(al_dup_mod),\n\
             dup_ok.\n",
    );

    let value = drive_caller(&dir, "al_dup_caller");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "dup_ok",
            "a duplicated module must reject the batch with reason `duplicated`"
        ),
        _ => panic!("expected dup_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A module that still has old code rejects the batch with `not_purged`,
/// and the sibling good entry is NOT committed. Real OTP 29 (probed via
/// load v1 -> load v2 -> atomic_load v3): `{error,[{m,not_purged}]}` and
/// the sibling stays unloaded.
#[test]
fn code_atomic_load_rejects_not_purged_and_commits_nothing() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-notpurged");

    // Three versions of the same module, compiled from per-version subdirs
    // (erlc requires module name == file name).
    for (ver, body) in [("v1", "one"), ("v2", "two"), ("v3", "three")] {
        let subdir = dir.join(ver);
        std::fs::create_dir_all(&subdir).expect("mkdir version dir");
        compile(
            &erlc,
            &subdir,
            "al_np_mod",
            &format!(
                "-module(al_np_mod).\n\
                 -export([hello/0]).\n\
                 hello() -> {body}.\n"
            ),
        );
    }
    compile(
        &erlc,
        &dir,
        "al_np_good",
        "-module(al_np_good).\n\
         -export([hello/0]).\n\
         hello() -> good.\n",
    );

    let read_version = |ver: &str| -> String {
        let bytes = std::fs::read(dir.join(ver).join("al_np_mod.beam")).expect("read version");
        bytes
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if i == 0 {
                    b.to_string()
                } else {
                    format!(",{b}")
                }
            })
            .collect()
    };
    let v1 = read_version("v1");
    let v2 = read_version("v2");
    let v3 = read_version("v3");

    let caller_src = format!(
        "-module(al_np_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             B1 = <<{v1}>>,\n\
             B2 = <<{v2}>>,\n\
             B3 = <<{v3}>>,\n\
             {{module, al_np_mod}} = code:load_binary(al_np_mod, \"al_np_mod.beam\", B1),\n\
             {{module, al_np_mod}} = code:load_binary(al_np_mod, \"al_np_mod.beam\", B2),\n\
             {{error, [{{al_np_mod, not_purged}}]}} =\n\
                 code:atomic_load([{{al_np_mod, \"al_np_mod.beam\", B3}}, al_np_good]),\n\
             false = code:is_loaded(al_np_good),\n\
             np_ok.\n"
    );
    compile(&erlc, &dir, "al_np_caller", &caller_src);

    let value = drive_caller(&dir, "al_np_caller");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "np_ok",
            "old code must reject the batch with `not_purged`, committing nothing"
        ),
        _ => panic!("expected np_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A module with an `-on_load` function is rejected. Real OTP 29:
/// `{error,[{m,on_load_not_allowed}]}`.
#[test]
fn code_atomic_load_rejects_on_load_module() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-onload");

    compile(
        &erlc,
        &dir,
        "al_onload_mod",
        "-module(al_onload_mod).\n\
         -export([hello/0]).\n\
         -on_load(init/0).\n\
         init() -> ok.\n\
         hello() -> onload.\n",
    );
    compile(
        &erlc,
        &dir,
        "al_onload_caller",
        "-module(al_onload_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             {error, [{al_onload_mod, on_load_not_allowed}]} =\n\
                 code:atomic_load([al_onload_mod]),\n\
             false = code:is_loaded(al_onload_mod),\n\
             onload_ok.\n",
    );

    let value = drive_caller(&dir, "al_onload_caller");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "onload_ok",
            "an -on_load module must reject the batch with `on_load_not_allowed`"
        ),
        _ => panic!("expected onload_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// The error families are short-circuiting stages, and `duplicated`
/// (stage 1, checked over the raw input names BEFORE any loading) wins
/// over `badfile` (stage 2). Real OTP 29:
/// `[good, good, {bad, F, <<"garbage">>}]` -> `{error,[{good,duplicated}]}`
/// -- the badfile entry is not reported, and nothing is loaded.
#[test]
fn code_atomic_load_duplicated_wins_over_badfile() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-dup-vs-badfile");

    compile(
        &erlc,
        &dir,
        "al_dvb_mod",
        "-module(al_dvb_mod).\n\
         -export([hello/0]).\n\
         hello() -> dvb.\n",
    );
    compile(
        &erlc,
        &dir,
        "al_dvb_caller",
        "-module(al_dvb_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Garbage = <<\"not a beam\">>,\n\
             {error, [{al_dvb_mod, duplicated}]} =\n\
                 code:atomic_load([al_dvb_mod, al_dvb_mod,\n\
                                   {al_dvb_bad, \"x.beam\", Garbage}]),\n\
             false = code:is_loaded(al_dvb_mod),\n\
             dvb_ok.\n",
    );

    let value = drive_caller(&dir, "al_dvb_caller");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "dvb_ok"),
        _ => panic!("expected dvb_ok, got {value:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `duplicated` is detected before file resolution: a module that does
/// not even exist on the code path still reports `duplicated`, not
/// `nofile`. Real OTP 29: `[missing, missing]` ->
/// `{error,[{missing,duplicated}]}`.
#[test]
fn code_atomic_load_duplicated_wins_over_nofile() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-dup-missing");

    compile(
        &erlc,
        &dir,
        "al_dm_caller",
        "-module(al_dm_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             {error, [{al_no_such_mod, duplicated}]} =\n\
                 code:atomic_load([al_no_such_mod, al_no_such_mod]),\n\
             dm_ok.\n",
    );

    let value = drive_caller(&dir, "al_dm_caller");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "dm_ok"),
        _ => panic!("expected dm_ok, got {value:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// n occurrences of a module yield n-1 `duplicated` entries. Real
/// OTP 29: `[m, m, m]` -> `{error,[{m,duplicated},{m,duplicated}]}`.
#[test]
fn code_atomic_load_triple_duplicate_yields_two_entries() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-triple-dup");

    compile(
        &erlc,
        &dir,
        "al_td_caller",
        "-module(al_td_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             {error, [{al_td_mod, duplicated}, {al_td_mod, duplicated}]} =\n\
                 code:atomic_load([al_td_mod, al_td_mod, al_td_mod]),\n\
             td_ok.\n",
    );

    let value = drive_caller(&dir, "al_td_caller");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "td_ok"),
        _ => panic!("expected td_ok, got {value:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `badfile` (stage 2) suppresses `on_load_not_allowed` (stage 3). Real
/// OTP 29: `[onload_mod, {bad, F, <<"garbage">>}]` ->
/// `{error,[{bad,badfile}]}` only.
#[test]
fn code_atomic_load_badfile_wins_over_on_load() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-badfile-vs-onload");

    compile(
        &erlc,
        &dir,
        "al_bvo_onload",
        "-module(al_bvo_onload).\n\
         -export([hello/0]).\n\
         -on_load(init/0).\n\
         init() -> ok.\n\
         hello() -> onload.\n",
    );
    compile(
        &erlc,
        &dir,
        "al_bvo_caller",
        "-module(al_bvo_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Garbage = <<\"not a beam\">>,\n\
             {error, [{al_bvo_bad, badfile}]} =\n\
                 code:atomic_load([al_bvo_onload,\n\
                                   {al_bvo_bad, \"x.beam\", Garbage}]),\n\
             bvo_ok.\n",
    );

    let value = drive_caller(&dir, "al_bvo_caller");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "bvo_ok"),
        _ => panic!("expected bvo_ok, got {value:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Binary-form errors precede atom-form errors regardless of input
/// order (OTP's `load_bins` runs before `load_mods`; `Error0 ++
/// Error1`). Real OTP 29: `[missing, {bad, F, G}]` ->
/// `{error,[{bad,badfile},{missing,nofile}]}`.
#[test]
fn code_atomic_load_binary_form_errors_precede_atom_form() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-err-order");

    compile(
        &erlc,
        &dir,
        "al_eo_caller",
        "-module(al_eo_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Garbage = <<\"not a beam\">>,\n\
             {error, [{al_eo_bad, badfile}, {al_eo_missing, nofile}]} =\n\
                 code:atomic_load([al_eo_missing,\n\
                                   {al_eo_bad, \"x.beam\", Garbage}]),\n\
             eo_ok.\n",
    );

    let value = drive_caller(&dir, "al_eo_caller");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "eo_ok"),
        _ => panic!("expected eo_ok, got {value:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A malformed ELEMENT (not just a non-list argument) raises
/// function_clause: `partition_load/3` checks every entry's shape
/// before any other family. Real OTP 29: a tuple with a non-atom
/// module, or a binary (non-list) filename, both raise.
#[test]
fn code_atomic_load_malformed_element_raises_function_clause() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-bad-element");

    compile(
        &erlc,
        &dir,
        "al_be_caller",
        "-module(al_be_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Bin = <<\"x\">>,\n\
             A = try code:atomic_load([{1, \"f.beam\", Bin}]) of\n\
                     R1 -> {unexpected, R1}\n\
                 catch error:function_clause -> fc1\n\
                 end,\n\
             B = try code:atomic_load([{al_be_m, <<\"f.beam\">>, Bin}]) of\n\
                     R2 -> {unexpected, R2}\n\
                 catch error:function_clause -> fc2\n\
                 end,\n\
             {A, B}.\n",
    );

    let value = drive_caller(&dir, "al_be_caller");
    match value.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => match (elems[0].view(), elems[1].view()) {
            (ReprView::Atom(a), ReprView::Atom(b)) => {
                assert_eq!(a.atom().as_str(), "fc1", "non-atom module must raise");
                assert_eq!(b.atom().as_str(), "fc2", "binary filename must raise");
            }
            _ => panic!("expected {{fc1, fc2}}, got {value:?}"),
        },
        _ => panic!("expected {{fc1, fc2}}, got {value:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A non-list argument raises `error:function_clause` (OTP:
/// `atomic_load/1`'s `badarg` arm calls `error(function_clause, [Modules])`)
/// -- it does NOT return an `{error, ...}` tuple.
#[test]
fn code_atomic_load_non_list_raises_function_clause() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-nonlist");

    compile(
        &erlc,
        &dir,
        "al_nonlist_caller",
        "-module(al_nonlist_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             try code:atomic_load(not_a_list) of\n\
                 R -> {unexpected_return, R}\n\
             catch\n\
                 error:function_clause -> fc_ok\n\
             end.\n",
    );

    let value = drive_caller(&dir, "al_nonlist_caller");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "fc_ok",
            "a non-list argument must raise function_clause, not return a tuple"
        ),
        _ => panic!("expected fc_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
