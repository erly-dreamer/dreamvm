//! Probe: `compile:forms/2` auto-load chain verification.
//!
//! Gates `meck` (mock generation), `cover` form-patch fallback, and other
//! in-VM compilation tools.  `compile:forms/2` is pure Erlang; it requires
//! no external BIFs beyond what the standard OTP auto-load chain already
//! exercises.  The compilation pipeline auto-loads ~57 compiler modules
//! from the code path on demand.
//!
//! OTP source: `lib/compiler/src/compile.erl`, `forms/2` (line 986):
//!
//! ```erlang
//! forms(Forms, Opts) when is_list(Opts) ->
//!     do_compile({forms,Forms}, [binary|Opts++env_default_opts()]);
//! ```
//!
//! `do_compile/2` (line 1114) spawns a monitor process, runs the full pass
//! pipeline internally, and receives the `'DOWN'` message carrying the result.
//! The pass pipeline for `{forms, ...}` is (from `passes/2`, `standard_passes/0`,
//! `abstr_passes/1`, `core_passes/1`, `kernel_passes/0`, `asm_passes/0`):
//!
//!   transform_module -> lint_module -> beam_docs -> compile_directives ->
//!   expand_records -> core (v3_core) -> sys_core_bsm -> core_to_ssa
//!   (beam_core_to_ssa) -> beam_ssa_bool -> beam_ssa_share -> beam_ssa_recv ->
//!   beam_ssa_bsm -> beam_ssa_opt -> beam_ssa_throw -> beam_ssa_pre_codegen ->
//!   beam_ssa_codegen -> beam_validator_strong -> beam_a -> beam_block ->
//!   beam_jump -> beam_clean -> beam_trim -> beam_flatten -> beam_z ->
//!   beam_validator_weak -> beam_asm
//!
//! This covers 57 modules across `lib/compiler/src/`.
//!
//! ## Green-state contract
//!
//! 1. `compile:forms(Forms, [])` returns `{ok, foo, Binary}`.
//! 2. `code:load_binary(foo, "foo.beam", Binary)` returns `{module, foo}`.
//! 3. `foo:bar()` returns the integer `42`.
//!
//! The abstract form input is the minimal valid representation of:
//!
//! ```erlang
//! -module(foo).
//! -export([bar/0]).
//! bar() -> 42.
//! ```
//!
//! per the abstract format spec (`erts/doc/references/absform.md`,
//! `~/github/erlang/otp/erts/doc/references/absform.md`).
//!
//! ## Blocker history (resolved 2026-06-06)
//!
//! The probe was previously `#[ignore]`d with three hypothesised blockers.
//! The actual blocker was a single BEAM divergence in `lists:keyfind/3`:
//! DREAM raised `badarg` for non-tuple list elements, but OTP's C implementation
//! silently skips them (`erts/emulator/beam/erl_bif_lists.c:1302`, the inner
//! loop uses `if (is_tuple(term)) { ... }` with no else branch).
//!
//! `compile:outfile/3` calls `lists:keyfind(outdir, 1, Opts)` where `Opts`
//! includes the atom `binary` (prepended by `compile:forms/2` via
//! `[binary|Opts++env_default_opts()]`).  DREAM's `keyfind` hit the atom and
//! raised `badarg`; the compiler's `internal_error/3` caught it and printed
//! "*** Internal compiler error ***", returning `error` as the result.
//!
//! Fix: `crates/dreamvm-bif-lists/src/search.rs` -- the `_ => Err(badarg)`
//! arm in `keyfind/3`, `keysearch/3`, `keymember/3` is now `_ => {}` (skip).
//! Badarg still fires for improper lists (via `term_to_vec` returning `None`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// OTP install helpers
// ---------------------------------------------------------------------------

/// The `mise`-pinned OTP install root (29.0.1). Returns `None` when absent.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

// ---------------------------------------------------------------------------
// Module lowering helper (shared pattern from code_root_dir_probe.rs)
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(a.as_str()).expect("atom table cap")
    }
}

// ---------------------------------------------------------------------------
// Scheduler drive helper
// ---------------------------------------------------------------------------

/// Spin the scheduler until the entry process exits; return its exit value.
fn drive(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Term {
    for _ in 0..30_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry => return value,
            RunResult::Exception(pid, exc) if &pid == entry => {
                panic!("entry process raised: {exc:?}")
            }
            RunResult::Drained => panic!("scheduler drained without entry process exiting"),
            _ => {}
        }
    }
    panic!("entry process did not reach a terminal state in 30000 slots")
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// `compile:forms/2` auto-load chain probe.
///
/// Compiles the minimal abstract form for:
///
/// ```erlang
/// -module(foo).
/// -export([bar/0]).
/// bar() -> 42.
/// ```
///
/// via `compile:forms(Forms, [])` and verifies the `{ok, foo, Binary}` shape,
/// then loads the binary via `code:load_binary/3` and calls `foo:bar()`,
/// asserting the result is `42`.
///
/// ## Green state (2026-06-06)
///
/// The probe passes after the `lists:keyfind/3` non-tuple-skip fix landed.
/// The previous blocker was `badarg` raised by DREAM's `keyfind` when it
/// encountered the atom `binary` in the compiler opts list (OTP's C impl
/// silently skips non-tuple elements; DREAM incorrectly raised `badarg`).
/// OTP source: `erts/emulator/beam/erl_bif_lists.c:1302`.
///
/// The earlier hypothesised blockers (bit-binary repr, HAMT gaps, 57-module
/// auto-load chain) were superseded by the `keyfind` divergence: once `keyfind`
/// was fixed, the full compilation pipeline ran without hitting them.
#[test]
fn compile_forms_produces_loadable_beam_binary() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping compile_forms probe: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    let Some(erlc) = erlc_path() else {
        eprintln!("skipping compile_forms probe: erlc not found at mise OTP 29.0.1 path");
        return;
    };

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    // Build a probe wrapper module compiled by the host erlc.
    // The wrapper calls compile:forms/2 + code:load_binary/3 + foo:bar().
    //
    // The abstract form list for:
    //   -module(foo). -export([bar/0]). bar() -> 42.
    // per the OTP abstract format spec
    // (~/github/erlang/otp/erts/doc/references/absform.md):
    //
    //   [{attribute, 1, module, foo},
    //    {attribute, 2, export, [{bar, 0}]},
    //    {function, 3, bar, 0,
    //     [{clause, 3, [], [], [{integer, 3, 42}]}]}]
    //
    // This is a fixed-form literal; no meta-compilation needed.
    let tmpdir = {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "dreamvm-compile-forms-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).expect("mkdir tmpdir");
        p
    };

    let erl_src = concat!(
        "-module(compile_forms_runner).\n",
        "-export([run/0]).\n",
        "run() ->\n",
        "    Forms = [\n",
        "        {attribute, 1, module, foo},\n",
        "        {attribute, 2, export, [{bar, 0}]},\n",
        "        {function, 3, bar, 0,\n",
        "          [{clause, 3, [], [], [{integer, 3, 42}]}]}\n",
        "    ],\n",
        "    case compile:forms(Forms, []) of\n",
        "        {ok, foo, Binary} when is_binary(Binary) ->\n",
        "            case code:load_binary(foo, \"foo.beam\", Binary) of\n",
        "                {module, foo} ->\n",
        "                    Result = foo:bar(),\n",
        "                    {compile_ok, Result};\n",
        "                LoadErr ->\n",
        "                    {load_binary_error, LoadErr}\n",
        "            end;\n",
        "        CompileErr ->\n",
        "            {compile_error, CompileErr}\n",
        "    end.\n",
    );

    let erl_path = tmpdir.join("compile_forms_runner.erl");
    std::fs::write(&erl_path, erl_src).expect("write .erl source");

    let status = std::process::Command::new(&erlc)
        .arg("-o")
        .arg(&tmpdir)
        .arg(&erl_path)
        .status()
        .expect("spawn erlc");
    assert!(
        status.success(),
        "erlc compilation of compile_forms_runner.erl failed"
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());

    // Populate the code path with OTP ebins so the full compiler module
    // auto-load chain resolves at runtime.
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(tmpdir.clone());

    // Boot AC so gen_server, proc_lib, and application infrastructure are up.
    // compile:forms/2 uses spawn_monitor which needs a live process registry.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the OTP code path for the compile_forms probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    let boot = BootScript {
        name: "compile_forms_probe_boot".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
        ],
    };

    BootExecutor::new(&mut sched)
        .run(&boot)
        .expect("AC boot must succeed before compile_forms probe runs");

    // Load the probe wrapper module into the scheduler.
    let beam_bytes = std::fs::read(tmpdir.join("compile_forms_runner.beam"))
        .expect("read compile_forms_runner.beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse compile_forms_runner.beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower compile_forms_runner module");
    sched.register_module(Arc::new(module.clone()));

    // Spawn the probe entry function: compile_forms_runner:run/0.
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive(&mut sched, &entry);

    // Expected: {compile_ok, 42}
    match result.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            match elems[0].view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "compile_ok",
                    "compile:forms/2 + code:load_binary/3 + foo:bar/0 \
                     must return compile_ok; got {result:?}"
                ),
                other => panic!(
                    "expected compile_ok atom in first tuple position, got {other:?}; \
                     full result: {result:?}"
                ),
            }
            match elems[1].view() {
                ReprView::Int(42) => {} // green
                other => panic!(
                    "foo:bar/0 must return 42 but returned {other:?}; \
                     full result: {result:?}"
                ),
            }
        }
        other => panic!(
            "expected {{compile_ok, 42}} but got {other:?}; \
             full result: {result:?}"
        ),
    }

    let _ = std::fs::remove_dir_all(&tmpdir);
}

// ---------------------------------------------------------------------------
// compile:file/2 probe
// ---------------------------------------------------------------------------

/// `compile:file/2` probe: exercises the full compile pipeline including
/// `epp:parse_file/2` (which opens and reads a `.erl` source file via
/// `file:open/2` -> `file_io_server`).
///
/// This probe requires the OTP kernel (file_server_2) to be running because
/// `file:open/2` spawns a `file_io_server` process supervised by `file_server_2`.
///
/// ## Green-state contract
///
/// `compile:file(SrcPath, [{outdir, OutDir}])` on a minimal valid `.erl` source
/// returns `{ok, foo}`.  The compiled `.beam` file is written to `OutDir`.
///
/// ## Current state (2026-06-06)
///
/// `compile:forms/2` is green. `compile:file/2` adds the `epp:parse_file/2`
/// path (file I/O). This test exercises that path and documents the first
/// failure if any.
#[test]
fn compile_file_produces_beam_file() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping compile_file probe: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    let Some(erlc) = erlc_path() else {
        eprintln!("skipping compile_file probe: erlc not found at mise OTP 29.0.1 path");
        return;
    };

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    let tmpdir = {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "dreamvm-compile-file-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).expect("mkdir tmpdir");
        p
    };

    // Write a minimal .erl source file as the compile:file/2 target.
    let src_content = concat!(
        "-module(hello_world).\n",
        "-export([hello/0]).\n",
        "hello() -> ok.\n",
    );
    let src_path = tmpdir.join("hello_world.erl");
    std::fs::write(&src_path, src_content).expect("write hello_world.erl");

    // Compile a probe wrapper that calls compile:file/2 on the source path.
    // The wrapper is written in Erlang and compiled by the host erlc so we
    // can load its .beam into DREAM.
    let src_path_str = src_path.to_string_lossy().into_owned();
    let outdir_str = tmpdir.to_string_lossy().into_owned();
    let probe_src = format!(
        concat!(
            "-module(compile_file_runner).\n",
            "-export([run/0]).\n",
            "run() ->\n",
            "    SrcPath = \"{src}\",\n",
            "    OutDir = \"{outdir}\",\n",
            "    try\n",
            "        Result = compile:file(SrcPath, [{{outdir, OutDir}}]),\n",
            "        {{compile_file_result, Result}}\n",
            "    catch\n",
            "        Class:Reason:Stack ->\n",
            "            {{compile_file_caught, Class, Reason, Stack}}\n",
            "    end.\n",
        ),
        src = src_path_str,
        outdir = outdir_str,
    );
    let probe_erl = tmpdir.join("compile_file_runner.erl");
    std::fs::write(&probe_erl, &probe_src).expect("write compile_file_runner.erl");
    let status = std::process::Command::new(&erlc)
        .arg("-o")
        .arg(&tmpdir)
        .arg(&probe_erl)
        .status()
        .expect("spawn erlc for compile_file_runner");
    assert!(
        status.success(),
        "erlc compilation of compile_file_runner.erl failed"
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(tmpdir.clone());

    // Boot kernel (file_server_2 needed for file:open/2 -> file_io_server).
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on OTP code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    let boot = BootScript {
        name: "compile_file_probe_boot".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
            // Start the full kernel application so file_server_2 is running.
            // compile:file/2 uses epp:parse_file/2 -> file:open/2 -> file_server_2.
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
        ],
    };
    BootExecutor::new(&mut sched).run(&boot).expect(
        "AC boot (including kernel ensure_all_started) must succeed before compile_file probe runs",
    );

    let beam_bytes = std::fs::read(tmpdir.join("compile_file_runner.beam"))
        .expect("read compile_file_runner.beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse compile_file_runner.beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower compile_file_runner module");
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

    // Drive with many slots and drain tolerance (file I/O parks processes).
    let result = drive_with_drains(&mut sched, &entry, 2_000_000, 100);

    eprintln!("compile_file probe result: {result:?}");

    // Assert green state: {compile_file_result, {ok, hello_world}}.
    match result.view() {
        ReprView::Tuple(elems)
            if elems.len() == 2
                && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "compile_file_result") =>
        {
            match elems[1].view() {
                ReprView::Tuple(inner) if inner.len() == 2 => {
                    assert!(
                        matches!(inner[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                        "compile:file/2 must return {{ok, hello_world}}; got {:?}",
                        elems[1]
                    );
                    assert!(
                        matches!(inner[1].view(), ReprView::Atom(a) if a.atom().as_str() == "hello_world"),
                        "compile:file/2 must return {{ok, hello_world}}; got {:?}",
                        elems[1]
                    );
                }
                other => panic!(
                    "compile:file/2 inner result wrong shape; got {other:?}; \
                     full result: {result:?}"
                ),
            }
        }
        other => panic!(
            "compile_file probe returned unexpected shape: {other:?}; \
             full result: {result:?}"
        ),
    }

    // Verify the .beam was written to disk.
    let beam_out = tmpdir.join("hello_world.beam");
    assert!(
        beam_out.exists(),
        "compile:file/2 must produce hello_world.beam"
    );

    let _ = std::fs::remove_dir_all(&tmpdir);
}

/// Drive the scheduler until `entry` exits; tolerates drains (parked processes).
///
/// `max_slots` is the maximum number of scheduler slots to run before giving up.
/// `max_drains` is the maximum number of consecutive drains (all processes parked)
/// before concluding a deadlock.
fn drive_with_drains(
    sched: &mut Scheduler,
    entry: &erly_symbols::Pid,
    max_slots: u64,
    max_drains: u64,
) -> Term {
    let mut consecutive_drains = 0u64;
    for _ in 0..max_slots {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => return value,
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                panic!("entry exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                panic!("entry raised exception: {exc:?}")
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > max_drains {
                    panic!(
                        "scheduler drained {consecutive_drains} times consecutively \
                         without entry process completing (deadlock)"
                    );
                }
            }
            _ => {
                consecutive_drains = 0;
            }
        }
    }
    panic!("entry process did not complete in {max_slots} scheduler slots")
}
