//! Regression: the leaf-JIT cache MUST be invalidated on a hot code reload.
//!
//! BEAM-compat (`docs/stewardship/beam-compatibility.md`): OTP hot code loading
//! guarantees the NEXT call to a module after `code:load_binary/3` runs the NEW
//! code. DREAM's per-thread `JitCache` is keyed by module NAME (the wrapped
//! `AtomIndex` `Eq`/`Hash` are generation-insensitive by design), so before the
//! `code_load_epoch` invalidation substrate a JIT-compiled hot leaf kept
//! executing its STALE compiled body across a reload -- a silent wrong-answer,
//! exactly the class of divergence BEAM-compat forbids.
//!
//! The scenario is a real `.beam` reload (ADR 0008 fixture discipline, compiled
//! against the mise-pinned OTP 29.0.1):
//!
//!   1. `hot_reload_target:val/0` returns 1; a driver warms it past the JIT
//!      hotness threshold so the leaf is compiled + cached.
//!   2. `code:load_binary/3` installs a NEW `hot_reload_target` whose `val/0`
//!      returns 2.
//!   3. The next `hot_reload_target:val/0` MUST return 2 (the new code).
//!
//! Runs in two configurations:
//!   * default (interpreter only): proves the harness/scenario is sound -- the
//!     interpreter always resolves the freshly-spliced `module_table`, so the
//!     reload is observed. Green before and after the fix.
//!   * `--features unsafe-jit`: registers the real Cranelift leaf-JIT hook. This
//!     is the configuration that RED-lined on main (the stale JIT body returned
//!     1) and is GREEN once the cache is invalidated on the code-load epoch bump.
//!
//! Skips gracefully when the pinned OTP toolchain is absent.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::{ReprView, Term};

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation failed for {name}");
}

/// Lower a committed `.beam` into a `DreamModule` against the scheduler's atom
/// table + BIF surface.
fn lower_beam(sched: &Scheduler, beam: &Path) -> DreamModule {
    let bytes = std::fs::read(beam).expect("read fixture .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower module")
}

/// Drive `reload_driver:run(NewBin)` to completion and return its exit value:
/// the `{Before, After}` pair of `hot_reload_target:val/0` results straddling a
/// `code:load_binary/3` hot reload.
fn run_reload_scenario(driver_dir: &Path, v1_dir: &Path, new_bin: Vec<u8>) -> Term {
    // Register the real Cranelift leaf-JIT hook so the hot leaf actually compiles
    // (the bug bites only with the JIT on). Under the default build this whole
    // block is compiled out and the scenario runs interpreter-only -- a sanity
    // baseline that the reload IS observed absent any JIT cache.
    #[cfg(feature = "unsafe-jit")]
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    // `hot_reload_target` v1 is autoloaded from the code path on first call.
    sched.code_path_mut().add_pathz(v1_dir.to_path_buf());
    sched.code_path_mut().add_pathz(driver_dir.to_path_buf());

    let driver = lower_beam(&sched, &driver_dir.join("reload_driver.beam"));
    sched.register_module(Arc::new(driver.clone()));

    let run = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        driver,
        EntryPoint {
            function: run,
            args: vec![Term::binary(new_bin)],
        },
        SpawnOpts::default(),
    );

    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => return value,
            RunResult::Exception(pid, exc) if pid == entry => {
                panic!("reload driver raised: {exc:?}")
            }
            RunResult::Drained => panic!("reload driver: scheduler drained without exit"),
            _ => {}
        }
    }
    panic!("reload driver did not reach a terminal state")
}

fn as_int(term: &Term) -> Option<i64> {
    match term.view() {
        ReprView::Int(n) => Some(n),
        _ => None,
    }
}

#[test]
fn jit_leaf_cache_is_invalidated_on_hot_reload() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };

    let v1_dir = unique_tmpdir("jit-reload-v1");
    let v2_dir = unique_tmpdir("jit-reload-v2");
    let driver_dir = unique_tmpdir("jit-reload-driver");

    // v1 and v2 of the hot leaf: same module name + export, different constant.
    compile(
        &erlc,
        &v1_dir,
        "hot_reload_target",
        "-module(hot_reload_target).\n-export([val/0]).\nval() -> 1.\n",
    );
    compile(
        &erlc,
        &v2_dir,
        "hot_reload_target",
        "-module(hot_reload_target).\n-export([val/0]).\nval() -> 2.\n",
    );
    let new_bin = std::fs::read(v2_dir.join("hot_reload_target.beam")).expect("read v2 .beam");

    // The driver: warm `val/0` well past the JIT hotness threshold so it compiles
    // and caches, snapshot the Before value, hot-reload the module from the v2
    // bytes, then read the After value. Both reads are cross-module `call_ext`
    // to the leaf -- the S7 try_jit_ext_leaf path the stale cache poisoned.
    let driver_src = "-module(reload_driver).\n\
        -export([run/1]).\n\
        run(NewBin) ->\n\
            warm(40),\n\
            Before = hot_reload_target:val(),\n\
            {module, hot_reload_target} =\n\
                code:load_binary(hot_reload_target, \"hot_reload_target.beam\", NewBin),\n\
            After = hot_reload_target:val(),\n\
            {Before, After}.\n\
        warm(0) -> ok;\n\
        warm(N) -> _ = hot_reload_target:val(), warm(N - 1).\n";
    compile(&erlc, &driver_dir, "reload_driver", driver_src);

    let result = run_reload_scenario(&driver_dir, &v1_dir, new_bin);

    match result.view() {
        ReprView::Tuple(es) if es.len() == 2 => {
            assert_eq!(
                as_int(&es[0]),
                Some(1),
                "before the reload, hot_reload_target:val/0 must return 1"
            );
            assert_eq!(
                as_int(&es[1]),
                Some(2),
                "AFTER code:load_binary, hot_reload_target:val/0 MUST return 2 \
                 (the new code) -- a stale JIT-compiled body returning 1 is a \
                 BEAM-compat violation"
            );
        }
        other => panic!("expected a {{Before, After}} 2-tuple, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&v1_dir);
    let _ = std::fs::remove_dir_all(&v2_dir);
    let _ = std::fs::remove_dir_all(&driver_dir);
}
