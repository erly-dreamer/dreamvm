//! End-to-end proof of the native-callback-into-BEAM primitive
//! (`Scheduler::native_callback_handle` -> `HostOp::ApplyMfaNative` -> transient
//! applier -> one-shot result sink).
//!
//! This exercises the SUBSTRATE PRIMITIVE the same shape a real native consumer
//! (a rustls `sni_fun` hook, the dist coordinator's `epmd_module` dispatch, a
//! socket `select` resolver) uses: a native site holds a `NativeCallbackHandle`,
//! calls it mid-operation to apply an Erlang MFA on the VM, and resumes with the
//! result. Here the "native site" is the test body driving the run loop; the
//! applied code is a REAL `.beam` fixture compiled by the `mise`-pinned OTP 29
//! `erlc`, evaluated on a REAL `Scheduler` through the REAL `HostOp` drain +
//! transient-applier machinery. Nothing about the primitive is stubbed.
//!
//! Differential vs OTP: loaded, resolvable outcomes mirror
//! `catch module:function(args)`:
//!   - `native_cb_probe:add(7, 35)`  == `42`               (value verbatim)
//!   - `native_cb_probe:tag(9)`      == `{ok, 9}`          (compound term)
//!   - `catch native_cb_probe:boom()` == `{'EXIT', byebye}` (a raise, OTP catch)
//!
//! The default runtime also returns the OTP `undef` shape for an unresolved
//! target. Selected unresolved-target parity remains a later lifecycle cut and
//! currently closes the result receiver.
//!
//! Skips when the pinned `erlc` is absent (the differential fixtures cannot be
//! generated), matching the repo's other erlc-gated tests.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_sched::Scheduler;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-native-cb-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

const PROBE_SRC: &str = "\
-module(native_cb_probe).
-export([add/2, tag/1, boom/0, make_incr/0, make_adder/1, make_external/0, make_exiter/0]).
add(A, B) -> A + B.
tag(X) -> {ok, X}.
boom() -> erlang:exit(byebye).
make_incr() -> fun(X) -> X + 1 end.
make_adder(N) -> fun(X) -> X + N end.
make_external() -> fun erlang:length/1.
make_exiter() -> fun() -> erlang:exit(kaboom) end.
";

/// Build a scheduler with `native_cb_probe` loaded and return it.
fn scheduler_with_probe(dir: &Path, erlc: &Path) -> Scheduler {
    // Compile the probe fixture against the pinned OTP.
    let erl = dir.join("native_cb_probe.erl");
    std::fs::write(&erl, PROBE_SRC).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for native_cb_probe");

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let bytes = std::fs::read(dir.join("native_cb_probe.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower");
    sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact callback owner");
    sched
}

fn atom(name: &str) -> Atom {
    name.parse::<Atom>().expect("valid atom")
}

/// Pump the scheduler until the native-callback one-shot `rx` yields a value.
fn pump_until(sched: &mut Scheduler, mut rx: dreamvm_sched::NativeCallbackReceiver) -> EtfTerm {
    for _ in 0..10_000 {
        let _ = sched.run_one();
        match rx.try_recv() {
            Ok(result) => return result,
            Err(dreamvm_sched::NativeCallbackTryRecvError::Empty) => continue,
            Err(dreamvm_sched::NativeCallbackTryRecvError::Closed) => {
                panic!("native callback result channel closed with no value")
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Err(dreamvm_sched::NativeCallbackTryRecvError::Projection(error)) => {
                panic!("native callback result projection failed: {error}")
            }
        }
    }
    panic!("native callback did not resolve within the slot budget");
}

/// Request `native_cb_probe:function(args)` through the native-callback handle,
/// then pump the scheduler until the one-shot result arrives.
fn native_apply(sched: &mut Scheduler, function: &str, args: Vec<EtfTerm>) -> EtfTerm {
    let handle = sched.native_callback_handle();
    let rx = handle
        .request(atom("native_cb_probe"), atom(function), args)
        .expect("request queued");
    pump_until(sched, rx)
}

/// Apply the CLOSURE `fun` (an ETF-encoded fun) to `args` through the
/// native-callback handle's fun path, then pump until the result arrives.
fn native_apply_fun(sched: &mut Scheduler, fun: EtfTerm, args: Vec<EtfTerm>) -> EtfTerm {
    let handle = sched.native_callback_handle();
    let rx = handle.request_fun(fun, args).expect("fun request queued");
    pump_until(sched, rx)
}

fn as_int(t: &EtfTerm) -> i64 {
    match t {
        EtfTerm::SmallInteger(n) => i64::from(*n),
        EtfTerm::Integer(n) => i64::from(*n),
        other => panic!("expected an integer, got {other:?}"),
    }
}

fn as_atom(t: &EtfTerm) -> &str {
    match t {
        EtfTerm::Atom(a) => a.as_str(),
        other => panic!("expected an atom, got {other:?}"),
    }
}

#[test]
fn native_callback_applies_beam_mfa_and_resumes_with_the_value() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("value");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // add(7, 35) == 42, applied on the VM from the native site.
    let result = native_apply(
        &mut sched,
        "add",
        vec![EtfTerm::SmallInteger(7), EtfTerm::SmallInteger(35)],
    );
    assert_eq!(as_int(&result), 42, "native apply of add/2 must return 42");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn native_callback_returns_a_compound_term() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("compound");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // tag(9) == {ok, 9}.
    let result = native_apply(&mut sched, "tag", vec![EtfTerm::SmallInteger(9)]);
    match &result {
        EtfTerm::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(as_atom(&elems[0]), "ok");
            assert_eq!(as_int(&elems[1]), 9);
        }
        other => panic!("expected {{ok, 9}}, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn native_callback_delivers_exit_shape_on_a_raise() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("raise");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // catch native_cb_probe:boom() == {'EXIT', byebye} (OTP catch semantics).
    let result = native_apply(&mut sched, "boom", vec![]);
    match &result {
        EtfTerm::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(as_atom(&elems[0]), "EXIT");
            assert_eq!(as_atom(&elems[1]), "byebye");
        }
        other => panic!("expected {{'EXIT', byebye}}, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn native_callback_unresolvable_target_yields_exit_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("undef");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // A function the probe does not export: the OTP apply shape
    // `{'EXIT', {undef, [{M, F, Args, []} | _]}}` naming the target.
    let result = native_apply(&mut sched, "does_not_exist", vec![]);
    match &result {
        EtfTerm::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(as_atom(&elems[0]), "EXIT");
            let EtfTerm::Tuple(reason) = &elems[1] else {
                panic!("expected {{undef, Trace}}, got {:?}", elems[1]);
            };
            assert_eq!(as_atom(&reason[0]), "undef");
            let EtfTerm::List { elements, .. } = &reason[1] else {
                panic!("expected a stacktrace list, got {:?}", reason[1]);
            };
            let EtfTerm::Tuple(mfa) = &elements[0] else {
                panic!(
                    "expected an {{M, F, Args, []}} frame, got {:?}",
                    elements[0]
                );
            };
            assert_eq!(as_atom(&mfa[1]), "does_not_exist");
        }
        other => panic!("expected {{'EXIT', {{undef, Trace}}}}, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_unresolvable_target_closes_until_lifecycle_parity_lands() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("selected-undef");
    let mut sched = scheduler_with_probe(&dir, &erlc);
    let mut receiver = sched
        .native_callback_handle()
        .request(atom("native_cb_probe"), atom("missing_export"), Vec::new())
        .expect("the selected unresolved request enters the scheduler");
    for _ in 0..10_000 {
        let _ = sched.run_one();
        match receiver.try_recv() {
            Err(dreamvm_sched::NativeCallbackTryRecvError::Empty) => continue,
            Err(dreamvm_sched::NativeCallbackTryRecvError::Closed) => {
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
            Err(dreamvm_sched::NativeCallbackTryRecvError::Projection(error)) => {
                panic!("an unresolved target must not project a result: {error}")
            }
            Ok(result) => panic!("selected unresolved parity is not implemented: {result:?}"),
        }
    }
    panic!("selected unresolved target did not close within the slot budget");
}

// ---------------------------------------------------------------------------
// Fun (CLOSURE) form -- HostOp::ApplyFunNative. Proves the primitive can apply
// a real fun VALUE (the `sni_fun` / `verify_fun` shape), not just an M:F.
// ---------------------------------------------------------------------------

/// The closure-apply spine: a native site obtains a REAL fun from the VM
/// (`native_cb_probe:make_incr()` -> `fun(X) -> X + 1 end`), then hands that fun
/// straight back through the handle's fun path (`apply Fun(41)`) and resumes
/// with `42`. This is exactly the round-trip a `sni_fun` consumer makes: a live
/// closure crosses the native boundary as ETF and is applied on the VM. Before
/// `HostOp::ApplyFunNative` this surfaced as `{'EXIT', undef}` (the handle's
/// wire-decoded fun was not resolved to callable code).
#[test]
fn native_callback_applies_a_real_closure_and_resumes_with_the_value() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("closure-value");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // Step 1: get `fun(X) -> X + 1 end` from the VM as an ETF fun term.
    let incr_fun = native_apply(&mut sched, "make_incr", vec![]);
    assert!(
        matches!(incr_fun, EtfTerm::NewFun(_)),
        "make_incr/0 must yield a NEW_FUN_EXT closure, got {incr_fun:?}"
    );

    // Step 2: apply that closure to 41 through the native fun path -> 42.
    let result = native_apply_fun(&mut sched, incr_fun, vec![EtfTerm::SmallInteger(41)]);
    assert_eq!(
        as_int(&result),
        42,
        "applying fun(X)->X+1 end to 41 must return 42"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A closure that CAPTURES a free variable must apply with its environment
/// intact: `make_adder(10)` yields `fun(X) -> X + N end` closing over `N = 10`,
/// so applying it to `5` returns `15`. This pins the closure calling convention
/// the fun applier relies on (args in `X[0..arity]`, captured env in
/// `X[arity..]`).
#[test]
fn native_callback_applies_a_closure_with_captured_environment() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("closure-env");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // make_adder(10) -> fun(X) -> X + 10 end.
    let adder = native_apply(&mut sched, "make_adder", vec![EtfTerm::SmallInteger(10)]);
    assert!(
        matches!(adder, EtfTerm::NewFun(_)),
        "make_adder/1 must yield a NEW_FUN_EXT closure, got {adder:?}"
    );

    // Apply it to 5 -> 5 + 10 == 15 (captured N == 10).
    let result = native_apply_fun(&mut sched, adder, vec![EtfTerm::SmallInteger(5)]);
    assert_eq!(
        as_int(&result),
        15,
        "applying fun(X)->X+N end (N=10) to 5 must return 15"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// An external fun keeps its exact module, function, and argument order.
#[test]
fn native_callback_applies_an_external_fun_mfa() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("external-fun");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    let external = native_apply(&mut sched, "make_external", vec![]);
    assert!(
        matches!(external, EtfTerm::Export(_)),
        "make_external/0 must yield an EXPORT_EXT fun, got {external:?}"
    );
    let list = EtfTerm::List {
        elements: vec![
            EtfTerm::SmallInteger(1),
            EtfTerm::SmallInteger(2),
            EtfTerm::SmallInteger(3),
        ],
        tail: Box::new(EtfTerm::Nil),
    };
    let result = native_apply_fun(&mut sched, external, vec![list]);
    assert_eq!(as_int(&result), 3, "fun erlang:length/1 must return 3");

    let _ = std::fs::remove_dir_all(&dir);
}

/// A raising closure delivers the OTP `catch` shape through the fun path:
/// `catch (fun() -> erlang:exit(kaboom) end)()` == `{'EXIT', kaboom}`.
#[test]
fn native_callback_closure_delivers_exit_shape_on_a_raise() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("closure-raise");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    let exiter = native_apply(&mut sched, "make_exiter", vec![]);
    let result = native_apply_fun(&mut sched, exiter, vec![]);
    match &result {
        EtfTerm::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(as_atom(&elems[0]), "EXIT");
            assert_eq!(as_atom(&elems[1]), "kaboom");
        }
        other => panic!("expected {{'EXIT', kaboom}}, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
