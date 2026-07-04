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
//! Differential vs OTP: the outcome mirrors `catch module:function(args)` --
//!   - `native_cb_probe:add(7, 35)`  == `42`               (value verbatim)
//!   - `native_cb_probe:tag(9)`      == `{ok, 9}`          (compound term)
//!   - `catch native_cb_probe:boom()` == `{'EXIT', byebye}` (a raise, OTP catch)
//!   - an unresolvable target        == `{'EXIT', undef}`  (OTP undef shape)
//!
//! Skips when the pinned `erlc` is absent (the differential fixtures cannot be
//! generated), matching the repo's other erlc-gated tests.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::Scheduler;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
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
-export([add/2, tag/1, boom/0]).
add(A, B) -> A + B.
tag(X) -> {ok, X}.
boom() -> erlang:exit(byebye).
";

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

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
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower");
    sched.register_module(Arc::new(module));
    sched
}

fn atom(name: &str) -> Atom {
    name.parse::<Atom>().expect("valid atom")
}

/// Request `native_cb_probe:function(args)` through the native-callback handle,
/// then pump the scheduler until the one-shot result arrives.
fn native_apply(sched: &mut Scheduler, function: &str, args: Vec<EtfTerm>) -> EtfTerm {
    let handle = sched.native_callback_handle();
    let mut rx = handle
        .request(atom("native_cb_probe"), atom(function), args)
        .expect("request queued");

    for _ in 0..10_000 {
        let _ = sched.run_one();
        match rx.try_recv() {
            Ok(result) => return result,
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => continue,
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                panic!("native callback result channel closed with no value")
            }
        }
    }
    panic!("native callback for {function} did not resolve within the slot budget");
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
fn native_callback_unresolvable_target_yields_exit_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("undef");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // A function the probe does not export: {'EXIT', undef}.
    let result = native_apply(&mut sched, "does_not_exist", vec![]);
    match &result {
        EtfTerm::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(as_atom(&elems[0]), "EXIT");
            assert_eq!(as_atom(&elems[1]), "undef");
        }
        other => panic!("expected {{'EXIT', undef}}, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
