//! Hot-swap correctness for cross-module `CallExt` native lowering (P1/P2).
//!
//! BEAM-compat (`docs/stewardship/beam-compatibility.md`): OTP hot code loading
//! guarantees the NEXT call to a module after `code:load_binary/3` runs the NEW
//! code. The v0.7 JIT now lowers a cross-module `CallExt`/`CallExtOnly` to a
//! native JIT->JIT call that BAKES the callee's compiled entry into the caller's
//! machine code (P2). A native caller that ignored a reload of its callee would
//! keep calling the STALE entry -- the exact class of miscompile the leaf-cache
//! invalidation (#98) closed, one level worse. The epoch guard (P1) + the
//! whole-cache `sync_epoch` clear (P0) together guarantee the next call after a
//! reload re-resolves the CURRENT callee.
//!
//! The scenario (real `.beam`, ADR 0008 fixture discipline, OTP 29.0.1):
//!
//!   1. `b_target:val/0` returns 1; a driver warms it past the JIT hotness
//!      threshold so it compiles + caches as an ext_callable leaf.
//!   2. `a_caller:tail/0` (`-> b_target:val()`) and `a_caller:nontail/0`
//!      (`-> b_target:val() + 0`) are warmed so they compile as NATIVE
//!      cross-module callers of `b_target:val/0`.
//!   3. `code:load_binary/3` installs a NEW `b_target` whose `val/0` returns 2.
//!   4. The next `a_caller:tail/0` and `a_caller:nontail/0` MUST return 2 (the
//!      new code) -- a stale native call to the old `b_target:val/0` returning 1
//!      is the BEAM-compat violation this closes.
//!
//! Runs in two configurations:
//!   * default (interpreter only): the interpreter always resolves the freshly
//!     spliced `module_table`, so the reload is observed -- a baseline that the
//!     scenario is sound.
//!   * `--features unsafe-jit`: the real Cranelift hook native-lowers the
//!     cross-module calls; this is the configuration the guard protects.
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

/// Drive `reload_driver:run(NewBin)` to completion and return its exit value: the
/// `{{TailBefore, NontailBefore}, {TailAfter, NontailAfter}}` pair straddling a
/// `b_target` hot reload, where the reads are cross-module native `CallExt`s.
fn run_scenario(driver_dir: &Path, a_dir: &Path, b_v1_dir: &Path, new_b_bin: Vec<u8>) -> Term {
    #[cfg(feature = "unsafe-jit")]
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    // `a_caller` and `b_target` v1 autoload from the code path on first call.
    sched.code_path_mut().add_pathz(b_v1_dir.to_path_buf());
    sched.code_path_mut().add_pathz(a_dir.to_path_buf());
    sched.code_path_mut().add_pathz(driver_dir.to_path_buf());

    let driver = lower_beam(&sched, &driver_dir.join("reload_driver.beam"));
    sched.register_module(Arc::new(driver.clone()));

    let run = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        driver,
        EntryPoint {
            function: run,
            args: vec![Term::binary(new_b_bin)],
        },
        SpawnOpts::default(),
    );

    for _ in 0..2_000_000 {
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

fn as_triple(term: &Term) -> (i64, i64, i64) {
    match term.view() {
        ReprView::Tuple(es) if es.len() == 3 => (
            as_int(&es[0]).expect("first is an int"),
            as_int(&es[1]).expect("second is an int"),
            as_int(&es[2]).expect("third is an int"),
        ),
        other => panic!("expected a 3-tuple of ints, got {other:?}"),
    }
}

#[test]
fn jit_cross_module_callext_reloads_to_new_callee() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };

    let a_dir = unique_tmpdir("jit-callext-a");
    let b_v1_dir = unique_tmpdir("jit-callext-b-v1");
    let b_v2_dir = unique_tmpdir("jit-callext-b-v2");
    let driver_dir = unique_tmpdir("jit-callext-driver");

    // The callee, v1 and v2: same module + export, different constant.
    compile(
        &erlc,
        &b_v1_dir,
        "b_target",
        "-module(b_target).\n-export([val/0]).\nval() -> 1.\n",
    );
    compile(
        &erlc,
        &b_v2_dir,
        "b_target",
        "-module(b_target).\n-export([val/0]).\nval() -> 2.\n",
    );
    let new_b_bin = std::fs::read(b_v2_dir.join("b_target.beam")).expect("read v2 .beam");

    // The cross-module caller: a tail call (`CallExtOnly`) and a non-tail call
    // (`CallExt`, whose result feeds `+ 0`) into `b_target:val/0`, PLUS a MIXED
    // head (#110): `mixed/0` combines a cross-module `CallExt` (`b_target:val()`)
    // with a LOCAL same-module tail call (`local_inc/1`) in ONE body. The mixed
    // head native-lowers BOTH legs and stays hot-swap-correct: after the reload it
    // must return `local_inc(2) = 3`, not the stale `local_inc(1) = 2`.
    compile(
        &erlc,
        &a_dir,
        "a_caller",
        "-module(a_caller).\n\
         -export([tail/0, nontail/0, mixed/0, local_inc/1]).\n\
         tail() -> b_target:val().\n\
         nontail() -> b_target:val() + 0.\n\
         mixed() -> local_inc(b_target:val()).\n\
         local_inc(X) -> X + 1.\n",
    );

    // The driver: warm the callee (so it caches as an ext_callable leaf), then
    // warm both callers (so they compile as native cross-module callers of it via
    // the ExtCallerDeferred retry -- the caller stays eligible until the callee is
    // cached), snapshot Before, hot-reload `b_target` from the v2 bytes, snapshot
    // After. The two reads straddling the reload are the load-bearing assertions.
    let driver_src = "-module(reload_driver).\n\
        -export([run/1]).\n\
        run(NewBin) ->\n\
            warm_b(60),\n\
            warm_a(60),\n\
            Before = {a_caller:tail(), a_caller:nontail(), a_caller:mixed()},\n\
            {module, b_target} =\n\
                code:load_binary(b_target, \"b_target.beam\", NewBin),\n\
            After = {a_caller:tail(), a_caller:nontail(), a_caller:mixed()},\n\
            {Before, After}.\n\
        warm_b(0) -> ok;\n\
        warm_b(N) -> _ = b_target:val(), warm_b(N - 1).\n\
        warm_a(0) -> ok;\n\
        warm_a(N) -> _ = a_caller:tail(), _ = a_caller:nontail(), \
                     _ = a_caller:mixed(), warm_a(N - 1).\n";
    compile(&erlc, &driver_dir, "reload_driver", driver_src);

    let result = run_scenario(&driver_dir, &a_dir, &b_v1_dir, new_b_bin);

    match result.view() {
        ReprView::Tuple(es) if es.len() == 2 => {
            let (tail_before, nontail_before, mixed_before) = as_triple(&es[0]);
            let (tail_after, nontail_after, mixed_after) = as_triple(&es[1]);
            assert_eq!(
                (tail_before, nontail_before, mixed_before),
                (1, 1, 2),
                "before the reload, a_caller's cross-module calls must return 1 \
                 (and the mixed head local_inc(1) = 2)"
            );
            assert_eq!(
                (tail_after, nontail_after, mixed_after),
                (2, 2, 3),
                "AFTER code:load_binary, a_caller's cross-module calls MUST return 2 \
                 (the new b_target) and the MIXED head must return local_inc(2) = 3 -- \
                 a stale native CallExt to the old code (returning 1, or mixed 2) is a \
                 BEAM-compat violation"
            );
        }
        other => panic!("expected a {{Before, After}} 2-tuple, got {other:?}"),
    }

    // Under unsafe-jit the callers MUST have actually native-lowered their
    // cross-module calls (otherwise this only tests the interpreter path and the
    // reload correctness it asserts is vacuous for the JIT). The isolated codegen
    // test pins the guard; this pins that the path activates end-to-end in a real
    // scheduler run.
    #[cfg(feature = "unsafe-jit")]
    assert!(
        dreamvm_jit_cranelift::ext_caller_lowerings() > 0,
        "the cross-module CallExt native path never activated -- the reload \
         assertion above would only be exercising the interpreter"
    );

    let _ = std::fs::remove_dir_all(&a_dir);
    let _ = std::fs::remove_dir_all(&b_v1_dir);
    let _ = std::fs::remove_dir_all(&b_v2_dir);
    let _ = std::fs::remove_dir_all(&driver_dir);
}
