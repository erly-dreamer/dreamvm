//! Integration tests for `-mode embedded` code-loading gate.
//!
//! In embedded mode OTP does not auto-load modules on cross-module dispatch
//! misses: `code:ensure_loaded/1` returns `{error, embedded}` instead of
//! searching the code path. DREAM mirrors this by arming `failed_autoload`
//! directly on a `ModuleNotLoaded` miss when `boot_mode == Embedded`, so the
//! re-run raises a catchable `undef`.
//!
//! OTP reference:
//!   `~/github/erlang/otp/lib/kernel/src/code.erl` lines 601-602:
//!   ```erlang
//!   embedded ->
//!       {error, embedded}
//!   ```
//!
//! Two tests cover the contract:
//!
//! * **`embedded_missing_module_raises_undef`** -- boots with `Embedded` mode;
//!   the caller calls a module that lives on the code path but is NOT
//!   pre-registered. DREAM must skip lazy loading and raise `undef`.
//!
//! * **`interactive_missing_module_lazy_loads`** (mirror test) -- same set-up
//!   with `Interactive` mode (the default). DREAM auto-loads the module and the
//!   process returns the real result.
//!
//! Both tests use real `.beam` files compiled by the `mise`-pinned OTP `erlc`
//! (29.0.1). The tests skip cleanly if `erlc` is not installed.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_config::BootMode;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Locate the `mise`-pinned OTP `erlc` (mise.toml: erlang 29.0.1).
fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home)
        .join(".local/share/mise/installs/erlang/29.0.1/bin/erlc")
        .to_path_buf();
    erlc.is_file().then_some(erlc)
}

/// Compile `<name>.erl` from `src` into `dir/<name>.beam` via `erlc`.
fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
    assert!(
        dir.join(format!("{name}.beam")).is_file(),
        "{name}.beam must exist after erlc"
    );
}

/// Unique temp dir tag-stamped per test to avoid cross-test collision.
fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-embedded-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    p
}

/// Production-grade `AtomLowerer` that interns atoms into the VM's real atom
/// table, mirroring the approach in `autoload_code_path.rs`.
struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Build a scheduler with `dir` on the code path. Only `caller_name` is
/// pre-registered; the callee is NOT registered -- it only lives on disk.
///
/// The caller module exports `run/0`; no arguments needed.
///
/// Returns the scheduler and the spawned process pid.
fn setup(dir: &Path, caller_name: &str, mode: BootMode) -> (Scheduler, erly_symbols::Pid) {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    sched.set_boot_mode(mode);

    let caller_bytes =
        std::fs::read(dir.join(format!("{caller_name}.beam"))).expect("read caller .beam");
    let caller_repr = dreamvm_loader::parse_beam(&caller_bytes).expect("parse caller");
    let caller_module: DreamModule = lower(
        &caller_repr,
        &TableLowerer(sched.atom_table()),
        &BifTable::new(),
    )
    .expect("lower caller");
    sched.register_module(std::sync::Arc::new(caller_module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        caller_module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    (sched, entry)
}

/// Drive the scheduler until the entry process reaches a terminal state.
/// Bounded to catch infinite-retry regressions.
enum Outcome {
    Exited(Term),
    Raised,
    Drained,
}

fn drive(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Outcome {
    for _ in 0..200 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry => return Outcome::Exited(value),
            RunResult::Exception(pid, _) if &pid == entry => return Outcome::Raised,
            RunResult::Drained => return Outcome::Drained,
            _ => {}
        }
    }
    panic!("entry process did not reach a terminal state in 200 slots (wedged?)");
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Embedded mode: a call into a module that is on the code path but NOT
/// pre-registered skips lazy loading and raises a catchable `undef`.
///
/// OTP contract: `code:ensure_loaded/1` in embedded mode returns
/// `{error, embedded}` without touching the code path (code.erl lines 601-602).
/// DREAM mirrors this by arming `failed_autoload` directly, so the re-run at
/// the call site raises `undef` (the same path as `nofile`).
///
/// The caller wraps the call in a `try` so the `undef` is caught and returned
/// as the atom `caught`.
#[test]
fn embedded_missing_module_raises_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("emb-undef");
    std::fs::create_dir_all(&dir).unwrap();

    // The callee lives on disk but will NOT be pre-registered.
    compile(
        &erlc,
        &dir,
        "emb_callee",
        "-module(emb_callee).\n-export([answer/0]).\nanswer() -> 42.\n",
    );

    // The caller catches undef and returns `caught` so the process exits
    // normally and we can inspect the return value.
    compile(
        &erlc,
        &dir,
        "emb_caller",
        "-module(emb_caller).\n-export([run/0]).\n\
         run() ->\n\
         \x20   try emb_callee:answer() of V -> V\n\
         \x20   catch error:undef -> caught end.\n",
    );

    // The callee is on the code path but is NOT pre-registered -- only
    // the caller is. In Embedded mode the scheduler must NOT auto-load it.
    let (mut sched, entry) = setup(&dir, "emb_caller", BootMode::Embedded);
    let callee_atom = erly_symbols::Atom::from_utf8(b"emb_callee").unwrap();
    assert!(
        !sched.code_server().is_loaded(&callee_atom),
        "callee must not be pre-loaded"
    );

    let outcome = drive(&mut sched, &entry);

    // Callee must still be absent -- embedded mode never loads it.
    assert!(
        !sched.code_server().is_loaded(&callee_atom),
        "embedded mode must not load the module even after the miss"
    );

    match outcome {
        Outcome::Exited(v) => match &v.0 {
            dreamvm_term::Repr::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "caught",
                "embedded mode: undef must be catchable; caller must return `caught`"
            ),
            other => panic!("expected atom `caught`, got {other:?}"),
        },
        Outcome::Raised => {
            panic!("process exited abnormally; embedded undef should be catchable via try/catch")
        }
        Outcome::Drained => panic!("run queue drained with no exit value"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Interactive mode (mirror test): same topology as
/// `embedded_missing_module_raises_undef` but with `BootMode::Interactive`.
/// The scheduler must auto-load the callee from the code path so the process
/// returns the real value `42` rather than `caught`.
#[test]
fn interactive_missing_module_lazy_loads() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("int-lazy");
    std::fs::create_dir_all(&dir).unwrap();

    compile(
        &erlc,
        &dir,
        "int_callee",
        "-module(int_callee).\n-export([answer/0]).\nanswer() -> 42.\n",
    );

    compile(
        &erlc,
        &dir,
        "int_caller",
        "-module(int_caller).\n-export([run/0]).\n\
         run() ->\n\
         \x20   try int_callee:answer() of V -> V\n\
         \x20   catch error:undef -> caught end.\n",
    );

    let callee_atom = erly_symbols::Atom::from_utf8(b"int_callee").unwrap();
    let (mut sched, entry) = setup(&dir, "int_caller", BootMode::Interactive);
    assert!(
        !sched.code_server().is_loaded(&callee_atom),
        "callee must not be pre-loaded"
    );

    let outcome = drive(&mut sched, &entry);

    // In Interactive mode the callee was loaded on demand.
    assert!(
        sched.code_server().is_loaded(&callee_atom),
        "interactive mode must load the module after the dispatch miss"
    );

    match outcome {
        Outcome::Exited(v) => match &v.0 {
            dreamvm_term::Repr::Int(n) => assert_eq!(
                *n,
                42,
                "interactive mode: callee must have loaded and returned 42"
            ),
            other => panic!("expected integer 42, got {other:?}"),
        },
        Outcome::Raised => panic!("process raised; callee should have loaded and run"),
        Outcome::Drained => panic!("run queue drained with no exit value"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
