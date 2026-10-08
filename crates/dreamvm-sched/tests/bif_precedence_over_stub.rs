//! Regression: a function registered as a native BIF wins
//! over an auto-loaded `.beam` body whose code is `erlang:nif_error(undef)`
//! (the OTP C-BIF stub shape). Exercised through every BEAM-side cross-module
//! dispatch site and through the off-VM eval entry so a regression on any one
//! site is caught here.
//!
//! ## Why this matters
//!
//! Real OTP `.beam` files compiled from C-BIF declarations carry a body of
//! `erlang:nif_error(undef)`, the loader runs them only if no native BIF is
//! registered for the MFA. Pre-Phase-0 DREAM had a precedence asymmetry: the
//! `CallExt` site checked the BIF table first, but `apply` / `apply_last` /
//! `apply_fun` / the `erlang:apply/3` intercept checked the module table
//! first. Once D1b auto-loaded a real OTP module, those sites executed the
//! stub body and surfaced `undef`, the boot died on the first
//! `lists:member/2` (or any other shadowed BIF) reached through those paths.
//!
//! ## What this exercises
//!
//! A single committed fixture module `d1c_stub` is compiled with an exported
//! function `stub_fn/1` whose body is `erlang:nif_error(undef)`. A synthetic
//! native BIF `d1c_stub:stub_fn/1` is registered in the test's `BifTable` and
//! returns the atom `native_wins`. A caller module then invokes
//! `d1c_stub:stub_fn(_)` through each precedence-bearing dispatch site:
//!
//! - `CallExt`, non-tail external call.
//! - `CallExtOnly`, tail external call.
//! - `Apply`, `M:stub_fn(X)` with M a runtime argument.
//! - `ApplyLast`, tail variant of `Apply`.
//! - `CallFun` external, `F(X)` on `F = fun M:stub_fn/1` with M a
//!   runtime argument (`erlang:make_fun/3` + `call_fun2`).
//! - external fun through `lists:map/2`, a literal external fun invoked
//!   per element by the preloaded OTP `lists.beam` body's own `call_fun`.
//! - `erlang:apply/3` call, `apply(M, stub_fn, Args)`, M + Args runtime.
//! - `erlang:apply/3` tail, the explicit apply IS the function body.
//! - off-VM eval, the shared entry used by `Node::eval`, `Fiber::eval`, typed
//!   imports, the KA-3 file device, and native callbacks into BEAM.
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
//! `Raised` outcome, visible in the assertion message.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifFn, BifTable};
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, BifVisibility, ExceptionSpec, NativeCall, NativeOutcome,
};
use dreamvm_error::{Class, TrapCompletion};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::{CompletionSender, SelectedEvalCompletion, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{OwnedTerm, Pid};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use tokio::sync::oneshot;

/// The mise-pinned OTP 29.0.5 `erlc`, skip if absent.
fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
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
fn bif_stub_fn<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_atom(args, Atom::known("native_wins"))
        .expect("install native atom")
}

fn bif_trap_fn<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::TrapFuture(Box::pin(async {
        TrapCompletion::Resume(dreamvm_error::resume::return_build(|builder| {
            let value = builder.atom(Atom::known("native_trap_wins"))?;
            builder.select_result(value)
        }))
    }))
}

fn bif_raise_fn<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.raise(ExceptionSpec::Badarg)
        .expect("install native badarg")
}

/// Build a `BifTable` extended with the synthetic `d1c_stub:stub_fn/1` BIF.
fn build_bif_table_with_stub() -> BifTable {
    let mut table = BifTable::new();
    table.extend_entries(
        [
            ("stub_fn", 1, bif_stub_fn as BifFn),
            ("trap_fn", 0, bif_trap_fn as BifFn),
            ("raise_fn", 0, bif_raise_fn as BifFn),
        ]
        .map(|(function, arity, func)| BifRegistration {
            module: "d1c_stub",
            function,
            arity,
            func,
            cost_model: BifCostModel::Constant(1),
            cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        }),
    );
    table
}

/// The `d1c_stub` module atom as a spawn argument. Passing the module as a
/// runtime value is what keeps erlc from constant-folding the dynamic
/// dispatch shapes back into direct `call_ext` (see the module doc).
fn stub_module_atom() -> dreamvm_nif::SelectedEncodeSource {
    dreamvm_nif::SelectedEncodeSource::from_owned(Atom::known("d1c_stub"))
}

/// `[N]` as a spawn argument, the runtime args list for `erlang:apply/3`.
fn int_list(n: i64) -> dreamvm_nif::SelectedEncodeSource {
    dreamvm_nif::SelectedEncodeSource::from_owned(vec![n])
}

/// Build a scheduler with the BIF stub registered, register the caller
/// module, place `d1c_stub.beam` on the code path (NOT preloaded so the
/// auto-load hook fires), spawn `caller:run(Args...)`, return the
/// scheduler + entry pid.
fn setup(
    dir: &Path,
    caller_name: &str,
    args: Vec<dreamvm_nif::SelectedEncodeSource>,
) -> (Scheduler, Pid) {
    let mut sched = Scheduler::new(AtomTable::default(), build_bif_table_with_stub())
        .expect("qualified test VM clock");
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    // Preload otp/lists, the apply_fun-external precedence test below
    // uses lists:map/2, which is no longer a native intercept (the
    // user-module body in lists.beam dispatches the fun via CallFun).
    let lists_bytes = dreamvm_test_fixtures::fixture_bytes("otp/lists");
    let lists_repr = dreamvm_loader::parse_beam(lists_bytes).expect("parse otp/lists");
    let lists_module: DreamModule =
        lower(&lists_repr, &build_bif_table_with_stub()).expect("lower otp/lists");
    sched
        .activate_portable_module(std::sync::Arc::new(lists_module))
        .expect("activate exact lists owner");

    let caller_bytes = std::fs::read(dir.join(format!("{caller_name}.beam"))).unwrap();
    let caller_repr = dreamvm_loader::parse_beam(&caller_bytes).expect("parse caller");
    let caller_module: DreamModule =
        lower(&caller_repr, &build_bif_table_with_stub()).expect("lower caller");
    let caller_module = sched
        .activate_portable_module(std::sync::Arc::new(caller_module))
        .expect("activate exact caller owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let args = args
        .into_iter()
        .map(|argument| {
            let recipe = argument
                .seal_in(sched.vm_identity_domain())
                .expect("seal argument for scheduler VM");
            let (owned, plan) = recipe.into_parts();
            let (argument, retirement_incident) = sched.test_with_resident_ops(|residents| {
                residents.with_term_domain_lease(|lease| {
                    dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                        lease,
                        owned,
                        plan,
                        |atom: Atom| {
                            Ok::<_, core::convert::Infallible>(
                                dreamvm_term::atom_registry::intern_atom(&atom),
                            )
                        },
                    )
                    .unwrap_or_else(|_| panic!("build exact owned spawn argument"))
                })
            });
            assert!(!retirement_incident);
            argument
        })
        .collect();
    let entry = sched.spawn_activated_module(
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
    Exited(OwnedTerm),
    Raised,
    Drained,
}

fn drive(sched: &mut Scheduler, entry: &Pid) -> Outcome {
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
        Outcome::Exited(value) => assert_eq!(
            dreamvm_etf::owned_to_etf(value).unwrap(),
            EtfTerm::Atom(Atom::known("native_wins")),
            "{site}: native BIF must win over the stub"
        ),
        Outcome::Raised => panic!("{site}: process raised instead of dispatching the native BIF"),
        Outcome::Drained => panic!("{site}: run queue drained without an exit value"),
    }
}

/// Load the committed real-bytecode stub body, invoke the same MFA through the
/// off-VM eval substrate, and return the detached reply after driving the
/// scheduler.
fn host_eval(sched: &mut Scheduler, function: &str, args: Vec<i64>) -> SelectedEvalCompletion {
    let handle = sched.eval_handle();
    let alias = handle.mint_alias().expect("mint eval alias");
    let (tx, mut rx) = oneshot::channel();
    let sender = CompletionSender::new_eval(move |term| {
        let _ = tx.send(term);
    });
    handle
        .try_request(
            alias,
            sender,
            "d1c_stub".parse::<Atom>().expect("module atom"),
            function.parse::<Atom>().expect("function atom"),
            args.into_iter()
                .map(dreamvm_nif::SelectedEncodeSource::from_owned)
                .collect(),
        )
        .expect("eval queued");

    for _ in 0..10_000 {
        let _ = sched.run_one();
        match rx.try_recv() {
            Ok(term) => return term,
            Err(oneshot::error::TryRecvError::Empty) => {}
            Err(oneshot::error::TryRecvError::Closed) => {
                panic!("eval reply channel closed without a result")
            }
        }
    }
    panic!("host eval did not resolve within the slot budget")
}

fn expect_host_eval_return(reply: SelectedEvalCompletion, expected: &str, site: &str) {
    let SelectedEvalCompletion::Return(value) = reply else {
        panic!("{site}: eval must return its selected owned value, got {reply:?}");
    };
    assert_eq!(
        dreamvm_etf::owned_to_etf(value).unwrap(),
        EtfTerm::Atom(Atom::known(expected)),
        "{site}"
    );
}

fn expect_host_eval_badarg(reply: SelectedEvalCompletion) {
    let SelectedEvalCompletion::Raise {
        class,
        reason,
        stacktrace,
    } = reply
    else {
        panic!("eval must retain the selected exception, got {reply:?}");
    };
    assert_eq!(class, Class::Error);
    assert_eq!(
        dreamvm_etf::owned_to_etf(reason).unwrap(),
        EtfTerm::Atom(Atom::known("badarg"))
    );
    assert!(
        matches!(dreamvm_etf::owned_to_etf(stacktrace).unwrap(),
        EtfTerm::List { ref elements, .. } if !elements.is_empty()),
        "native raise must retain a non-empty stacktrace"
    );
}

#[test]
fn host_eval_preserves_native_precedence_traps_and_raises() {
    let bifs = build_bif_table_with_stub();
    let mut sched = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");

    expect_host_eval_return(
        host_eval(&mut sched, "stub_fn", vec![7]),
        "native_wins",
        "host eval without a loaded module",
    );

    let stub_repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("d1c_stub"))
        .expect("parse committed stub fixture");
    let stub_module = lower(&stub_repr, &build_bif_table_with_stub()).expect("lower stub fixture");
    sched
        .activate_portable_module(std::sync::Arc::new(stub_module))
        .expect("activate exact stub owner");

    expect_host_eval_return(
        host_eval(&mut sched, "stub_fn", vec![7]),
        "native_wins",
        "host eval over a loaded nif_error stub",
    );
    expect_host_eval_return(
        host_eval(&mut sched, "trap_fn", vec![]),
        "native_trap_wins",
        "host eval native trap",
    );
    expect_host_eval_badarg(host_eval(&mut sched, "raise_fn", vec![]));
}

/// CallExt (non-tail): the trailing `erlang:phash2/1` call pins the stub
/// call in non-tail position (a bare `case ... of V -> V end` is folded
/// into a tail call). Emits `{call_ext,1,{extfunc,d1c_stub,stub_fn,1}}`
/// (erlc -S verified).
#[test]
fn call_ext_prefers_native_bif_over_stub_body() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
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
    let (mut sched, entry) = setup(
        &dir,
        "d1c_callext",
        vec![dreamvm_nif::SelectedEncodeSource::from_owned(1_i64)],
    );
    expect_native_wins(drive(&mut sched, &entry), "CallExt");
    let _ = std::fs::remove_dir_all(&dir);
}

/// CallExtOnly (tail): the bare call is the function body. Emits
/// `{call_ext_only,1,{extfunc,d1c_stub,stub_fn,1}}` (erlc -S verified).
#[test]
fn call_ext_only_prefers_native_bif_over_stub_body() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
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
    let (mut sched, entry) = setup(
        &dir,
        "d1c_calltail",
        vec![dreamvm_nif::SelectedEncodeSource::from_owned(1_i64)],
    );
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
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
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
    let (mut sched, entry) = setup(
        &dir,
        "d1c_apply",
        vec![
            stub_module_atom(),
            dreamvm_nif::SelectedEncodeSource::from_owned(1_i64),
        ],
    );
    expect_native_wins(drive(&mut sched, &entry), "Apply");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `apply_last` (tail apply): runtime module atom, and the `erlang:phash2/1`
/// call BEFORE the dynamic tail call forces a live Y-frame so the tail apply
/// has something to deallocate. Emits `{apply_last,1,2}` (erlc -S verified).
#[test]
fn apply_last_prefers_native_bif_over_stub_body() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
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
        vec![
            stub_module_atom(),
            dreamvm_nif::SelectedEncodeSource::from_owned(1_i64),
        ],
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
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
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
    let (mut sched, entry) = setup(
        &dir,
        "d1c_callfun",
        vec![
            stub_module_atom(),
            dreamvm_nif::SelectedEncodeSource::from_owned(1_i64),
        ],
    );
    expect_native_wins(drive(&mut sched, &entry), "CallFun (external)");
    let _ = std::fs::remove_dir_all(&dir);
}

/// External fun through `lists:map/2`: the literal `fun d1c_stub:stub_fn/1`
/// survives erlc as `{literal,...}` passed to a non-tail
/// `{call_ext,2,{extfunc,lists,map,2}}` (erlc -S verified, incidentally
/// the only literal-extfun shape erlc does NOT fold). The preloaded OTP
/// `lists.beam` map body then invokes the literal external-fun closure per
/// element via its own `call_fun`, the path real OTP HO code takes, and a
/// latent badfun pre-Phase-0 (no fixture reached it before).
#[test]
fn apply_fun_external_prefers_native_bif_over_stub_body() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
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
    let (mut sched, entry) = setup(
        &dir,
        "d1c_applyfun",
        vec![dreamvm_nif::SelectedEncodeSource::from_owned(1_i64)],
    );
    expect_native_wins(drive(&mut sched, &entry), "lists:map (external fun)");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:apply/3` intercept: the explicit `apply(M, F, Args)` form goes
/// through the dispatch-loop intercept rather than the `apply` opcode;
/// but only when the module AND the args list are both runtime values (a
/// literal `apply(d1c_stub, stub_fn, [X])` constant-folds into a direct
/// call). M and Args arrive as spawn arguments and the trailing
/// `erlang:phash2/1` pins non-tail position. Emits
/// `{call_ext,3,{extfunc,erlang,apply,3}}` (erlc -S verified).
#[test]
fn erlang_apply_3_prefers_native_bif_over_stub_body() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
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
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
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
