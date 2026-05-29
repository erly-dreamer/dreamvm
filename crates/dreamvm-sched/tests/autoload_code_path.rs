//! D1b on-demand code loading: a process that calls into an UNLOADED module
//! resolves it on the code path at runtime and runs to completion.
//!
//! This is the decisive end-to-end proof of the auto-load hook (DREAM's
//! `error_handler:undefined_function/3` -> `code:ensure_loaded/1`): a caller
//! module is the ONLY module registered with the scheduler; the callee it
//! cross-module-calls is NOT registered and lives only as a `.beam` on the
//! code path. Before D1b the cross-module dispatch missed and faulted `undef`;
//! after D1b the scheduler resolves + loads the callee on the miss and re-runs
//! the call, so the process returns the real result.
//!
//! The fixtures are compiled at test time with the `mise`-pinned OTP `erlc`
//! (28.3) -- real BEAM bytes from the real toolchain, not constructed IR and
//! not a mocked module. The test skips cleanly if `erlc` is unavailable.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Repr, Term};

/// Locate the `mise`-pinned OTP `erlc` (mise.toml: erlang 28.3).
fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home)
        .join(".local/share/mise/installs/erlang/28.3/bin/erlc")
        .to_path_buf();
    erlc.is_file().then_some(erlc)
}

/// Compile `<name>.erl` (source `src`) to `<dir>/<name>.beam` via `erlc`.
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

/// Production lowering adapter: intern atoms into the VM's real atom table.
struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-d1b-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    p
}

/// A caller that cross-module-calls an UNLOADED callee resolves it on the code
/// path and runs. Before D1b this faulted `undef`.
#[test]
fn caller_resolves_unloaded_callee_on_the_code_path() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 28.3 erlc not installed; run `mise install`");
        return;
    };

    let dir = unique_tmpdir("autoload");
    std::fs::create_dir_all(&dir).unwrap();

    // The callee: NOT registered with the scheduler; resolvable only on disk.
    compile(
        &erlc,
        &dir,
        "d1b_callee",
        "-module(d1b_callee).\n-export([double/1]).\ndouble(X) -> X * 2.\n",
    );
    // The caller: the only module we register. It calls d1b_callee:double/1
    // (a genuine cross-module CallExt) and adds one.
    compile(
        &erlc,
        &dir,
        "d1b_caller",
        "-module(d1b_caller).\n-export([run/1]).\nrun(X) -> d1b_callee:double(X) + 1.\n",
    );

    // Build the scheduler first so the caller is lowered against the SAME atom
    // table the scheduler (and the auto-load lowering closure) uses -- atom
    // indices must match across the dispatch table and the on-demand load.
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    // Point the runtime code path at the temp dir so the callee resolves.
    sched.code_path_mut().add_pathz(dir.clone());

    // Lower ONLY the caller; the callee is deliberately left on disk.
    let caller_bytes = std::fs::read(dir.join("d1b_caller.beam")).unwrap();
    let caller_repr = dreamvm_loader::parse_beam(&caller_bytes).expect("parse caller");
    let caller_module: DreamModule = lower(
        &caller_repr,
        &TableLowerer(sched.atom_table()),
        &BifTable::new(),
    )
    .expect("lower caller");
    sched.register_module(std::sync::Arc::new(caller_module.clone()));

    // Sanity: the callee is genuinely NOT loaded yet.
    let callee_atom = erly_symbols::Atom::from_utf8(b"d1b_callee").unwrap();
    assert!(
        !sched.code_server().is_loaded(&callee_atom),
        "callee must not be loaded before the call runs"
    );

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        caller_module,
        EntryPoint {
            function: run_fn,
            args: vec![Term::from(21i64)],
        },
        SpawnOpts::default(),
    );

    // Drive to completion. The first slot misses on d1b_callee, the scheduler
    // loads it and re-runs (Yielded), the next slot completes the call.
    let mut result = None;
    for _ in 0..50 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                result = Some(value);
                break;
            }
            RunResult::Drained => break,
            RunResult::Exception(pid, e) if pid == entry => {
                panic!("entry process raised instead of auto-loading: {e:?}");
            }
            _ => {}
        }
    }

    let value = result.expect("entry process must exit with a value");
    match &value.0 {
        Repr::Int(n) => assert_eq!(*n, 43, "d1b_callee:double(21) + 1 must be 43"),
        other => panic!("expected integer 43, got {other:?}"),
    }

    // The callee was lazily loaded as a side effect of the call.
    assert!(
        sched.code_server().is_loaded(&callee_atom),
        "callee must be loaded after the auto-load hook fired"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A call into a module that is NOT on the code path raises a genuine `undef`
/// (after the auto-load attempt fails) -- it does NOT loop forever, and the
/// error is catchable through the normal exception path.
#[test]
fn unresolvable_callee_raises_undef_not_infinite_loop() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 28.3 erlc not installed; run `mise install`");
        return;
    };

    let dir = unique_tmpdir("undef");
    std::fs::create_dir_all(&dir).unwrap();

    // Only the caller exists; the callee `d1b_ghost` is never compiled, so it
    // is unresolvable on the (empty-ish) code path.
    compile(
        &erlc,
        &dir,
        "d1b_caller_ghost",
        "-module(d1b_caller_ghost).\n-export([run/1]).\nrun(X) -> d1b_ghost:nope(X).\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    // Code path points at the temp dir, but d1b_ghost.beam is not there.
    sched.code_path_mut().add_pathz(dir.clone());

    let caller_bytes = std::fs::read(dir.join("d1b_caller_ghost.beam")).unwrap();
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
            args: vec![Term::from(7i64)],
        },
        SpawnOpts::default(),
    );

    // A bounded loop: a correct undef-on-failed-load terminates quickly. An
    // infinite load/retry loop would never produce an Exception/exit and this
    // would exhaust the bound (the assertion below then fails loudly).
    let mut raised = false;
    for _ in 0..50 {
        match sched.run_one() {
            RunResult::Exception(pid, _) if pid == entry => {
                raised = true;
                break;
            }
            RunResult::Drained => break,
            _ => {}
        }
    }
    assert!(
        raised,
        "an unresolvable callee must raise undef (no infinite auto-load loop)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
