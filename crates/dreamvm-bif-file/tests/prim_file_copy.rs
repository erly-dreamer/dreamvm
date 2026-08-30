//! Tests for `prim_file:copy/3`.
//!
//! ## Test strategy
//!
//! Tests run off-slot with a tokio current-thread runtime in scope so the
//! `copy/3` body can reach `Handle::current()` and drives the async future
//! synchronously (same setup as `prim_file_sendfile.rs`).
//!
//! Each test uses the `prim_file:open/2` and `prim_file:close/1` BIF shims
//! to get real `#file_descriptor{module=prim_file}` terms, then passes them
//! to the `prim_file:copy/3` shim registered in `BIF_REGISTRY`.
//!
//! ## OTP references
//!
//! - `erts/preloaded/src/prim_file.erl:124` `copy/3`.
//! - `lib/kernel/src/file.erl:2141` `copy_opened_int/4`.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::io::{Read, Write};
use std::sync::OnceLock;

use dreamvm_bif_file::{BIF_REGISTRY, BifEntry};
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Tokio runtime
// ---------------------------------------------------------------------------

fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"))
}

// ---------------------------------------------------------------------------
// BIF lookup helpers
// ---------------------------------------------------------------------------

fn lookup_bif(module: &str, function: &str, arity: u32) -> &'static BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|e| e.module == module && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF {module}:{function}/{arity} not registered"))
}

// ---------------------------------------------------------------------------
// Term constructors
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("valid atom"))
}

fn int_term(n: i64) -> Term {
    Term::from(n)
}

fn binary_term(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}

fn list1(a: Term) -> Term {
    Term::cons(a, Term::nil())
}

/// Extract the inner `Term` from a `NativeOutcome`, panicking on `Trap`.
fn expect_bif_term(br: NativeOutcome) -> Term {
    match br {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(exc) => panic!("unexpected NativeOutcome::Except: {exc:?}"),
        NativeOutcome::Trap(_) => panic!("unexpected Trap off-slot"),
        NativeOutcome::Yielding(_) => panic!("unexpected Yielding off-slot"),
        NativeOutcome::ApplyFunCall { .. } => panic!("unexpected ApplyFunCall"),
        NativeOutcome::AwaitMailbox(_) => panic!("unexpected AwaitMailbox"),
    }
}

/// Unwrap `{ok, V}` from a reply term.
fn expect_ok(reply: Term) -> Term {
    if let ReprView::Tuple(elems) = reply.view() {
        assert_eq!(elems.len(), 2, "expected 2-tuple, got {reply:?}");
        assert_eq!(elems[0], atom_term("ok"), "expected ok, got {reply:?}");
        elems[1].clone()
    } else {
        panic!("expected ok tuple, got {reply:?}");
    }
}

// ---------------------------------------------------------------------------
// File fixture helpers
// ---------------------------------------------------------------------------

/// Create a file with `content`, open it for reading via the BIF, and return
/// the `#file_descriptor{}` term.
fn open_src(dir: &TempDir, name: &str, content: &[u8]) -> Term {
    let path = dir.path().join(name);
    let mut f = std::fs::File::create(&path).expect("create src file");
    f.write_all(content).expect("write src content");
    drop(f);

    open_file(dir, name, "read")
}

/// Create an empty file, open it for writing via the BIF, and return the
/// `#file_descriptor{}` term.
fn open_dst(dir: &TempDir, name: &str) -> Term {
    // Create the file (empty) so it exists for the open call.
    std::fs::File::create(dir.path().join(name)).expect("create dst file");
    open_file(dir, name, "write")
}

/// Open a file at `dir/name` in the given mode via `prim_file:open/2`.
fn open_file(dir: &TempDir, name: &str, mode: &str) -> Term {
    let open_bif = lookup_bif("prim_file", "open", 2);
    let path = dir.path().join(name);
    let path_term = binary_term(path.to_str().unwrap().as_bytes());
    let modes = list1(atom_term(mode));
    let reply = (open_bif.func)(&[path_term, modes]);
    expect_ok(expect_bif_term(reply))
}

fn close_fd(fd: &Term) {
    let close_bif = lookup_bif("prim_file", "close", 1);
    let _ = (close_bif.func)(std::slice::from_ref(fd));
}

/// Read the raw bytes of a file from disk (for asserting destination content).
fn read_dst_bytes(dir: &TempDir, name: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    std::fs::File::open(dir.path().join(name))
        .expect("open dst for read-back")
        .read_to_end(&mut buf)
        .expect("read dst");
    buf
}

// ---------------------------------------------------------------------------
// copy/3 helper
// ---------------------------------------------------------------------------

/// Call `prim_file:copy(Src, Dst, Length)` and return the `NativeOutcome`.
fn call_copy(src: &Term, dst: &Term, length: Term) -> NativeOutcome {
    let copy_bif = lookup_bif("prim_file", "copy", 3);
    (copy_bif.func)(&[src.clone(), dst.clone(), length])
}

/// Call `prim_file:copy` and return `{ok, N}` -> `N` or panic.
fn copy_ok(src: &Term, dst: &Term, length: Term) -> i64 {
    let reply = expect_bif_term(call_copy(src, dst, length));
    if let ReprView::Tuple(elems) = reply.view() {
        assert_eq!(elems.len(), 2, "expected 2-tuple, got {reply:?}");
        assert_eq!(elems[0], atom_term("ok"), "expected ok, got {reply:?}");
        if let ReprView::Int(n) = elems[1].view() {
            return n;
        }
    }
    panic!("expected {{ok, N}}, got {:?}", reply);
}

/// Call `prim_file:copy` and return the error reason atom or panic.
fn copy_err(src: &Term, dst: &Term, length: Term) -> String {
    let reply = expect_bif_term(call_copy(src, dst, length));
    if let ReprView::Tuple(elems) = reply.view() {
        assert_eq!(elems.len(), 2, "expected 2-tuple, got {reply:?}");
        assert_eq!(
            elems[0],
            atom_term("error"),
            "expected error, got {reply:?}"
        );
        if let ReprView::Atom(a) = elems[1].view() {
            return a.atom().as_str().to_owned();
        }
    }
    panic!("expected {{error, Reason}}, got {:?}", reply);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `prim_file:copy(Src, Dst, infinity)` copies the entire source file.
///
/// OTP: `prim_file.erl:127` guard `is_atom(Length)` covers `infinity`.
/// `file.erl:2139`: "atom() > integer()" -- the loop exits when `Length =< 0`
/// which is never true for an atom, so it runs until EOF.
#[test]
fn whole_file_copy_with_infinity() {
    let _guard = rt().enter();
    let dir = TempDir::new().unwrap();
    let content = b"hello from dreamvm prim_file:copy/3 test";

    let src = open_src(&dir, "src.bin", content);
    let dst = open_dst(&dir, "dst.bin");

    let n = copy_ok(&src, &dst, atom_term("infinity"));
    assert_eq!(n, content.len() as i64, "bytes-copied count mismatch");

    close_fd(&src);
    close_fd(&dst);

    let got = read_dst_bytes(&dir, "dst.bin");
    assert_eq!(got, content, "destination content must match source");
}

/// `prim_file:copy(Src, Dst, N)` copies exactly N bytes when source has more.
///
/// OTP `file.erl:2142`: loop uses `N = if Length > 65536 -> 65536; true -> Length end`.
/// We verify the byte count and destination content.
#[test]
fn partial_copy_exact_count() {
    let _guard = rt().enter();
    let dir = TempDir::new().unwrap();
    // 26 bytes: 'a'..'z'
    let content: Vec<u8> = (b'a'..=b'z').collect();

    let src = open_src(&dir, "src.bin", &content);
    let dst = open_dst(&dir, "dst.bin");

    let n = copy_ok(&src, &dst, int_term(10));
    assert_eq!(n, 10, "should copy exactly 10 bytes");

    close_fd(&src);
    close_fd(&dst);

    let got = read_dst_bytes(&dir, "dst.bin");
    assert_eq!(got, &content[..10], "partial copy content mismatch");
}

/// `prim_file:copy(Src, Dst, BigLength)` where Length exceeds the i61 immediate
/// range copies the whole file -- the bignum Length is a valid cap, not badarg.
///
/// ADR 0013: an i64 past the i61 boundary is a boxed bignum (ReprView::BigInt),
/// not ReprView::Int. Pre-fix `copy/3` matched only ReprView::Int and wrongly
/// badarg'd. Probed on OTP 29.0.5: `file:copy(Src, Dst, 1 bsl 61)` returns
/// `{ok, 11}` for an 11-byte file (Length caps at EOF).
#[test]
fn copy_large_bignum_length_copies_to_eof() {
    let _guard = rt().enter();
    let dir = TempDir::new().unwrap();
    let content = b"hello from dreamvm prim_file:copy/3 bignum-length test";

    let src = open_src(&dir, "src.bin", content);
    let dst = open_dst(&dir, "dst.bin");

    let big = int_term(1 << 61); // boxed bignum Length argument
    assert!(
        matches!(big.view(), ReprView::BigInt(_)),
        "test premise: 2^61 must be a boxed bignum"
    );
    let n = copy_ok(&src, &dst, big);
    assert_eq!(
        n,
        content.len() as i64,
        "bignum Length must cap at EOF, copying the whole file"
    );

    close_fd(&src);
    close_fd(&dst);

    let got = read_dst_bytes(&dir, "dst.bin");
    assert_eq!(got, content, "destination content must match source");
}

/// When source reaches EOF before `Length` bytes, return `{ok, actual}`.
///
/// OTP `file.erl:2150`: "Got less than asked for - must be end of file"
/// -> `{ok, Copied+M}` where `M < N`.
#[test]
fn eof_reached_before_limit() {
    let _guard = rt().enter();
    let dir = TempDir::new().unwrap();
    let content = b"short"; // 5 bytes

    let src = open_src(&dir, "src.bin", content);
    let dst = open_dst(&dir, "dst.bin");

    // Request 1000 bytes -- only 5 exist.
    let n = copy_ok(&src, &dst, int_term(1000));
    assert_eq!(n, 5, "should report 5 bytes actually copied");

    close_fd(&src);
    close_fd(&dst);

    let got = read_dst_bytes(&dir, "dst.bin");
    assert_eq!(got, content, "destination must contain the full source");
}

/// A closed source fd returns `{error, einval}`.
///
/// OTP `prim_file:copy/3` (`erts/preloaded/src/prim_file.erl:124`) delegates to
/// `file:copy_opened/3`, which drives `file:read/2` + `file:write/2` on the live
/// handles. On a CLOSED handle the prim_file NIF's `file_handle_wrapper` returns
/// `{error, einval}` (`erts/emulator/nifs/common/prim_file_nif.c:339-354`),
/// which the copy loop surfaces unchanged. DREAM detects the closed handle
/// before entering the async path.
#[test]
fn closed_src_fd_returns_einval() {
    let _guard = rt().enter();
    let dir = TempDir::new().unwrap();

    let src = open_src(&dir, "src.bin", b"data");
    let dst = open_dst(&dir, "dst.bin");

    // Close the source handle before calling copy.
    close_fd(&src);

    let reason = copy_err(&src, &dst, atom_term("infinity"));
    assert_eq!(reason, "einval", "closed src fd must yield einval");

    close_fd(&dst);
}

/// A closed destination fd returns `{error, einval}`.
#[test]
fn closed_dst_fd_returns_einval() {
    let _guard = rt().enter();
    let dir = TempDir::new().unwrap();

    let src = open_src(&dir, "src.bin", b"data");
    let dst = open_dst(&dir, "dst.bin");

    // Close the destination handle before calling copy.
    close_fd(&dst);

    let reason = copy_err(&src, &dst, atom_term("infinity"));
    assert_eq!(reason, "einval", "closed dst fd must yield einval");

    close_fd(&src);
}

/// `prim_file:copy/3` is registered in `BIF_REGISTRY` with arity 3.
#[test]
fn copy_3_is_registered() {
    let entry = lookup_bif("prim_file", "copy", 3);
    assert_eq!(entry.module, "prim_file");
    assert_eq!(entry.function, "copy");
    assert_eq!(entry.arity, 3);
}
