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
//! ## Blocker analysis
//!
//! ### Blocker 1: bit-binary repr (`Repr::BitString`)
//!
//! The compiler uses binary comprehensions and bit-string construction in
//! `beam_asm.erl` (e.g., for building the BEAM chunk headers).
//! `beam_asm:assemble_module/2` constructs chunks as binaries.  DREAM's
//! `Repr::BitString` is not yet implemented; bit-string construction
//! raises `UnsupportedInstruction(bs_put_binary / bs_init_writable)` or
//! similar before the asm pass completes.
//!
//! OTP source: `lib/compiler/src/beam_asm.erl`.
//!
//! ### Blocker 2: HAMT map operations in the SSA passes
//!
//! `beam_ssa_opt.erl` and `beam_ssa.erl` use Erlang maps heavily as
//! association tables during optimization.  DREAM's HAMT map implementation
//! (`Repr::Map`) is incomplete: `maps:merge/2`, `maps:filter/2`, and
//! `maps:fold/3` are missing or partial.  These surface as `badarg` during
//! the SSA optimization pass.
//!
//! OTP source: `lib/compiler/src/beam_ssa_opt.erl`.
//!
//! ### Blocker 3: `spawn_monitor` + `receive` inside `do_compile`
//!
//! `do_compile/2` (line 1114 in `compile.erl`) wraps the compilation in
//! `spawn_monitor(fun() -> exit(IntFun()) end)` and blocks on a `receive`
//! for the `'DOWN'` message.  DREAM's `spawn_monitor/1` is wired but the
//! `{'DOWN', Ref, process, Pid, Rep}` monitor delivery path from a terminating
//! process needs to propagate through the scheduler loop at the call site.
//! If that delivery is incomplete the `receive` in `do_compile` will never
//! fire, causing the compiler process to block indefinitely.
//!
//! OTP source: `lib/compiler/src/compile.erl`, `do_compile/2` (line 1125).
//!
//! ### Blocker 4: compiler module auto-load chain (~30 modules)
//!
//! `v3_core`, `beam_core_to_ssa`, `beam_ssa_opt`, `beam_ssa_pre_codegen`,
//! `beam_ssa_codegen`, `beam_asm`, and their transitive dependencies
//! (including `cerl`, `cerl_trees`, `beam_ssa`, `beam_types`,
//! `beam_call_types`, `beam_validator`, `core_lib`, `rec_env`, etc.) each
//! trigger `ensure_module_loaded` on first call.  If any module in this
//! chain contains an opcode DREAM does not yet handle, it surfaces as
//! `UnsupportedInstruction` during that module's on-load.
//!
//! The full set of compiler ebin modules (57 in OTP 29.0.1):
//! beam_a, beam_asm, beam_block, beam_bounds, beam_call_types, beam_clean,
//! beam_core_to_ssa, beam_dict, beam_disasm, beam_doc, beam_flatten,
//! beam_jump, beam_listing, beam_ssa, beam_ssa_alias, beam_ssa_bc_size,
//! beam_ssa_bool, beam_ssa_bsm, beam_ssa_check, beam_ssa_codegen,
//! beam_ssa_dead, beam_ssa_destructive_update, beam_ssa_lint, beam_ssa_opt,
//! beam_ssa_pp, beam_ssa_pre_codegen, beam_ssa_recv, beam_ssa_share,
//! beam_ssa_ss, beam_ssa_throw, beam_ssa_type, beam_trim, beam_types,
//! beam_utils, beam_validator, beam_z, cerl, cerl_clauses, cerl_inline,
//! cerl_trees, compile, core_lib, core_lint, core_pp, core_scan, erl_bifs,
//! rec_env, sys_core_alias, sys_core_bsm, sys_core_fold,
//! sys_core_fold_lists, sys_core_inline, sys_core_prepare, sys_coverage,
//! sys_messages, sys_pre_attributes, v3_core.
//!
//! ## Backlog entry
//!
//! Tracked in `docs/process/backlog.md` under the Tools / In-VM compiler
//! section:
//! > `compile:forms/2` auto-load chain -- gates `meck` (mock generation)
//! > and `cover` form-patch fallback. Compiler is pure Erlang; blockers are
//! > bit-binary repr + HAMT maps + ~30 compiler module auto-load chain.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{Repr, Term};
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
/// ## Why ignored
///
/// Three blockers prevent a green result against the current substrate:
///
/// 1. **Bit-binary repr** (`Repr::BitString`): `beam_asm.erl` builds BEAM
///    chunk headers as binaries.  DREAM does not yet implement bit-string
///    construction opcodes (`bs_put_binary`, `bs_init_writable`), so the asm
///    pass raises `UnsupportedInstruction`.
///    OTP source: `lib/compiler/src/beam_asm.erl`.
///
/// 2. **Incomplete HAMT map BIFs**: `beam_ssa_opt.erl` and `beam_ssa.erl`
///    use `maps:merge/2`, `maps:filter/2`, `maps:fold/3` during optimization.
///    Missing implementations surface as `badarg` in the SSA pass.
///    OTP source: `lib/compiler/src/beam_ssa_opt.erl`.
///
/// 3. **Compiler module auto-load chain** (~57 modules): each compiler pass
///    triggers `ensure_module_loaded` on first use.  Any unsupported opcode in
///    the chain's on-load raises `UnsupportedInstruction` before the pass runs.
///    OTP source: `lib/compiler/src/compile.erl`, `passes/2` (line 1527).
///
/// Drop `#[ignore]` when `just preflight` is green with all three gaps fixed.
#[test]
#[ignore = "compile:forms/2 blocked by: (1) bit-binary repr -- beam_asm.erl \
            builds BEAM chunks as binaries, bs_put_binary/bs_init_writable not \
            yet implemented (lib/compiler/src/beam_asm.erl); \
            (2) incomplete HAMT map BIFs -- beam_ssa_opt.erl uses \
            maps:merge/2, maps:filter/2, maps:fold/3 which are missing \
            (lib/compiler/src/beam_ssa_opt.erl); \
            (3) compiler module auto-load chain (~57 modules) -- any \
            unsupported opcode in v3_core / beam_core_to_ssa / beam_ssa_opt / \
            beam_asm / etc. surfaces as UnsupportedInstruction during on-load \
            (lib/compiler/src/compile.erl, passes/2 line 1527). \
            Un-ignore when just preflight is green with all three gaps closed."]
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
    let kernel_keys = kernel_app_keys_from_code_path(sched.code_path(), &atoms)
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
    match &result.0 {
        Repr::Tuple(elems) if elems.len() == 2 => {
            match &elems[0].0 {
                Repr::Atom(a) => assert_eq!(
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
            match &elems[1].0 {
                Repr::Int(42) => {} // green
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
