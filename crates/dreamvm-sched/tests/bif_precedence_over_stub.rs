//! Phase 0 (task #71) regression: a function registered as a native BIF wins
//! over an auto-loaded `.beam` body whose code is `erlang:nif_error(undef)`
//! (the OTP C-BIF stub shape). Exercised through every BEAM-side cross-module
//! dispatch site so a regression on any one site is caught here.
//!
//! NOT covered: the host eval entry (`spawn_apply_trampoline`), which resolves
//! the module table without consulting the BIF table, so `Node::eval`,
//! `Fiber::eval`, and typed imports do not hold this invariant. See the
//! "Host eval entry ignores native BIF precedence" backlog entry; add that site
//! here when it is fixed. Do not read this file as proof of exhaustiveness
//! until then.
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
//! - `Apply` -- `M:stub_fn(X)` with M a runtime argument.
//! - `ApplyLast` -- tail variant of `Apply`.
//! - `CallFun` external -- `F(X)` on `F = fun M:stub_fn/1` with M a
//!   runtime argument (`erlang:make_fun/3` + `call_fun2`).
//! - external fun through `lists:map/2` -- a literal external fun invoked
//!   per element by the preloaded OTP `lists.beam` body's own `call_fun`.
//! - `erlang:apply/3` call -- `apply(M, stub_fn, Args)`, M + Args runtime.
//! - `erlang:apply/3` tail -- the explicit apply IS the function body.
//!
//! Each must return `native_wins`, NOT raise `undef`.
//!
//! ## Fixture shapes are erlc-verified
//!
//! OTP 29 erlc aggressively folds dynamic shapes back into direct calls:
//! `M = d1c_stub, M:stub_fn(X)` and `erlang:apply(d1c_stub, stub_fn, [X])`
//! (literal module AND literal args) constant-fold into `call_ext_only`, a
//! known-fun call `F = fun d1c_stub:stub_fn/1, F(X)` folds the same way,
//! and even `case d1c_stub:stub_fn(X) of V -> V end` is rewritten into a
//! tail call. So the dynamic operands are passed as RUNTIME SPAWN ARGUMENTS
//! and non-tail position is pinned by a subsequent `erlang:phash2/1` call.
//! Every fixture below was checked with `erlc -S` against the mise-pinned
//! OTP; the emitted opcode is recorded in each test's doc comment.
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
use dreamvm_error::NativeOutcome;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

/// The mise-pinned OTP 29.0.1 `erlc` -- skip if absent.
fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test::otp_root().ok()?.join("bin/erlc");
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
fn bif_stub_fn(_args: &[Term]) -> NativeOutcome {
    let atom = erly_symbols::Atom::from_utf8(b"native_wins").expect("valid atom");
    NativeOutcome::Return(Term::atom(atom))
}

/// Build a `BifTable` extended with the synthetic `d1c_stub:stub_fn/1` BIF.
fn build_bif_table_with_stub() -> BifTable {
    let mut table = BifTable::new();
    table.extend_entries(std::iter::once(dreamvm_error::BifRegistration::manual(
        "d1c_stub",
        "stub_fn",
        1u32,
        1u32,
        bif_stub_fn as BifFn,
        dreamvm_error::BifCostMetadata::legacy(),
        env!("CARGO_PKG_NAME"),
        module_path!(),
    )));
    table
}

/// The `d1c_stub` module atom as a spawn argument. Passing the module as a
/// runtime value is what keeps erlc from constant-folding the dynamic
/// dispatch shapes back into direct `call_ext` (see the module doc).
fn stub_module_atom() -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(b"d1c_stub").expect("valid atom"))
}

/// `[N]` as a spawn argument -- the runtime args list for `erlang:apply/3`.
fn int_list(n: i64) -> Term {
    Term::cons(Term::from(n), Term::nil())
}

/// Build a scheduler with the BIF stub registered, register the caller
/// module, place `d1c_stub.beam` on the code path (NOT preloaded so the
/// auto-load hook fires), spawn `caller:run(Args...)`, return the
/// scheduler + entry pid.
fn setup(dir: &Path, caller_name: &str, args: Vec<Term>) -> (Scheduler, erly_symbols::Pid) {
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
            args,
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
        Outcome::Exited(v) => match v.view() {
            ReprView::Atom(a) => {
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

/// CallExt (non-tail): the trailing `erlang:phash2/1` call pins the stub
/// call in non-tail position (a bare `case ... of V -> V end` is folded
/// into a tail call). Emits `{call_ext,1,{extfunc,d1c_stub,stub_fn,1}}`
/// (erlc -S verified).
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
         run(X) ->\n\
         \x20   V = d1c_stub:stub_fn(X),\n\
         \x20   _ = erlang:phash2(V),\n\
         \x20   V.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1c_callext", vec![Term::from(1)]);
    expect_native_wins(drive(&mut sched, &entry), "CallExt");
    let _ = std::fs::remove_dir_all(&dir);
}

/// CallExtOnly (tail): the bare call is the function body. Emits
/// `{call_ext_only,1,{extfunc,d1c_stub,stub_fn,1}}` (erlc -S verified).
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
    let (mut sched, entry) = setup(&dir, "d1c_calltail", vec![Term::from(1)]);
    expect_native_wins(drive(&mut sched, &entry), "CallExtOnly");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `apply` opcode (non-tail): the module atom arrives as a runtime spawn
/// argument (a literal `M = d1c_stub` constant-folds into `call_ext_only`)
/// and the trailing `erlang:phash2/1` pins non-tail position. Emits
/// `{apply,1}` (erlc -S verified).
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
         -export([run/2]).\n\
         run(M, X) ->\n\
         \x20   V = M:stub_fn(X),\n\
         \x20   _ = erlang:phash2(V),\n\
         \x20   V.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1c_apply", vec![stub_module_atom(), Term::from(1)]);
    expect_native_wins(drive(&mut sched, &entry), "Apply");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `apply_last` (tail apply): runtime module atom, and the `erlang:phash2/1`
/// call BEFORE the dynamic tail call forces a live Y-frame so the tail apply
/// has something to deallocate. Emits `{apply_last,1,2}` (erlc -S verified).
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
         -export([run/2]).\n\
         run(M, X) ->\n\
         \x20   _ = erlang:phash2(M),\n\
         \x20   M:stub_fn(X).\n",
    );
    let (mut sched, entry) = setup(
        &dir,
        "d1c_applylast",
        vec![stub_module_atom(), Term::from(1)],
    );
    expect_native_wins(drive(&mut sched, &entry), "ApplyLast");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `CallFun` external fun: `fun M:stub_fn/1` with a runtime module atom
/// (a literal `fun d1c_stub:stub_fn/1, F(X)` is a known-fun call and folds
/// into `call_ext_only`). The runtime-MFA fun is built via
/// `call_ext erlang:make_fun/3` and invoked via `{call_fun2,...}`
/// (erlc -S verified), exercising the external-fun closure branch of the
/// fun-call dispatch with no HO function in between.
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
         -export([run/2]).\n\
         run(M, X) ->\n\
         \x20   F = fun M:stub_fn/1,\n\
         \x20   case F(X) of V -> V end.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1c_callfun", vec![stub_module_atom(), Term::from(1)]);
    expect_native_wins(drive(&mut sched, &entry), "CallFun (external)");
    let _ = std::fs::remove_dir_all(&dir);
}

/// External fun through `lists:map/2`: the literal `fun d1c_stub:stub_fn/1`
/// survives erlc as `{literal,...}` passed to a non-tail
/// `{call_ext,2,{extfunc,lists,map,2}}` (erlc -S verified -- incidentally
/// the only literal-extfun shape erlc does NOT fold). The preloaded OTP
/// `lists.beam` map body then invokes the literal external-fun closure per
/// element via its own `call_fun` -- the path real OTP HO code takes, and a
/// latent badfun pre-Phase-0 (no fixture reached it before).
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
    let (mut sched, entry) = setup(&dir, "d1c_applyfun", vec![Term::from(1)]);
    expect_native_wins(drive(&mut sched, &entry), "lists:map (external fun)");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:apply/3` intercept: the explicit `apply(M, F, Args)` form goes
/// through the dispatch-loop intercept rather than the `apply` opcode --
/// but only when the module AND the args list are both runtime values (a
/// literal `apply(d1c_stub, stub_fn, [X])` constant-folds into a direct
/// call). M and Args arrive as spawn arguments and the trailing
/// `erlang:phash2/1` pins non-tail position. Emits
/// `{call_ext,3,{extfunc,erlang,apply,3}}` (erlc -S verified).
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
         -export([run/2]).\n\
         run(M, Args) ->\n\
         \x20   V = erlang:apply(M, stub_fn, Args),\n\
         \x20   _ = erlang:phash2(V),\n\
         \x20   V.\n",
    );
    let (mut sched, entry) = setup(
        &dir,
        "d1c_erl_apply3",
        vec![stub_module_atom(), int_list(1)],
    );
    expect_native_wins(drive(&mut sched, &entry), "erlang:apply/3 (call)");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:apply/3` intercept (tail form): the explicit apply IS the body,
/// with runtime M and Args. Emits `{call_ext_only,3,{extfunc,erlang,apply,3}}`
/// (erlc -S verified).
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
         -export([run/2]).\n\
         run(M, Args) ->\n\
         \x20   erlang:apply(M, stub_fn, Args).\n",
    );
    let (mut sched, entry) = setup(
        &dir,
        "d1c_erl_apply3t",
        vec![stub_module_atom(), int_list(1)],
    );
    expect_native_wins(drive(&mut sched, &entry), "erlang:apply/3 (tail)");
    let _ = std::fs::remove_dir_all(&dir);
}
