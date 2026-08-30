//! Tests for `prim_file:position/2` seek semantics.
//!
//! ## OTP contract (probed on OTP 29.0.5)
//!
//! `prim_file:position(Fd, Location)` maps `Location` to an `lseek(2)` call:
//! - `{bof, N}` / bare `N`  -> `lseek(fd, N, SEEK_SET)`
//! - `{cur, N}`             -> `lseek(fd, N, SEEK_CUR)`
//! - `{eof, N}`             -> `lseek(fd, N, SEEK_END)`
//!
//! Crucially, OTP passes the *signed* offset straight to `lseek` for the
//! absolute-seek case too. A negative absolute seek (`{bof, -1}`, bare `-5`)
//! is therefore not a `badarg` at the Erlang layer -- it reaches `lseek`,
//! which returns `EINVAL`, and the caller observes `{error, einval}`.
//!
//! OTP source: `erts/preloaded/src/prim_file.erl:316-325` (clauses) ->
//! `seek_nif/3` -> `erts/emulator/nifs/common/prim_file_nif.c:782`
//! (`seek_nif_impl`, `enif_get_int64`) -> `unix_prim_file.c:508`
//! (`efile_seek`: `lseek(u->fd, offset, whence)`; negative SEEK_SET -> EINVAL).
//!
//! Differential evidence (OTP 29.0.5, fresh fd per probe):
//! ```text
//! {cur,-100} -> {error,einval}
//! {eof,-100} -> {error,einval}
//! {bof,-1}   -> {error,einval}
//! -5         -> {error,einval}
//! ```
//!
//! The bug: DREAM's `parse_location` rejected a negative absolute offset with
//! `badarg` *before* the seek. The shim wrapper surfaced that as an exception,
//! crashing the io-server -> `{error, terminated}` rather than `{error,
//! einval}`. The `cur`/`eof` paths already matched because their negative
//! offsets reached `lseek` (which produced `einval`); only the `bof` /
//! bare-integer absolute path diverged.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::io::Write;
use std::sync::OnceLock;

use dreamvm_bif_file::{BIF_REGISTRY, BifEntry};
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;
use tempfile::TempDir;

fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"))
}

fn lookup_bif(module: &str, function: &str, arity: u32) -> &'static BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|e| e.module == module && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF {module}:{function}/{arity} not registered"))
}

fn atom_term(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("valid atom"))
}

fn int_term(n: i64) -> Term {
    Term::from(n)
}

fn binary_term(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}

fn tuple2(a: Term, b: Term) -> Term {
    Term::tuple(vec![a, b])
}

fn list1(a: Term) -> Term {
    Term::cons(a, Term::nil())
}

fn expect_bif_term(br: NativeOutcome) -> Term {
    match br {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(exc) => panic!("unexpected NativeOutcome::Except: {exc:?}"),
        NativeOutcome::Trap(fut) => rt().block_on(fut).expect("trap future ok"),
        NativeOutcome::Yielding(_) => panic!("unexpected Yielding in file position test"),
        NativeOutcome::ApplyFunCall { .. } => panic!("unexpected ApplyFunCall"),
        NativeOutcome::AwaitMailbox(_) => panic!("unexpected AwaitMailbox"),
    }
}

fn expect_ok(reply: &Term) -> Term {
    if let ReprView::Tuple(elems) = reply.view() {
        assert_eq!(elems.len(), 2, "expected 2-tuple, got {reply:?}");
        assert_eq!(elems[0], atom_term("ok"), "expected ok, got {reply:?}");
        elems[1].clone()
    } else {
        panic!("expected ok tuple, got {reply:?}");
    }
}

/// Open `dir/name` (10 bytes of content) read-write and return the fd term.
fn open_rw(dir: &TempDir, name: &str) -> Term {
    let path = dir.path().join(name);
    let mut f = std::fs::File::create(&path).expect("create file");
    f.write_all(b"0123456789").expect("write content");
    drop(f);

    let open_bif = lookup_bif("prim_file", "open", 2);
    let path_term = binary_term(path.to_str().unwrap().as_bytes());
    let modes = Term::cons(atom_term("read"), list1(atom_term("write")));
    let reply = (open_bif.func)(&[path_term, modes]);
    expect_ok(&expect_bif_term(reply))
}

/// `prim_file:position(Fd, Loc)` reply term.
fn position(fd: &Term, loc: Term) -> Term {
    let bif = lookup_bif("prim_file", "position", 2);
    let reply = (bif.func)(&[fd.clone(), loc]);
    expect_bif_term(reply)
}

fn close_fd(fd: &Term) {
    let bif = lookup_bif("prim_file", "close", 1);
    let _ = (bif.func)(std::slice::from_ref(fd));
}

// ---------------------------------------------------------------------------
// Positive-offset / relative seeks (regression guard for the happy path)
// ---------------------------------------------------------------------------

#[test]
fn position_absolute_and_relative_seeks_match_otp() {
    let _g = rt().enter();
    let dir = TempDir::new().expect("tempdir");
    let fd = open_rw(&dir, "f.dat");

    // {bof, 3} -> 3
    assert_eq!(
        position(&fd, tuple2(atom_term("bof"), int_term(3))),
        tuple2(atom_term("ok"), int_term(3)),
    );
    // {cur, 2} -> 5
    assert_eq!(
        position(&fd, tuple2(atom_term("cur"), int_term(2))),
        tuple2(atom_term("ok"), int_term(5)),
    );
    // {eof, 0} -> 10 (file is 10 bytes)
    assert_eq!(
        position(&fd, tuple2(atom_term("eof"), int_term(0))),
        tuple2(atom_term("ok"), int_term(10)),
    );
    // {eof, 5} -> 15 (seeking past EOF is allowed)
    assert_eq!(
        position(&fd, tuple2(atom_term("eof"), int_term(5))),
        tuple2(atom_term("ok"), int_term(15)),
    );
    // bare 7 == {bof, 7} -> 7
    assert_eq!(
        position(&fd, int_term(7)),
        tuple2(atom_term("ok"), int_term(7)),
    );

    close_fd(&fd);
}

// ---------------------------------------------------------------------------
// Negative absolute seeks -> {error, einval}, NOT a crash (the bug)
// ---------------------------------------------------------------------------

#[test]
fn position_negative_bof_tuple_is_einval_not_terminated() {
    let _g = rt().enter();
    let dir = TempDir::new().expect("tempdir");
    let fd = open_rw(&dir, "f.dat");

    // {bof, -1}: OTP -> {error, einval} (lseek with negative SEEK_SET offset).
    let reply = position(&fd, tuple2(atom_term("bof"), int_term(-1)));
    assert_eq!(
        reply,
        tuple2(atom_term("error"), atom_term("einval")),
        "negative {{bof, N}} must surface lseek's einval, not crash the io-server",
    );

    close_fd(&fd);
}

#[test]
fn position_bare_negative_integer_is_einval_not_terminated() {
    let _g = rt().enter();
    let dir = TempDir::new().expect("tempdir");
    let fd = open_rw(&dir, "f.dat");

    // bare -5 == {bof, -5}: OTP -> {error, einval}.
    let reply = position(&fd, int_term(-5));
    assert_eq!(
        reply,
        tuple2(atom_term("error"), atom_term("einval")),
        "bare negative offset must surface lseek's einval, not crash the io-server",
    );

    close_fd(&fd);
}

#[test]
fn position_negative_cur_and_eof_stay_einval() {
    let _g = rt().enter();
    let dir = TempDir::new().expect("tempdir");
    let fd = open_rw(&dir, "f.dat");

    // These already matched OTP; guard against a regression in the fix.
    assert_eq!(
        position(&fd, tuple2(atom_term("cur"), int_term(-100))),
        tuple2(atom_term("error"), atom_term("einval")),
    );
    assert_eq!(
        position(&fd, tuple2(atom_term("eof"), int_term(-100))),
        tuple2(atom_term("error"), atom_term("einval")),
    );

    close_fd(&fd);
}
