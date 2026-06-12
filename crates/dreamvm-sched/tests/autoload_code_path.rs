//! D1b on-demand code loading: a process that calls into an UNLOADED module
//! resolves it on the code path at runtime and runs to completion.
//!
//! This is the decisive end-to-end proof of the auto-load hook (DREAM's
//! `error_handler:undefined_function/3` -> `code:ensure_loaded/1`): a caller
//! module is the ONLY module registered with the scheduler; the callee it
//! reaches is NOT registered and lives only as a `.beam` on the code path.
//! Before D1b the cross-module dispatch missed and faulted `undef` (and on the
//! `apply_fun` re-entry path, a synthetic `apply_fun_interp_fault`); after D1b
//! the module resolves + loads on the miss and the process returns the real
//! result.
//!
//! The matrix covers every cross-module dispatch path so a regression on any
//! one (the review's B1/B2) is visible to the suite: plain `CallExt`
//! (non-tail); `CallExtOnly` (tail call); the `apply` opcode (`erlang:apply/3`);
//! `apply_last` (tail `erlang:apply/3`); and `apply_fun` -- a closure body
//! driven through a HO BIF, the B1 path that runs in the non-preemptible
//! recursive dispatch loop and must load inline, since it cannot do a scheduler
//! round-trip. Plus a present-module/missing-export case proving a catchable
//! `undef` rather than a VM crash (the review's S1), and an unresolvable-module
//! undef case.
//!
//! The fixtures are compiled at test time with the `mise`-pinned OTP `erlc`
//! (28.3) -- real BEAM bytes from the real toolchain, not constructed IR and
//! not a mocked module. Tests skip cleanly if `erlc` is unavailable.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

/// Locate the `mise`-pinned OTP `erlc` (mise.toml: erlang 28.3).
fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home)
        .join(".local/share/mise/installs/erlang/29.0.1/bin/erlc")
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

/// Build a scheduler whose code path is `dir`, register ONLY `caller_name`
/// (lowered against the scheduler's atom table so indices match the on-demand
/// load), and spawn `caller_name:run(arg)`. Returns the scheduler, the entry
/// pid, and the lowered caller module (re-spawnable by the caller if needed).
fn setup(dir: &Path, caller_name: &str, arg: i64) -> (Scheduler, erly_symbols::Pid) {
    // Scheduler first: the caller is lowered against the SAME atom table the
    // scheduler + the auto-load lowering closure use.
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    // Preload `otp/lists` (this test exercises auto-load through
    // `lists:map/2`, which is no longer a native intercept -- the
    // user-module body in `lists.beam` lives in this preloaded copy).
    let lists_bytes = dreamvm_test_fixtures::fixture_bytes("otp/lists");
    let lists_repr = dreamvm_loader::parse_beam(lists_bytes).expect("parse otp/lists");
    let lists_module: DreamModule = lower(
        &lists_repr,
        &TableLowerer(sched.atom_table()),
        &BifTable::new(),
    )
    .expect("lower otp/lists");
    sched.register_module(std::sync::Arc::new(lists_module));

    let caller_bytes = std::fs::read(dir.join(format!("{caller_name}.beam"))).unwrap();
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
            args: vec![Term::from(arg)],
        },
        SpawnOpts::default(),
    );
    (sched, entry)
}

/// The outcome of driving the entry process to a terminal state.
enum Outcome {
    Exited(Term),
    Raised,
    Drained,
}

/// Drive the scheduler until the entry process exits, raises, or the run queue
/// drains. Bounded so a regression that wedges (e.g. an infinite auto-load
/// retry loop) fails the test instead of hanging.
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

fn expect_int(outcome: Outcome, want: i64, what: &str) {
    match outcome {
        Outcome::Exited(v) => match v.view() {
            ReprView::Int(n) => assert_eq!(n, want, "{what}: expected {want}, got {n}"),
            other => panic!("{what}: expected integer {want}, got {other:?}"),
        },
        Outcome::Raised => panic!("{what}: process RAISED instead of auto-loading + returning"),
        Outcome::Drained => panic!("{what}: run queue drained with no exit value"),
    }
}

/// The standard callee, resolvable only on disk. `double/1` for arithmetic
/// callers; `id/1` for the fun path.
fn write_callee(erlc: &Path, dir: &Path) {
    compile(
        erlc,
        dir,
        "d1b_callee",
        "-module(d1b_callee).\n-export([double/1, id/1]).\ndouble(X) -> X * 2.\nid(X) -> X.\n",
    );
}

/// CallExt (non-tail): `run(X) -> d1b_callee:double(X) + 1.` -- the `+ 1` forces
/// a non-tail call (a return frame is pushed). 21 -> 43.
#[test]
fn call_ext_resolves_unloaded_callee() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("callext");
    std::fs::create_dir_all(&dir).unwrap();
    write_callee(&erlc, &dir);
    compile(
        &erlc,
        &dir,
        "d1b_callext",
        "-module(d1b_callext).\n-export([run/1]).\nrun(X) -> d1b_callee:double(X) + 1.\n",
    );
    let callee = erly_symbols::Atom::from_utf8(b"d1b_callee").unwrap();
    let (mut sched, entry) = setup(&dir, "d1b_callext", 21);
    assert!(
        !sched.code_server().is_loaded(&callee),
        "callee preloaded?!"
    );
    expect_int(drive(&mut sched, &entry), 43, "CallExt");
    assert!(
        sched.code_server().is_loaded(&callee),
        "callee must be loaded after the auto-load hook fired"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// CallExtOnly (tail): `run(X) -> d1b_callee:double(X).` -- a direct tail call,
/// no return frame. 21 -> 42.
#[test]
fn call_ext_only_tail_resolves_unloaded_callee() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("calltail");
    std::fs::create_dir_all(&dir).unwrap();
    write_callee(&erlc, &dir);
    compile(
        &erlc,
        &dir,
        "d1b_calltail",
        "-module(d1b_calltail).\n-export([run/1]).\nrun(X) -> d1b_callee:double(X).\n",
    );
    let (mut sched, entry) = setup(&dir, "d1b_calltail", 21);
    expect_int(drive(&mut sched, &entry), 42, "CallExtOnly (tail)");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `apply` opcode (non-tail `erlang:apply/3`): `run(X) -> M = d1b_callee, M:F`
/// via apply/3, + 1 to force non-tail. The dynamic module operand routes
/// through the `apply` opcode rather than `CallExt`. 21 -> 43.
#[test]
fn apply_3_resolves_unloaded_callee() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("apply3");
    std::fs::create_dir_all(&dir).unwrap();
    write_callee(&erlc, &dir);
    compile(
        &erlc,
        &dir,
        "d1b_apply",
        "-module(d1b_apply).\n-export([run/1]).\n\
         run(X) -> erlang:apply(d1b_callee, double, [X]) + 1.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1b_apply", 21);
    expect_int(drive(&mut sched, &entry), 43, "apply/3");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `apply_last` (tail `erlang:apply/3`): the apply IS the function body, so the
/// compiler emits the tail `apply_last`. The auto-load must fire BEFORE the
/// Y-slot deallocate (else the re-run double-pops). 21 -> 42.
#[test]
fn apply_last_resolves_unloaded_callee() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("applylast");
    std::fs::create_dir_all(&dir).unwrap();
    write_callee(&erlc, &dir);
    compile(
        &erlc,
        &dir,
        "d1b_applylast",
        "-module(d1b_applylast).\n-export([run/1]).\n\
         run(X) -> erlang:apply(d1b_callee, double, [X]).\n",
    );
    let (mut sched, entry) = setup(&dir, "d1b_applylast", 21);
    expect_int(drive(&mut sched, &entry), 42, "apply_last");
    let _ = std::fs::remove_dir_all(&dir);
}

/// apply_fun (B1): a closure whose body cross-module-calls the unloaded callee,
/// invoked through the `lists:foreach/2` HO BIF so it runs in the
/// non-preemptible recursive dispatch loop inside `apply_fun_inner`. This is
/// the path that, before the fix, lost the `ModuleNotLoaded` signal and
/// surfaced a synthetic `apply_fun_interp_fault`. The fun stores its result in
/// the process dictionary so we can read it back. 21 -> 42.
#[test]
fn apply_fun_closure_body_resolves_unloaded_callee() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("applyfun");
    std::fs::create_dir_all(&dir).unwrap();
    write_callee(&erlc, &dir);
    // lists:foreach(F, [X]) runs F(X) via apply_fun; F's body first-calls the
    // unloaded d1b_callee. The result is stashed in the process dict and read
    // back by run/1 after foreach returns.
    compile(
        &erlc,
        &dir,
        "d1b_applyfun",
        "-module(d1b_applyfun).\n-export([run/1]).\n\
         run(X) ->\n\
         \x20   F = fun(N) -> d1b_callee:double(N) end,\n\
         \x20   [R] = lists:map(F, [X]),\n\
         \x20   R.\n",
    );
    let callee = erly_symbols::Atom::from_utf8(b"d1b_callee").unwrap();
    let (mut sched, entry) = setup(&dir, "d1b_applyfun", 21);
    assert!(
        !sched.code_server().is_loaded(&callee),
        "callee preloaded?!"
    );
    expect_int(drive(&mut sched, &entry), 42, "apply_fun closure body (B1)");
    assert!(
        sched.code_server().is_loaded(&callee),
        "callee must be loaded after the inline apply_fun auto-load (B1)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// S1: a present (loaded) module with a MISSING export raises a catchable
/// `undef` -- it must NOT crash the VM (`UnsupportedInstruction` -> scheduler
/// panic). The callee loads fine via auto-load, but the called function is not
/// exported, so OTP raises `undef` after the successful ensure_loaded. The
/// caller catches it and returns the atom `caught`.
#[test]
fn present_module_missing_export_raises_catchable_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("noexport");
    std::fs::create_dir_all(&dir).unwrap();
    // The callee exists and loads, but does NOT export `nope/1`.
    write_callee(&erlc, &dir);
    compile(
        &erlc,
        &dir,
        "d1b_noexport",
        "-module(d1b_noexport).\n-export([run/1]).\n\
         run(X) ->\n\
         \x20   try d1b_callee:nope(X) of V -> V\n\
         \x20   catch error:undef -> caught end.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1b_noexport", 7);
    match drive(&mut sched, &entry) {
        Outcome::Exited(v) => match v.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "caught",
                "missing export must raise a CATCHABLE undef"
            ),
            other => panic!("expected atom `caught`, got {other:?}"),
        },
        Outcome::Raised => panic!("process exited abnormally; undef should be catchable"),
        Outcome::Drained => panic!("drained with no value"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A call into a module that is NOT on the code path raises a genuine `undef`
/// (after the failed auto-load) -- no infinite load/retry loop. The caller
/// catches it and returns `caught`.
#[test]
fn unresolvable_callee_raises_catchable_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("ghost");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_ghost_caller",
        "-module(d1b_ghost_caller).\n-export([run/1]).\n\
         run(X) ->\n\
         \x20   try d1b_ghost:nope(X) of V -> V\n\
         \x20   catch error:undef -> caught end.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1b_ghost_caller", 7);
    match drive(&mut sched, &entry) {
        Outcome::Exited(v) => match v.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "caught"),
            other => panic!("expected atom `caught`, got {other:?}"),
        },
        Outcome::Raised => panic!("undef should be catchable, not an abnormal exit"),
        Outcome::Drained => panic!("drained with no value"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Iter 36 regression: a closure body whose final action is a tail call to a
/// **process BIF** (one resolved via `process_bif_table`, e.g.
/// `erlang:self/0`, `erlang:spawn_link/1`, `erlang:put/2`) used to pop the
/// `APPLY_FUN_RETURN_SENTINEL` and load `usize::MAX` as the next IP, surfacing
/// as a synthetic `apply_fun_interp_fault:InstructionPointerOutOfRange { ip:
/// 18446744073709551615 }`. The three CallExtOnly tail arms that dispatched
/// process / ETS / ETS HO BIFs had no sentinel check (only the regular
/// `bif_table` tail arm did). The fix routes them through `tail_return!()`
/// which honours the sentinel.
///
/// This was the iter-36 wedge surface in the Phase 3 probe: code_server's
/// `init/3` did `foreach(fun (M) -> ets:insert(...) end, erlang:pre_loaded())`.
/// `erlang:pre_loaded()` is a regular BIF and traced fine; on the very next
/// foreach iteration the closure body's tail action -- an `ets:insert/2` BIF
/// (resolved through the ETS BIF table) -- popped the sentinel and crashed.
/// With `pre_loaded() -> []` the foreach is empty and the actual call site
/// here uses `erlang:self/0` (a `process_bif_table` entry) as the simplest
/// triggering shape.
///
/// The fixture runs `lists:foreach(fun(_) -> self() end, [1])`. The closure
/// body's tail BIF used to crash; now it returns and the foreach completes.
#[test]
fn closure_tail_process_bif_does_not_load_sentinel_as_ip() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("sentinel36");
    std::fs::create_dir_all(&dir).unwrap();
    // `self()` is a process BIF; in a fun body whose tail call IS the BIF,
    // the closure body's CallExtOnly path used to pop the sentinel. With the
    // sentinel-aware pop, foreach returns `ok` and run/1 returns `done`.
    compile(
        &erlc,
        &dir,
        "iter36_sentinel",
        "-module(iter36_sentinel).\n-export([run/1]).\n\
         run(_) ->\n\
         \x20   lists:foreach(fun(_) -> self() end, [1]),\n\
         \x20   done.\n",
    );
    let (mut sched, entry) = setup(&dir, "iter36_sentinel", 0);
    match drive(&mut sched, &entry) {
        Outcome::Exited(v) => match v.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "done",
                "closure-tail process-BIF must not load APPLY_FUN_RETURN_SENTINEL as IP"
            ),
            other => panic!("expected atom `done`, got {other:?}"),
        },
        Outcome::Raised => {
            panic!("process raised -- the sentinel-pop bug would crash via apply_fun_interp_fault")
        }
        Outcome::Drained => panic!("drained with no exit value"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
