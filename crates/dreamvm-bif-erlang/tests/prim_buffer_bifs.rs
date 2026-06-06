//! Behavioural tests for the `prim_buffer:*` NIFs (v0.6).
//!
//! `prim_buffer` is the mutable byte buffer underlying `file:read_line/1`
//! and other buffered I/O paths. All calls route through the real `BifTable`
//! and the opaque resource term is threaded exactly as Erlang code does it.
//!
//! OTP semantics pinned against OTP source:
//! - `erts/preloaded/src/prim_buffer.erl`
//! - `erts/emulator/nifs/common/prim_buffer_nif.c`

use dreamvm_bif_erlang::BifTable;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn binary(bytes: &[u8]) -> Term {
    Term(Repr::Binary(bytes.to_vec()))
}

fn nil() -> Term {
    Term(Repr::Nil)
}

fn list(elems: Vec<Term>) -> Term {
    let mut acc = nil();
    for e in elems.into_iter().rev() {
        acc = Term(Repr::Cons(Box::new((e, acc))));
    }
    acc
}

/// Dispatch a `prim_buffer:Fn/arity` call through the real table.
fn call(table: &BifTable, func: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let bif_ref = table
        .lookup("prim_buffer", func, args.len() as u32)
        .unwrap_or_else(|| panic!("prim_buffer:{func}/{} not registered", args.len()));
    table.dispatch(bif_ref, args).map(|br| match br {
        dreamvm_error::BifReturn::Term(t) => t,
        dreamvm_error::BifReturn::Trap(_) => {
            unreachable!("unexpected Trap from non-trapping BIF")
        }
        dreamvm_error::BifReturn::ApplyFunCall { .. } => {
            unreachable!("unexpected ApplyFunCall from prim_buffer BIF")
        }
    })
}

/// `prim_buffer:new()` -- panics on error.
fn new_buf(t: &BifTable) -> Term {
    call(t, "new", &[]).expect("prim_buffer:new must succeed")
}

/// Read the `size` of the buffer as a Rust `usize`.
fn buf_size(t: &BifTable, buf: &Term) -> usize {
    match call(t, "size", std::slice::from_ref(buf))
        .expect("size")
        .into_repr()
    {
        Repr::Int(n) => n as usize,
        other => panic!("size returned non-int: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// new/0 -- shape
// ---------------------------------------------------------------------------

#[test]
fn new_returns_a_resource_term() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    assert!(
        matches!(buf.0, Repr::Resource(_)),
        "new/0 must return a Repr::Resource term"
    );
}

#[test]
fn new_buffer_has_size_zero() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    assert_eq!(buf_size(&t, &buf), 0, "fresh buffer must report size 0");
}

// ---------------------------------------------------------------------------
// write/2 + size/1 -- round-trip
// ---------------------------------------------------------------------------

#[test]
fn write_binary_increases_size() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"hello")]).expect("write");
    assert_eq!(buf_size(&t, &buf), 5, "5 bytes after writing 'hello'");
}

#[test]
fn write_iolist_flattens_and_increases_size() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    // iolist: [binary("ab"), [binary("cd")]]
    let inner = list(vec![binary(b"cd")]);
    let iolist = list(vec![binary(b"ab"), inner]);
    call(&t, "write", &[buf.clone(), iolist]).expect("write iolist");
    assert_eq!(buf_size(&t, &buf), 4, "iolist 'abcd' is 4 bytes");
}

#[test]
fn multiple_writes_accumulate() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"foo")]).expect("write 1");
    call(&t, "write", &[buf.clone(), binary(b"bar")]).expect("write 2");
    assert_eq!(buf_size(&t, &buf), 6, "foo+bar = 6 bytes");
}

#[test]
fn write_returns_ok() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    let result = call(&t, "write", &[buf.clone(), binary(b"x")]).expect("write");
    assert_eq!(result, atom_term("ok"), "write must return ok");
}

#[test]
fn write_non_iodata_is_badarg() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    assert!(
        call(&t, "write", &[buf.clone(), int(42)]).is_err(),
        "write with non-iodata must be badarg"
    );
}

// ---------------------------------------------------------------------------
// copying_read/2 -- reads and advances pointer
// ---------------------------------------------------------------------------

#[test]
fn copying_read_returns_bytes_and_advances() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"hello world")]).expect("write");
    let result = call(&t, "copying_read", &[buf.clone(), int(5)]).expect("copying_read");
    assert_eq!(
        result,
        binary(b"hello"),
        "copying_read must return first 5 bytes"
    );
    assert_eq!(buf_size(&t, &buf), 6, "6 bytes remain after reading 5");
}

#[test]
fn copying_read_zero_bytes_returns_empty_binary() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"data")]).expect("write");
    let result = call(&t, "copying_read", &[buf.clone(), int(0)]).expect("copying_read 0");
    assert_eq!(result, binary(b""), "copying_read(0) must return <<>>");
    assert_eq!(
        buf_size(&t, &buf),
        4,
        "size must be unchanged after reading 0"
    );
}

#[test]
fn copying_read_full_content_leaves_empty_buffer() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"abc")]).expect("write");
    let result = call(&t, "copying_read", &[buf.clone(), int(3)]).expect("copying_read all");
    assert_eq!(result, binary(b"abc"), "must read all bytes");
    assert_eq!(
        buf_size(&t, &buf),
        0,
        "buffer must be empty after reading all"
    );
}

#[test]
fn copying_read_beyond_size_is_badarg() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"hi")]).expect("write");
    assert!(
        call(&t, "copying_read", &[buf.clone(), int(10)]).is_err(),
        "copying_read past end must be badarg"
    );
}

#[test]
fn copying_read_sequential_reads_consume_in_order() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"abcdef")]).expect("write");
    let first = call(&t, "copying_read", &[buf.clone(), int(3)]).expect("read 1");
    let second = call(&t, "copying_read", &[buf.clone(), int(3)]).expect("read 2");
    assert_eq!(first, binary(b"abc"), "first read: abc");
    assert_eq!(second, binary(b"def"), "second read: def");
    assert_eq!(buf_size(&t, &buf), 0, "buffer empty after two reads");
}

// ---------------------------------------------------------------------------
// skip/2 -- discards bytes without returning them
// ---------------------------------------------------------------------------

#[test]
fn skip_advances_without_returning_data() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"skipme!")]).expect("write");
    let result = call(&t, "skip", &[buf.clone(), int(6)]).expect("skip");
    assert_eq!(result, atom_term("ok"), "skip must return ok");
    assert_eq!(buf_size(&t, &buf), 1, "1 byte remains after skipping 6");
    let rest = call(&t, "copying_read", &[buf.clone(), int(1)]).expect("read after skip");
    assert_eq!(rest, binary(b"!"), "remaining byte must be '!'");
}

#[test]
fn skip_beyond_size_is_badarg() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"short")]).expect("write");
    assert!(
        call(&t, "skip", &[buf.clone(), int(100)]).is_err(),
        "skip past end must be badarg"
    );
}

// ---------------------------------------------------------------------------
// wipe/1 -- clears the buffer
// ---------------------------------------------------------------------------

#[test]
fn wipe_clears_buffer() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"some data")]).expect("write");
    assert_eq!(buf_size(&t, &buf), 9, "9 bytes before wipe");
    let result = call(&t, "wipe", std::slice::from_ref(&buf)).expect("wipe");
    assert_eq!(result, atom_term("ok"), "wipe must return ok");
    assert_eq!(buf_size(&t, &buf), 0, "buffer must be empty after wipe");
}

#[test]
fn wipe_on_empty_buffer_is_ok() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    let result = call(&t, "wipe", std::slice::from_ref(&buf)).expect("wipe empty");
    assert_eq!(
        result,
        atom_term("ok"),
        "wipe on empty buffer must return ok"
    );
    assert_eq!(buf_size(&t, &buf), 0, "size still 0");
}

#[test]
fn write_after_wipe_works() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"stale")]).expect("write 1");
    call(&t, "wipe", std::slice::from_ref(&buf)).expect("wipe");
    call(&t, "write", &[buf.clone(), binary(b"fresh")]).expect("write 2");
    let result = call(&t, "copying_read", &[buf.clone(), int(5)]).expect("read after wipe+write");
    assert_eq!(
        result,
        binary(b"fresh"),
        "post-wipe write must give fresh data"
    );
}

// ---------------------------------------------------------------------------
// find_byte_index/2 -- needle search
// ---------------------------------------------------------------------------

#[test]
fn find_byte_index_finds_first_occurrence() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"hello\nworld\n")]).expect("write");
    // OTP: find_byte_index(Buf, $\n) -> {ok, 5}
    let result =
        call(&t, "find_byte_index", &[buf.clone(), int(b'\n' as i64)]).expect("find_byte_index");
    assert_eq!(
        result,
        Term(Repr::Tuple(vec![atom_term("ok"), int(5)])),
        "newline is at index 5 (OTP-pinned)"
    );
}

#[test]
fn find_byte_index_returns_not_found_on_miss() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"no newlines here")]).expect("write");
    let result = call(&t, "find_byte_index", &[buf.clone(), int(b'\n' as i64)])
        .expect("find_byte_index miss");
    assert_eq!(
        result,
        atom_term("not_found"),
        "absent byte must return not_found"
    );
}

#[test]
fn find_byte_index_finds_first_of_repeated_byte() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"aabaa")]).expect("write");
    let result = call(&t, "find_byte_index", &[buf.clone(), int(b'a' as i64)])
        .expect("find_byte_index repeated");
    assert_eq!(
        result,
        Term(Repr::Tuple(vec![atom_term("ok"), int(0)])),
        "first 'a' is at index 0"
    );
}

#[test]
fn find_byte_index_on_empty_buffer_returns_not_found() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    let result =
        call(&t, "find_byte_index", &[buf.clone(), int(b'x' as i64)]).expect("find on empty");
    assert_eq!(result, atom_term("not_found"), "empty buffer -> not_found");
}

#[test]
fn find_byte_index_out_of_range_byte_is_badarg() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    call(&t, "write", &[buf.clone(), binary(b"data")]).expect("write");
    // needle > 255 is badarg (OTP: `needle < 0 || needle > 255 -> badarg`).
    assert!(
        call(&t, "find_byte_index", &[buf.clone(), int(256)]).is_err(),
        "needle 256 must be badarg"
    );
    assert!(
        call(&t, "find_byte_index", &[buf.clone(), int(-1)]).is_err(),
        "needle -1 must be badarg"
    );
}

// ---------------------------------------------------------------------------
// wrong-resource / bad-type argument guard
// ---------------------------------------------------------------------------

#[test]
fn size_on_non_resource_is_badarg() {
    let t = BifTable::new();
    assert!(
        call(&t, "size", &[int(42)]).is_err(),
        "size on non-resource must be badarg"
    );
    assert!(
        call(&t, "size", &[atom_term("not_a_buf")]).is_err(),
        "size on atom must be badarg"
    );
}

#[test]
fn copying_read_on_non_resource_is_badarg() {
    let t = BifTable::new();
    assert!(call(&t, "copying_read", &[int(0), int(0)]).is_err());
}

#[test]
fn wipe_on_non_resource_is_badarg() {
    let t = BifTable::new();
    assert!(call(&t, "wipe", &[atom_term("garbage")]).is_err());
}

// ---------------------------------------------------------------------------
// cost registration
// ---------------------------------------------------------------------------

#[test]
fn all_prim_buffer_bifs_registered_with_cost_one() {
    let t = BifTable::new();
    for (func, arity) in [
        ("new", 0u32),
        ("size", 1),
        ("copying_read", 2),
        ("write", 2),
        ("skip", 2),
        ("wipe", 1),
        ("find_byte_index", 2),
    ] {
        let bif_ref = t
            .lookup("prim_buffer", func, arity)
            .unwrap_or_else(|| panic!("prim_buffer:{func}/{arity} must be registered"));
        let view = t.entry_view(bif_ref).expect("entry_view");
        assert_eq!(view.cost, 1, "prim_buffer:{func}/{arity} cost must be 1");
    }
}
