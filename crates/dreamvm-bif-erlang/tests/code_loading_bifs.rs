//! Tests for `erlang:prepare_loading/2` and
//! `erlang:has_prepared_code_on_load/1`.
//!
//! The suite covers:
//! - Happy path: a valid BEAM binary returns a sentinel-tagged tuple handle.
//! - `has_prepared_code_on_load/1`: returns false for a module without an
//!   on_load attribute, and true for one that has one (when erlc is present).
//! - badarg paths: wrong argument types, malformed sentinel tuple.
//! - Registration: each BIF is in its canonical dispatch pole.
//!
//! Tests that compile a small module use the OTP installation selected by
//! `DREAM_OTP_ROOT` or `erl` on `PATH`, and skip when `erlc` is unavailable.

#[path = "support/env_bif.rs"]
mod env_bif;
mod mock_interner;

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_bif_erlang::{BIF_REGISTRY, BifTable, ProcessBifKind, ProcessBifTable};
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn expect_term(br: NativeOutcome) -> Term {
    match br {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(_) => {
            unreachable!("Except is surfaced via the outer Err, not this arm")
        }
        NativeOutcome::Trap(_) => unreachable!(
            "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
        ),
        NativeOutcome::Yielding(_) => {
            unreachable!("code-loading BIFs do not yield CPU continuations")
        }
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    }
}

fn atom_term(name: &str) -> Term {
    let a = Atom::from_utf8(name.as_bytes()).expect("valid atom");
    Term::atom(a)
}

fn binary(bytes: Vec<u8>) -> Term {
    Term::binary(bytes)
}

fn find_bif(function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("erlang:{function}/{arity} not in BIF_REGISTRY"))
}

fn erlc_path() -> Option<PathBuf> {
    dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()
}

fn compile_to_beam(erlc: &Path, dir: &Path, name: &str, src: &str) -> Vec<u8> {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
    std::fs::read(dir.join(format!("{name}.beam"))).expect("read .beam")
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-code-loading-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

// ---------------------------------------------------------------------------
// Registration tests (no erlc needed)
// ---------------------------------------------------------------------------

#[test]
fn prepare_loading_2_is_in_registry() {
    let table = ProcessBifTable::new();
    let idx = table
        .lookup("erlang", "prepare_loading", 2)
        .expect("prepare_loading/2 must be in ProcessBifTable");
    assert_eq!(table.kind(idx), Some(ProcessBifKind::Env));
}

#[test]
fn has_prepared_code_on_load_1_is_in_registry() {
    let e = find_bif("has_prepared_code_on_load", 1);
    assert_eq!(e.module, "erlang");
    assert_eq!(e.function, "has_prepared_code_on_load");
    assert_eq!(e.arity, 1);
}

#[test]
fn prepare_loading_and_has_on_load_are_in_bif_table() {
    let process_table = ProcessBifTable::new();
    let prepare = process_table
        .lookup("erlang", "prepare_loading", 2)
        .expect("prepare_loading/2 must be in ProcessBifTable");
    assert_eq!(process_table.kind(prepare), Some(ProcessBifKind::Env));

    let table = BifTable::new();
    assert!(
        table
            .lookup("erlang", "has_prepared_code_on_load", 1)
            .is_some(),
        "has_prepared_code_on_load/1 must be in the BifTable"
    );
}

// ---------------------------------------------------------------------------
// prepare_loading/2 -- badarg paths (no erlc needed)
// ---------------------------------------------------------------------------

#[test]
fn prepare_loading_badarg_on_non_atom_module() {
    // First arg must be an atom.
    let result = env_bif::call(
        "erlang",
        "prepare_loading",
        2,
        &[Term::from(42_i64), binary(vec![0x46, 0x4F, 0x52, 0x31])],
    );
    assert!(
        matches!(result, dreamvm_error::NativeOutcome::Except(_)),
        "prepare_loading with non-atom module must badarg"
    );
    // Just verify it was a badarg-style error (error class, badarg reason).
    let exc = match result {
        dreamvm_error::NativeOutcome::Except(e) => e,
        other => panic!("expected an exception, got {other:?}"),
    };
    assert_eq!(
        exc.class,
        dreamvm_error::Class::Error,
        "must be error class"
    );
}

#[test]
fn prepare_loading_badarg_on_non_binary_beam() {
    // Second arg must be a binary.
    let result = env_bif::call(
        "erlang",
        "prepare_loading",
        2,
        &[atom_term("foo"), Term::from(42_i64)],
    );
    assert!(
        result.into_sync_result().is_err(),
        "prepare_loading with non-binary beam must badarg"
    );
}

#[test]
fn prepare_loading_returns_error_badfile_on_garbage_binary() {
    // Valid atom + invalid bytes -> {error, badfile}, not a raise.
    let result = env_bif::call(
        "erlang",
        "prepare_loading",
        2,
        &[atom_term("foo"), binary(vec![0xDE, 0xAD, 0xBE, 0xEF])],
    );
    let term = expect_term(result);
    match term.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => match (elems[0].view(), elems[1].view()) {
            (ReprView::Atom(e), ReprView::Atom(r)) => {
                assert_eq!(e.atom().as_str(), "error");
                assert_eq!(r.atom().as_str(), "badfile");
            }
            _ => panic!("expected {{error, badfile}}, got {term:?}"),
        },
        _ => panic!("expected 2-tuple {{error, badfile}}, got {term:?}"),
    }
}

// ---------------------------------------------------------------------------
// has_prepared_code_on_load/1 -- badarg paths (no erlc needed)
// ---------------------------------------------------------------------------

#[test]
fn has_prepared_code_on_load_badarg_on_non_tuple() {
    let entry = find_bif("has_prepared_code_on_load", 1);
    let result = (entry.func)(&[atom_term("not_a_handle")]);
    assert!(
        result.into_sync_result().is_err(),
        "has_prepared_code_on_load on non-tuple must badarg"
    );
}

#[test]
fn has_prepared_code_on_load_badarg_on_a_non_reference() {
    let entry = find_bif("has_prepared_code_on_load", 1);
    // Anything that is not a prepared-code reference must badarg -- including
    // the tuple shape DREAM's handle used to be.
    let handle = Term::tuple(vec![
        atom_term("$dream_prepared_code"),
        atom_term("foo"),
        binary(vec![]),
    ]);
    let result = (entry.func)(&[handle]);
    assert!(
        result.into_sync_result().is_err(),
        "has_prepared_code_on_load on a non-reference must badarg"
    );
}

/// A reference that names no live prepared-code entry (never prepared, or
/// already spent by `finish_loading/1`) is `badarg`, not a silent success.
#[test]
fn has_prepared_code_on_load_badarg_on_an_unknown_reference() {
    let stale = expect_term(env_bif::call("erlang", "make_ref", 0, &[]));
    assert!(stale.is_reference());

    let entry = find_bif("has_prepared_code_on_load", 1);
    let result = (entry.func)(&[stale]);
    assert!(
        result.into_sync_result().is_err(),
        "has_prepared_code_on_load on an unknown reference must badarg"
    );
}

// ---------------------------------------------------------------------------
// Happy paths -- require erlc
// ---------------------------------------------------------------------------

/// `prepare_loading/2` hands back a REFERENCE -- OTP's `prepared_code()` type.
///
/// OTP: `-opaque prepared_code() :: reference()` (`erlang.erl:394`), and
/// `erlang.erl`'s own `load_module/2` GUARDS on it (`Prep when
/// erlang:is_reference(Prep)`, `erlang.erl:7513`). DREAM used to return a
/// `{'$dream_prepared_code', Mod, Beam}` tuple, so `erlang:load_module/2` --
/// running real OTP bytecode -- raised `case_clause` where C BEAM returns
/// `{module, Mod}`.
#[test]
fn prepare_loading_on_valid_beam_returns_a_reference() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: reference OTP erlc is unavailable");
        return;
    };
    let dir = unique_tmpdir("prepare-loading");
    let bytes = compile_to_beam(
        &erlc,
        &dir,
        "pl_test_mod",
        "-module(pl_test_mod).\n-export([run/0]).\nrun() -> ok.\n",
    );

    let result = env_bif::call(
        "erlang",
        "prepare_loading",
        2,
        &[atom_term("pl_test_mod"), binary(bytes)],
    );
    let handle = expect_term(result);

    assert!(
        handle.is_reference(),
        "prepare_loading must return a reference (OTP's prepared_code()), got {handle:?}"
    );

    // The handle names the stashed image: has_prepared_code_on_load/1 reads it.
    let on_load = find_bif("has_prepared_code_on_load", 1);
    let answer = expect_term((on_load.func)(&[handle]));
    assert_eq!(
        answer,
        atom_term("false"),
        "pl_test_mod declares no on_load hook"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn has_prepared_code_on_load_false_for_plain_module() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: reference OTP erlc is unavailable");
        return;
    };
    let dir = unique_tmpdir("has-on-load-false");
    let bytes = compile_to_beam(
        &erlc,
        &dir,
        "no_on_load_mod",
        "-module(no_on_load_mod).\n-export([run/0]).\nrun() -> ok.\n",
    );

    let handle = expect_term(env_bif::call(
        "erlang",
        "prepare_loading",
        2,
        &[atom_term("no_on_load_mod"), binary(bytes)],
    ));

    let check = find_bif("has_prepared_code_on_load", 1);
    let result = expect_term((check.func)(&[handle]));
    match result.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "false",
            "module without on_load must return false"
        ),
        _ => panic!("expected false atom, got {result:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn has_prepared_code_on_load_true_for_on_load_module() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: reference OTP erlc is unavailable");
        return;
    };
    let dir = unique_tmpdir("has-on-load-true");
    // Compile a module that declares -on_load. `erlc` emits the `on_load`
    // instruction into the body of the designated function.
    let bytes = compile_to_beam(
        &erlc,
        &dir,
        "with_on_load_mod",
        "-module(with_on_load_mod).\n\
         -export([run/0]).\n\
         -on_load(my_on_load/0).\n\
         my_on_load() -> ok.\n\
         run() -> ok.\n",
    );

    let handle = expect_term(env_bif::call(
        "erlang",
        "prepare_loading",
        2,
        &[atom_term("with_on_load_mod"), binary(bytes)],
    ));

    let check = find_bif("has_prepared_code_on_load", 1);
    let result = expect_term((check.func)(&[handle]));
    match result.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "true",
            "module with on_load must return true"
        ),
        _ => panic!("expected true atom, got {result:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
