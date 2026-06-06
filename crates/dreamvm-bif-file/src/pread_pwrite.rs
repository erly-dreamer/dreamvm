//! `prim_file:pread/{2,3}` and `prim_file:pwrite/{2,3}`.
//!
//! ## OTP contracts
//!
//! ### pread/3
//! `prim_file:pread(Fd, Offset, Size) -> eof | {ok, Binary} | {error, Reason}`.
//! Reads up to `Size` bytes at the absolute byte offset `Offset`, without
//! advancing the file's seek position. Returns `eof` when `Offset` is at or
//! beyond EOF. OTP reference: `prim_file.erl:336` `pread/3` -> `pread_nif/3`.
//!
//! ### pread/2
//! `prim_file:pread(Fd, LocNums) -> {ok, [eof | Binary]} | {error, Reason}`.
//! Multi-position read: `LocNums` is `[{Offset, Size}]`. Each pair is read
//! independently; individual `eof` results become the atom `eof` in the result
//! list; the first I/O error aborts the whole call. OTP reference:
//! `prim_file.erl:344` `pread/2` -> `pread_list/3`.
//!
//! ### pwrite/3
//! `prim_file:pwrite(Fd, Offset, IOData) -> ok | {error, Reason}`.
//! Writes `IOData` at absolute byte offset `Offset` without moving the seek
//! position. OTP reference: `prim_file.erl:370` `pwrite/3` -> `pwrite_nif/3`.
//!
//! ### pwrite/2
//! `prim_file:pwrite(Fd, LocBytes) -> ok | {error, {N, Reason}}`.
//! Multi-position write: `LocBytes` is `[{Offset, IOData}]`. Writes each pair
//! in order; on failure returns `{error, {SuccessCount, Reason}}`. OTP
//! reference: `prim_file.erl:393` `pwrite/2` -> `pwrite_list/3`.
//!
//! ## Async dispatch
//!
//! Positioned reads and writes can block on slow/remote storage. All four
//! variants use `BifReturn::Trap(future)` per the established pattern from
//! `sendfile.rs` / `copy.rs`.

use std::fs::File;

use dreamvm_error::{BifReturn, Exception};
use dreamvm_resources::async_bif;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;

use crate::iolist::flatten_iolist;

// ---------------------------------------------------------------------------
// prim_file:pread/3
// ---------------------------------------------------------------------------

/// `prim_file:pread(Fd, Offset, Size) -> eof | {ok, Binary} | {error, Reason}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:336`.
pub(crate) fn pread3(
    fd_term: &Term,
    offset_term: &Term,
    size_term: &Term,
) -> Result<BifReturn, Exception> {
    let offset: u64 = match &offset_term.0 {
        Repr::Int(n) if *n >= 0 => *n as u64,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let size: usize = match &size_term.0 {
        Repr::Int(n) if *n >= 0 => *n as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };

    let handle = crate::handles::extract_handle(fd_term)?;
    let file = clone_file(handle)?;

    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_pread_once(&file, offset, size))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Single positioned read: `pread(2)` at `offset`, up to `size` bytes.
///
/// Returns `eof` when zero bytes are read (at or past EOF),
/// `{ok, Binary}` for a partial or full read, `{error, Reason}` on I/O error.
/// Retries on `EINTR`.
fn blocking_pread_once(file: &File, offset: u64, size: usize) -> Term {
    use rustix::io::{Errno, pread};
    use std::os::unix::io::AsFd;

    if size == 0 {
        return ok_binary(vec![]);
    }

    let mut buf = vec![0u8; size];
    loop {
        match pread(file.as_fd(), &mut buf[..], offset) {
            Ok(0) => return atom_eof(),
            Ok(n) => {
                buf.truncate(n);
                return ok_binary(buf);
            }
            Err(Errno::INTR) => continue,
            Err(e) => return error_term(errno_to_atom(e)),
        }
    }
}

// ---------------------------------------------------------------------------
// prim_file:pread/2
// ---------------------------------------------------------------------------

/// `prim_file:pread(Fd, LocNums) -> {ok, [eof | Binary]} | {error, Reason}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:344` + `pread_list/3`.
/// Each `{Offset, Size}` pair is read independently; individual EOF becomes
/// the atom `eof` in the result list; the first I/O error aborts the call.
pub(crate) fn pread2(fd_term: &Term, loc_nums_term: &Term) -> Result<BifReturn, Exception> {
    // Parse the [{Offset, Size}] list eagerly to catch shape errors before
    // the async task runs (consistent with OTP's `catch error:badarg` guard).
    let pairs = parse_loc_nums(loc_nums_term)?;

    let handle = crate::handles::extract_handle(fd_term)?;
    let file = clone_file(handle)?;

    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_pread_list(&file, &pairs))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Parse `[{Offset :: non_neg_integer(), Size :: non_neg_integer()}]`.
fn parse_loc_nums(term: &Term) -> Result<Vec<(u64, usize)>, Exception> {
    let mut pairs = Vec::new();
    let mut cur = term;
    loop {
        match &cur.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                let Repr::Tuple(elems) = &cell.0.0 else {
                    return Err(Exception::badarg_no_interner());
                };
                if elems.len() != 2 {
                    return Err(Exception::badarg_no_interner());
                }
                let offset = match &elems[0].0 {
                    Repr::Int(n) if *n >= 0 => *n as u64,
                    _ => return Err(Exception::badarg_no_interner()),
                };
                let size = match &elems[1].0 {
                    Repr::Int(n) if *n >= 0 => *n as usize,
                    _ => return Err(Exception::badarg_no_interner()),
                };
                pairs.push((offset, size));
                cur = &cell.1;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(pairs)
}

/// Execute the pread list: each pair independently; first error aborts.
///
/// OTP `pread_list/3` (`prim_file.erl:358`): individual eof becomes the atom
/// `eof` in the accumulator; `{error, Reason}` from any call returns immediately.
fn blocking_pread_list(file: &File, pairs: &[(u64, usize)]) -> Term {
    use rustix::io::{Errno, pread};
    use std::os::unix::io::AsFd;

    let mut results: Vec<Term> = Vec::with_capacity(pairs.len());

    for &(offset, size) in pairs {
        if size == 0 {
            results.push(ok_binary(vec![]));
            continue;
        }
        let mut buf = vec![0u8; size];
        let read_result = loop {
            match pread(file.as_fd(), &mut buf[..], offset) {
                Ok(0) => break Ok(None), // eof
                Ok(n) => {
                    buf.truncate(n);
                    break Ok(Some(buf));
                }
                Err(Errno::INTR) => continue,
                Err(e) => break Err(e),
            }
        };
        match read_result {
            Ok(None) => results.push(atom_eof()),
            Ok(Some(data)) => results.push(Term(Repr::Binary(data))),
            Err(e) => return error_term(errno_to_atom(e)),
        }
    }

    // Build `{ok, [Result, ...]}`.
    let list = proper_list(results);
    Term(Repr::Tuple(vec![
        Term::atom(Atom::from_utf8(b"ok").expect("static atom")),
        list,
    ]))
}

// ---------------------------------------------------------------------------
// prim_file:pwrite/3
// ---------------------------------------------------------------------------

/// `prim_file:pwrite(Fd, Offset, IOData) -> ok | {error, Reason}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:370`.
pub(crate) fn pwrite3(
    fd_term: &Term,
    offset_term: &Term,
    data_term: &Term,
) -> Result<BifReturn, Exception> {
    let offset: u64 = match &offset_term.0 {
        Repr::Int(n) if *n >= 0 => *n as u64,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let data = flatten_iolist(data_term).ok_or_else(Exception::badarg_no_interner)?;

    let handle = crate::handles::extract_handle(fd_term)?;
    let file = clone_file(handle)?;

    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_pwrite_loop(&file, offset, &data))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Blocking pwrite loop: retries short writes until all bytes are written.
///
/// OTP's `pwrite_nif` issues a single `pwrite(2)` and returns
/// `{continue, BytesWritten, Remainder}` on short writes; `pwrite_plain` loops.
/// DREAM consolidates the loop here so the blocking task captures the whole
/// operation in one spawn.
fn blocking_pwrite_loop(file: &File, mut offset: u64, data: &[u8]) -> Term {
    use rustix::io::pwrite;
    use std::os::unix::io::AsFd;

    let mut written = 0usize;
    while written < data.len() {
        match pwrite(file.as_fd(), &data[written..], offset) {
            Ok(0) => {
                // Zero-byte pwrite on a non-empty slice should not happen on
                // regular files; treat as ENOSPC to match OTP's error path.
                return error_term(Atom::from_utf8(b"enospc").expect("posix atom"));
            }
            Ok(n) => {
                written += n;
                offset += n as u64;
            }
            Err(e) => return error_term(errno_to_atom(e)),
        }
    }
    atom_ok()
}

// ---------------------------------------------------------------------------
// prim_file:pwrite/2
// ---------------------------------------------------------------------------

/// `prim_file:pwrite(Fd, LocBytes) -> ok | {error, {N, Reason}}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:393` + `pwrite_list/3`.
/// Failure shape: `{error, {SuccessCount, Reason}}` where `SuccessCount` is
/// the number of pairs that succeeded before the failure.
pub(crate) fn pwrite2(fd_term: &Term, loc_bytes_term: &Term) -> Result<BifReturn, Exception> {
    let pairs = parse_loc_bytes(loc_bytes_term)?;

    let handle = crate::handles::extract_handle(fd_term)?;
    let file = clone_file(handle)?;

    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_pwrite_list(&file, &pairs))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Parse `[{Offset, IOData}]`, flattening IOData eagerly.
fn parse_loc_bytes(term: &Term) -> Result<Vec<(u64, Vec<u8>)>, Exception> {
    let mut pairs = Vec::new();
    let mut cur = term;
    loop {
        match &cur.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                let Repr::Tuple(elems) = &cell.0.0 else {
                    return Err(Exception::badarg_no_interner());
                };
                if elems.len() != 2 {
                    return Err(Exception::badarg_no_interner());
                }
                let offset = match &elems[0].0 {
                    Repr::Int(n) if *n >= 0 => *n as u64,
                    _ => return Err(Exception::badarg_no_interner()),
                };
                let data = flatten_iolist(&elems[1]).ok_or_else(Exception::badarg_no_interner)?;
                pairs.push((offset, data));
                cur = &cell.1;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(pairs)
}

/// Execute the pwrite list: each pair in order; first error aborts with
/// `{error, {SuccessCount, Reason}}`. OTP `pwrite_list/3` (`prim_file.erl:412`).
fn blocking_pwrite_list(file: &File, pairs: &[(u64, Vec<u8>)]) -> Term {
    use rustix::io::pwrite;
    use std::os::unix::io::AsFd;

    for (successes, (base_offset, data)) in pairs.iter().enumerate() {
        let mut written = 0usize;
        let mut offset = *base_offset;
        let result = loop {
            if written >= data.len() {
                break Ok(());
            }
            match pwrite(file.as_fd(), &data[written..], offset) {
                Ok(0) => {
                    break Err(Atom::from_utf8(b"enospc").expect("posix atom"));
                }
                Ok(n) => {
                    written += n;
                    offset += n as u64;
                }
                Err(e) => break Err(errno_to_atom(e)),
            }
        };
        if let Err(reason) = result {
            // `{error, {SuccessCount, Reason}}` -- OTP `pwrite_list/3:412`.
            let count_term = Term::from(successes as i64);
            let inner = Term(Repr::Tuple(vec![count_term, Term::atom(reason)]));
            let atom_error = Atom::from_utf8(b"error").expect("static atom");
            return Term(Repr::Tuple(vec![Term::atom(atom_error), inner]));
        }
    }
    atom_ok()
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Clone the underlying `File` out of a `PrimFileHandle`, returning
/// `{error, ebadf}` as a `BifReturn::Term` when the handle is closed.
fn clone_file(handle: &crate::handles::PrimFileHandle) -> Result<File, Exception> {
    let guard = handle
        .file_ref()
        .lock()
        .expect("PrimFileHandle mutex poisoned in clone_file");
    match &*guard {
        None => Err(Exception::badarg_no_interner()), // handle is closed
        Some(f) => f.try_clone().map_err(|_| Exception::badarg_no_interner()),
    }
}

/// Spawn an async task and return `BifReturn::Trap`, or drive synchronously
/// when running outside the scheduler (unit tests). Mirrors `trap_io` in
/// `read_pos.rs`.
fn trap_io(
    fut: impl std::future::Future<Output = Term> + Send + 'static,
) -> Result<BifReturn, Exception> {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(h) => h,
        Err(_) => return Err(Exception::badarg_no_interner()),
    };

    if async_bif::owning_pid_attribution().is_some() {
        let join_handle = handle.spawn(fut);
        let trap: std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Term, Exception>> + Send + 'static>,
        > = Box::pin(async move {
            match join_handle.await {
                Ok(result) => Ok(result),
                Err(_) => Ok(error_term(atom_closed())),
            }
        });
        Ok(BifReturn::Trap(trap))
    } else {
        Ok(BifReturn::Term(handle.block_on(fut)))
    }
}

// ---------------------------------------------------------------------------
// Term constructors
// ---------------------------------------------------------------------------

fn atom_ok() -> Term {
    Term::atom(Atom::from_utf8(b"ok").expect("static atom"))
}

fn atom_eof() -> Term {
    Term::atom(Atom::from_utf8(b"eof").expect("static atom"))
}

fn atom_closed() -> Atom {
    Atom::from_utf8(b"closed").expect("static atom")
}

fn error_term(reason: Atom) -> Term {
    let atom_error = Atom::from_utf8(b"error").expect("static atom");
    Term(Repr::Tuple(vec![
        Term::atom(atom_error),
        Term::atom(reason),
    ]))
}

fn ok_binary(bytes: Vec<u8>) -> Term {
    Term(Repr::Tuple(vec![
        Term::atom(Atom::from_utf8(b"ok").expect("static atom")),
        Term(Repr::Binary(bytes)),
    ]))
}

fn proper_list(items: Vec<Term>) -> Term {
    let mut acc = Term(Repr::Nil);
    for it in items.into_iter().rev() {
        acc = Term(Repr::Cons(Box::new((it, acc))));
    }
    acc
}

/// Map a `rustix::io::Errno` to a posix `Atom`.
///
/// Covers the errno values that `pread(2)` and `pwrite(2)` can plausibly
/// return. Unknown codes fall through to `eio`.
fn errno_to_atom(e: rustix::io::Errno) -> Atom {
    use rustix::io::Errno;
    let s = match e {
        Errno::ACCESS => "eacces",
        Errno::AGAIN => "eagain",
        Errno::BADF => "ebadf",
        Errno::FBIG => "efbig",
        Errno::INVAL => "einval",
        Errno::IO => "eio",
        Errno::ISDIR => "eisdir",
        Errno::NOSPC => "enospc",
        Errno::NOSYS => "enosys",
        Errno::NXIO => "enxio",
        Errno::OVERFLOW => "eoverflow",
        Errno::PERM => "eperm",
        Errno::PIPE => "epipe",
        Errno::ROFS => "erofs",
        Errno::SPIPE => "espipe",
        _ => "eio",
    };
    Atom::from_utf8(s.as_bytes()).expect("posix atom")
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use super::*;
    use dreamvm_term::Repr;
    use tempfile::NamedTempFile;

    fn rt() -> &'static tokio::runtime::Runtime {
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"))
    }

    fn unwrap_bif(br: BifReturn) -> Term {
        match br {
            BifReturn::Term(t) => t,
            BifReturn::Trap(_) => panic!("unexpected Trap in off-slot test"),
            BifReturn::ApplyFunCall { .. } => panic!("unexpected ApplyFunCall"),
        }
    }

    fn open_temp_fd() -> (Term, NamedTempFile) {
        let tmp = NamedTempFile::new().expect("tempfile");
        // [read, write, binary] -- OTP: `read_write` is not a valid mode list atom.
        let modes = Term(Repr::Cons(Box::new((
            Term::atom(Atom::from_utf8(b"read").expect("atom")),
            Term(Repr::Cons(Box::new((
                Term::atom(Atom::from_utf8(b"write").expect("atom")),
                Term(Repr::Cons(Box::new((
                    Term::atom(Atom::from_utf8(b"binary").expect("atom")),
                    Term(Repr::Nil),
                )))),
            )))),
        ))));
        let fd_result =
            crate::handles::open(tmp.path(), &modes).expect("handles::open should not raise");
        let fd_term = if let Repr::Tuple(ref elems) = fd_result.0 {
            elems[1].clone()
        } else {
            panic!("expected outer ok-tuple from open");
        };
        (fd_term, tmp)
    }

    fn term_tag(t: &Term) -> String {
        match &t.0 {
            Repr::Atom(a) => a.atom().as_str().to_owned(),
            Repr::Tuple(elems) => {
                if let Repr::Atom(a) = &elems[0].0 {
                    a.atom().as_str().to_owned()
                } else {
                    "<unknown>".to_owned()
                }
            }
            _ => "<unknown>".to_owned(),
        }
    }

    #[test]
    fn pread3_happy_path() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"abcdefgh").expect("write content");

        // pread at offset 3, size 4 -> should return "defg".
        let offset = Term::from(3i64);
        let size = Term::from(4i64);
        let result = unwrap_bif(pread3(&fd, &offset, &size).expect("pread3 ok"));
        let (tag, data_bytes) = if let Repr::Tuple(ref elems) = result.0 {
            let tag = term_tag(&elems[0]);
            let bytes = if let Repr::Binary(ref b) = elems[1].0 {
                b.clone()
            } else {
                panic!("expected binary payload");
            };
            (tag, bytes)
        } else {
            panic!("expected tuple from pread3");
        };
        assert_eq!(tag, "ok");
        assert_eq!(data_bytes.as_slice(), b"defg");
    }

    #[test]
    fn pread3_eof_returns_eof_atom() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"hello").expect("write");

        // pread at offset 10 (past EOF) -> eof.
        let offset = Term::from(10i64);
        let size = Term::from(5i64);
        let result = unwrap_bif(pread3(&fd, &offset, &size).expect("pread3 ok"));
        assert_eq!(term_tag(&result), "eof");
    }

    #[test]
    fn pread2_happy_path() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"abcdefgh").expect("write");

        // Read [{0,3}, {5,2}] -> {ok, [<<"abc">>, <<"fg">>]}
        let loc_nums = Term(Repr::Cons(Box::new((
            Term(Repr::Tuple(vec![Term::from(0i64), Term::from(3i64)])),
            Term(Repr::Cons(Box::new((
                Term(Repr::Tuple(vec![Term::from(5i64), Term::from(2i64)])),
                Term(Repr::Nil),
            )))),
        ))));
        let result = unwrap_bif(pread2(&fd, &loc_nums).expect("pread2 ok"));
        let (tag, list_is_cons) = if let Repr::Tuple(ref elems) = result.0 {
            (term_tag(&elems[0]), matches!(&elems[1].0, Repr::Cons(_)))
        } else {
            panic!("expected outer ok-tuple from pread2");
        };
        assert_eq!(tag, "ok");
        assert!(list_is_cons, "expected non-empty list result");
    }

    #[test]
    fn pwrite3_happy_path() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"hello world").expect("write");

        // pwrite at offset 6 -> "WORLD"
        let offset = Term::from(6i64);
        let data = Term(Repr::Binary(b"WORLD".to_vec()));
        let result = unwrap_bif(pwrite3(&fd, &offset, &data).expect("pwrite3 ok"));
        assert_eq!(term_tag(&result), "ok");

        let contents = std::fs::read(tmp.path()).expect("read file");
        assert_eq!(&contents, b"hello WORLD");
    }

    #[test]
    fn pwrite3_negative_offset_is_badarg() {
        // parse fails before I/O -- no runtime needed.
        let (fd, _tmp) = open_temp_fd();
        let offset = Term::from(-1i64);
        let data = Term(Repr::Binary(b"x".to_vec()));
        assert!(
            pwrite3(&fd, &offset, &data).is_err(),
            "negative offset must be badarg"
        );
    }

    #[test]
    fn pwrite2_happy_path() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"         ").expect("write spaces");

        let loc_bytes = Term(Repr::Cons(Box::new((
            Term(Repr::Tuple(vec![
                Term::from(0i64),
                Term(Repr::Binary(b"foo".to_vec())),
            ])),
            Term(Repr::Cons(Box::new((
                Term(Repr::Tuple(vec![
                    Term::from(6i64),
                    Term(Repr::Binary(b"bar".to_vec())),
                ])),
                Term(Repr::Nil),
            )))),
        ))));
        let result = unwrap_bif(pwrite2(&fd, &loc_bytes).expect("pwrite2 ok"));
        assert_eq!(term_tag(&result), "ok");

        let contents = std::fs::read(tmp.path()).expect("read");
        assert_eq!(&contents[0..3], b"foo");
        assert_eq!(&contents[6..9], b"bar");
    }
}
