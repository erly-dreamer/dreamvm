//! Phase 0 (task #71) regression: a function registered as a native BIF wins
//! over an auto-loaded `.beam` body whose code is `erlang:nif_error(undef)`
//! (the OTP C-BIF stub shape). Exercised through every cross-module dispatch
//! site so a regression on any one site is caught here.
//!
//! ## Why this matters
//!
//! Real OTP `.beam` files compiled from C-BIF declarations carry a body of
//! `erlang:nif_error(undef)` -- the loader runs them only if no native BIF is
//! registered for the MFA. Pre-Phase-0 DREAM had a precedence asymmetry: the
//! `CallExt` site checked the BIF table first, but `apply` / `apply_last` /
//! `apply_fun` / the `erlang:apply/3` intercept checked the module table
//! first. Once D1b auto-loaded a real OTP module, those sites executed the
//! stub body and surfaced `undef` -- the boot died on the first
//! `lists:member/2` (or any other shadowed BIF) reached through those paths.
//!
//! ## What this exercises
//!
//! A single fixture module `d1c_stub` is compiled with an exported function
//! `stub_fn/1` whose body is `erlang:nif_error(undef)`. A synthetic native
//! BIF `d1c_stub:stub_fn/1` is registered in the test's `BifTable` and
//! returns the atom `native_wins`. A caller module then invokes
//! `d1c_stub:stub_fn(_)` through each precedence-bearing dispatch site:
//!
//! - `CallExt` -- non-tail external call.
//! - `CallExtOnly` -- tail external call.
//! - `Apply` -- `Mod:F(X)` via dynamic-module variable.
//! - `ApplyLast` -- tail variant of `Apply`.
//! - `CallFun` external -- direct `F(X)` on `F = fun d1c_stub:stub_fn/1`,
//!   exercising the external-fun branch of the `call_fun` opcode without a
//!   HO BIF in between.
//! - `apply_fun` external -- the same external fun routed through a HO BIF
//!   (`lists:map/2`), exercising `apply_fun_inner`'s external-fun branch.
//! - `erlang:apply/3` call -- explicit `apply(d1c_stub, stub_fn, [X])`.
//! - `erlang:apply/3` tail -- the explicit apply IS the function body.
//!
//! Each must return `native_wins`, NOT raise `undef`.
//!
//! The auto-loaded stub body must execute on a regression: the cross-module
//! call resolves the (real) module on disk, fails to find a native BIF
//! (regression), runs the stub body, and raises `error:undef`. The test
//! asserts the native result, so any precedence regression surfaces as a
//! `Raised` outcome -- visible in the assertion message.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifFn, BifTable};
use dreamvm_error::{BifReturn, Exception};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Repr, Term};

/// The mise-pinned OTP 28.3 `erlc` -- skip if absent.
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
        "dreamvm-phase0-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    p
}

/// Synthetic native BIF: `d1c_stub:stub_fn(_)` -> atom `native_wins`.
///
/// Returning a fixed atom is enough to disambiguate "native dispatched"
/// from "stub body ran" (which would raise `undef`).
fn bif_stub_fn(_args: &[Term]) -> Result<BifReturn, Exception> {
    let atom = erly_symbols::Atom::from_utf8(b"native_wins").expect("valid atom");
    Ok(BifReturn::Term(Term::atom(atom)))
}

/// Build a `BifTable` extended with the synthetic `d1c_stub:stub_fn/1` BIF.
fn build_bif_table_with_stub() -> BifTable {
    let mut table = BifTable::new();
    table.extend(std::iter::once((
        "d1c_stub",
        "stub_fn",
        1u32,
        1u32,
        bif_stub_fn as BifFn,
    )));
    table
}

/// Build a scheduler with the BIF stub registered, register the caller
/// module, place `d1c_stub.beam` on the code path (NOT preloaded so the
/// auto-load hook fires), spawn `caller:run(arg)`, return the scheduler +
/// entry pid.
fn setup(dir: &Path, caller_name: &str, arg: i64) -> (Scheduler, erly_symbols::Pid) {
    let mut sched = Scheduler::new(AtomTable::default(), build_bif_table_with_stub());
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    // Preload otp/lists -- the apply_fun-external precedence test below
    // uses lists:map/2, which is no longer a native intercept (the
    // user-module body in lists.beam dispatches the fun via CallFun).
    let lists_bytes = dreamvm_test_fixtures::fixture_bytes("otp/lists");
    let lists_repr = dreamvm_loader::parse_beam(lists_bytes).expect("parse otp/lists");
    let lists_module: DreamModule = lower(
        &lists_repr,
        &TableLowerer(sched.atom_table()),
        &build_bif_table_with_stub(),
    )
    .expect("lower otp/lists");
    sched.register_module(std::sync::Arc::new(lists_module));

    let caller_bytes = std::fs::read(dir.join(format!("{caller_name}.beam"))).unwrap();
    let caller_repr = dreamvm_loader::parse_beam(&caller_bytes).expect("parse caller");
    let caller_module: DreamModule = lower(
        &caller_repr,
        &TableLowerer(sched.atom_table()),
        &build_bif_table_with_stub(),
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

/// The shared C-BIF stub fixture: `stub_fn(_) -> erlang:nif_error(undef).`
/// This mirrors the body shape OTP uses for every C-BIF declaration in
/// stdlib (`lists:member/2`, `maps:get/2`, etc.). It is exported so a
/// cross-module call resolves through the dispatch loop's BIF arm.
const D1C_STUB_SRC: &str = "-module(d1c_stub).\n\
                            -export([stub_fn/1]).\n\
                            stub_fn(_X) -> erlang:nif_error(undef).\n";

fn expect_native_wins(outcome: Outcome, site: &str) {
    match outcome {
        Outcome::Exited(v) => match &v.0 {
            Repr::Atom(a) => {
                assert_eq!(
                    a.atom().as_str(),
                    "native_wins",
                    "{site}: stub body ran (precedence regression); native BIF must win"
                );
            }
            other => panic!("{site}: expected atom `native_wins`, got {other:?}"),
        },
        Outcome::Raised => panic!(
            "{site}: process raised an exception -- stub body ran (`erlang:nif_error(undef)`) \
             instead of the registered native BIF"
        ),
        Outcome::Drained => panic!("{site}: run queue drained without an exit value"),
    }
}

/// CallExt (non-tail): `run(X) -> case d1c_stub:stub_fn(X) of V -> V end.`
/// The `case` prevents tail-call optimization and forces the non-tail form.
#[test]
fn call_ext_prefers_native_bif_over_stub_body() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("callext");
    std::fs::create_dir_all(&dir).unwrap();
    compile(&erlc, &dir, "d1c_stub", D1C_STUB_SRC);
    compile(
        &erlc,
        &dir,
        "d1c_callext",
        "-module(d1c_callext).\n\
         -export([run/1]).\n\
         run(X) -> case d1c_stub:stub_fn(X) of V -> V end.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1c_callext", 1);
    expect_native_wins(drive(&mut sched, &entry), "CallExt");
    let _ = std::fs::remove_dir_all(&dir);
}

/// CallExtOnly (tail): the bare call is the function body.
#[test]
fn call_ext_only_prefers_native_bif_over_stub_body() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("calltail");
    std::fs::create_dir_all(&dir).unwrap();
    compile(&erlc, &dir, "d1c_stub", D1C_STUB_SRC);
    compile(
        &erlc,
        &dir,
        "d1c_calltail",
        "-module(d1c_calltail).\n\
         -export([run/1]).\n\
         run(X) -> d1c_stub:stub_fn(X).\n",
    );
    let (mut sched, entry) = setup(&dir, "d1c_calltail", 1);
    expect_native_wins(drive(&mut sched, &entry), "CallExtOnly");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `apply` opcode (non-tail): dynamic module operand forces the `apply`
/// opcode rather than `CallExt`.
#[test]
fn apply_prefers_native_bif_over_stub_body() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("apply");
    std::fs::create_dir_all(&dir).unwrap();
    compile(&erlc, &dir, "d1c_stub", D1C_STUB_SRC);
    compile(
        &erlc,
        &dir,
        "d1c_apply",
        "-module(d1c_apply).\n\
         -export([run/1]).\n\
         run(X) -> M = d1c_stub, case M:stub_fn(X) of V -> V end.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1c_apply", 1);
    expect_native_wins(drive(&mut sched, &entry), "Apply");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `apply_last` (tail apply): the dynamic-module call IS the function body.
#[test]
fn apply_last_prefers_native_bif_over_stub_body() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("applylast");
    std::fs::create_dir_all(&dir).unwrap();
    compile(&erlc, &dir, "d1c_stub", D1C_STUB_SRC);
    compile(
        &erlc,
        &dir,
        "d1c_applylast",
        "-module(d1c_applylast).\n\
         -export([run/1]).\n\
         run(X) -> M = d1c_stub, M:stub_fn(X).\n",
    );
    let (mut sched, entry) = setup(&dir, "d1c_applylast", 1);
    expect_native_wins(drive(&mut sched, &entry), "ApplyLast");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `CallFun` external fun: `fun d1c_stub:stub_fn/1` invoked directly via
/// the `call_fun` opcode (no HO BIF in between). This exercises the
/// external-fun branch (`closure.fun_label == u32::MAX`) of the
/// `CallFun` opcode arm in the main dispatch loop.
#[test]
fn call_fun_external_prefers_native_bif_over_stub_body() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("callfun");
    std::fs::create_dir_all(&dir).unwrap();
    compile(&erlc, &dir, "d1c_stub", D1C_STUB_SRC);
    compile(
        &erlc,
        &dir,
        "d1c_callfun",
        "-module(d1c_callfun).\n\
         -export([run/1]).\n\
         run(X) ->\n\
         \x20   F = fun d1c_stub:stub_fn/1,\n\
         \x20   case F(X) of V -> V end.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1c_callfun", 1);
    expect_native_wins(drive(&mut sched, &entry), "CallFun (external)");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `apply_fun` external fun: `fun d1c_stub:stub_fn/1` routed through a HO
/// BIF. `lists:map/2` is dispatched by the `lists_ho_bif_table`, which
/// invokes `apply_fun` per element; the closure's external-fun branch
/// (`closure.fun_label == u32::MAX`) is in `apply_fun_inner`, NOT in the
/// `call_fun` opcode. This was a latent badfun pre-Phase-0 (no fixture
/// reached it before).
#[test]
fn apply_fun_external_prefers_native_bif_over_stub_body() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("applyfun");
    std::fs::create_dir_all(&dir).unwrap();
    compile(&erlc, &dir, "d1c_stub", D1C_STUB_SRC);
    compile(
        &erlc,
        &dir,
        "d1c_applyfun",
        "-module(d1c_applyfun).\n\
         -export([run/1]).\n\
         run(X) ->\n\
         \x20   F = fun d1c_stub:stub_fn/1,\n\
         \x20   [R] = lists:map(F, [X]),\n\
         \x20   R.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1c_applyfun", 1);
    expect_native_wins(drive(&mut sched, &entry), "apply_fun (external)");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:apply/3` intercept: the explicit `apply(M, F, Args)` form goes
/// through the dispatch-loop intercept rather than the `apply` opcode.
#[test]
fn erlang_apply_3_prefers_native_bif_over_stub_body() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("erlapply3");
    std::fs::create_dir_all(&dir).unwrap();
    compile(&erlc, &dir, "d1c_stub", D1C_STUB_SRC);
    compile(
        &erlc,
        &dir,
        "d1c_erl_apply3",
        "-module(d1c_erl_apply3).\n\
         -export([run/1]).\n\
         run(X) -> case erlang:apply(d1c_stub, stub_fn, [X]) of V -> V end.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1c_erl_apply3", 1);
    expect_native_wins(drive(&mut sched, &entry), "erlang:apply/3 (call)");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:apply/3` intercept (tail form): the explicit apply IS the body.
#[test]
fn erlang_apply_3_tail_prefers_native_bif_over_stub_body() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("erlapply3tail");
    std::fs::create_dir_all(&dir).unwrap();
    compile(&erlc, &dir, "d1c_stub", D1C_STUB_SRC);
    compile(
        &erlc,
        &dir,
        "d1c_erl_apply3t",
        "-module(d1c_erl_apply3t).\n\
         -export([run/1]).\n\
         run(X) -> erlang:apply(d1c_stub, stub_fn, [X]).\n",
    );
    let (mut sched, entry) = setup(&dir, "d1c_erl_apply3t", 1);
    expect_native_wins(drive(&mut sched, &entry), "erlang:apply/3 (tail)");
    let _ = std::fs::remove_dir_all(&dir);
}
