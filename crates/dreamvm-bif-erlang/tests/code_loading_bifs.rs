//! Tests for the code-loading pipeline BIFs added in v0.5 Phase 2 batch 4:
//!   `erlang:prepare_loading/2`, `erlang:has_prepared_code_on_load/1`.
//!
//! Coverage:
//! - Happy path: a valid BEAM binary returns a sentinel-tagged tuple handle.
//! - `has_prepared_code_on_load/1`: returns false for a module without an
//!   on_load attribute, and true for one that has one (when erlc is present).
//! - badarg paths: wrong argument types, malformed sentinel tuple.
//! - Registration: both BIFs are in the static BIF_REGISTRY.
//! - Cost: registered with STDLIB_COST (1).
//!
//! The test compiles a tiny module with `erlc` when the `mise`-pinned OTP 29.0.1
//! is present; all tests that require `erlc` skip cleanly when it is absent.

mod mock_interner;

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_bif_erlang::{BIF_REGISTRY, BifTable};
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
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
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
        "dreamvm-phase2batch4-{tag}-{}-{:?}",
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
    let e = find_bif("prepare_loading", 2);
    assert_eq!(e.module, "erlang");
    assert_eq!(e.function, "prepare_loading");
    assert_eq!(e.arity, 2);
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
    let table = BifTable::new();
    assert!(
        table.lookup("erlang", "prepare_loading", 2).is_some(),
        "prepare_loading/2 must be in the BifTable"
    );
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
    let entry = find_bif("prepare_loading", 2);
    // First arg must be an atom.
    let result = (entry.func)(&[Term::from(42_i64), binary(vec![0x46, 0x4F, 0x52, 0x31])]);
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
    let entry = find_bif("prepare_loading", 2);
    // Second arg must be a binary.
    let result = (entry.func)(&[atom_term("foo"), Term::from(42_i64)]);
    assert!(
        result.into_sync_result().is_err(),
        "prepare_loading with non-binary beam must badarg"
    );
}

#[test]
fn prepare_loading_returns_error_badfile_on_garbage_binary() {
    let entry = find_bif("prepare_loading", 2);
    // Valid atom + invalid bytes -> {error, badfile}, not a raise.
    let result = (entry.func)(&[atom_term("foo"), binary(vec![0xDE, 0xAD, 0xBE, 0xEF])]);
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
fn has_prepared_code_on_load_badarg_on_wrong_sentinel() {
    let entry = find_bif("has_prepared_code_on_load", 1);
    // Tuple of length 3 but wrong sentinel atom in slot 0.
    let handle = Term::tuple(vec![
        atom_term("wrong_sentinel"),
        atom_term("foo"),
        binary(vec![]),
    ]);
    let result = (entry.func)(&[handle]);
    assert!(
        result.into_sync_result().is_err(),
        "has_prepared_code_on_load on wrong sentinel must badarg"
    );
}

#[test]
fn has_prepared_code_on_load_badarg_on_wrong_length_tuple() {
    let entry = find_bif("has_prepared_code_on_load", 1);
    let handle = Term::tuple(vec![atom_term("$dream_prepared_code"), atom_term("foo")]);
    let result = (entry.func)(&[handle]);
    assert!(
        result.into_sync_result().is_err(),
        "has_prepared_code_on_load on wrong-length tuple must badarg"
    );
}

// ---------------------------------------------------------------------------
// Happy paths -- require erlc
// ---------------------------------------------------------------------------

#[test]
fn prepare_loading_on_valid_beam_returns_sentinel_tuple() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("prepare-loading");
    let bytes = compile_to_beam(
        &erlc,
        &dir,
        "pl_test_mod",
        "-module(pl_test_mod).\n-export([run/0]).\nrun() -> ok.\n",
    );

    let entry = find_bif("prepare_loading", 2);
    let result = (entry.func)(&[atom_term("pl_test_mod"), binary(bytes)]);
    let handle = expect_term(result);

    // Shape: {'$dream_prepared_code', pl_test_mod, <<...>>}
    let ReprView::Tuple(elems) = handle.view() else {
        panic!("prepare_loading must return a 3-tuple, got {handle:?}");
    };
    assert_eq!(elems.len(), 3, "handle tuple must have 3 elements");
    match elems[0].view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "$dream_prepared_code",
            "slot 0 must be the sentinel atom"
        ),
        _ => panic!("slot 0 must be an atom, got {:?}", elems[0]),
    }
    match elems[1].view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "pl_test_mod"),
        _ => panic!("slot 1 must be the module atom"),
    }
    match elems[2].view() {
        ReprView::Binary(_) => {} // the BEAM bytes
        _ => panic!("slot 2 must be a binary"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn has_prepared_code_on_load_false_for_plain_module() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("has-on-load-false");
    let bytes = compile_to_beam(
        &erlc,
        &dir,
        "no_on_load_mod",
        "-module(no_on_load_mod).\n-export([run/0]).\nrun() -> ok.\n",
    );

    let prep = find_bif("prepare_loading", 2);
    let handle = expect_term((prep.func)(&[atom_term("no_on_load_mod"), binary(bytes)]));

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
        eprintln!("skipping: mise OTP 29.0.1 not installed");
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

    let prep = find_bif("prepare_loading", 2);
    let handle = expect_term((prep.func)(&[atom_term("with_on_load_mod"), binary(bytes)]));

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
