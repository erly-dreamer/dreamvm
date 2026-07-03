//! `prim_file:read/2`, `prim_file:position/2`, `prim_file:truncate/1`.
//!
//! ## OTP contracts
//!
//! - `prim_file:read(Fd, Size) -> eof | {ok, Binary} | {error, Reason}`.
//!   Reads up to `Size` bytes from the current file position. Returns `eof`
//!   when at end of file. OTP reference: `prim_file.erl:162` `read/2` ->
//!   `read_nif/2`.
//!
//! - `prim_file:position(Fd, Location) -> {ok, NewPos} | {error, Reason}`.
//!   Seeks the file handle to `Location`. `Location` may be:
//!     - `bof` or integer N: absolute offset N from beginning (bof = 0).
//!     - `{bof, N}`: absolute offset N from beginning.
//!     - `cur` or `{cur, N}`: current position plus N.
//!     - `eof` or `{eof, N}`: end-of-file plus N.
//!
//!   Returns `{ok, AbsoluteOffset}` on success.
//!   OTP reference: `prim_file.erl:306` `position/2` -> `seek_nif/3`.
//!
//! - `prim_file:truncate(Fd) -> ok | {error, Reason}`.
//!   Truncates the file at the current seek position. OTP reference:
//!   `prim_file.erl:265` `truncate/1` -> `truncate_nif/1`.
//!
//! ## Async dispatch
//!
//! All three may block on slow/remote storage. They follow the established
//! `NativeOutcome::Trap(future)` pattern from `sendfile.rs` / `copy.rs`:
//! the I/O work is offloaded to the tokio blocking pool so the scheduler
//! thread is not wedged.
//!
//! The off-slot path (unit tests without a scheduler) drives the future
//! synchronously via `block_on`.

use std::fs::File;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// prim_file:read/2
// ---------------------------------------------------------------------------

/// `prim_file:read(Fd, Size) -> eof | {ok, Binary} | {error, Reason}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:162`.
///
/// DREAM note: OTP's implementation uses a `prim_buffer` read-ahead buffer
/// on top of `read_nif/2`. DREAM intercepts `prim_file:read` at the BIF level
/// and calls `read(2)` directly -- the read-ahead is an optimisation inside
/// the OTP NIF shim; the NIF-boundary contract is the plain read semantics
/// DREAM implements here.
pub(crate) fn read(fd_term: &Term, size_term: &Term) -> Result<NativeOutcome, Exception> {
    // A malformed Size (non-integer, negative) is the VALUE {error, badarg},
    // not a raise -- OTP's prim_file:read/2 catches badarg. See badarg_value.
    let size: usize = match size_term.view() {
        ReprView::Int(n) if n >= 0 => n as usize,
        _ => return Ok(NativeOutcome::Return(badarg_value())),
    };

    let handle = crate::handles::extract_handle(fd_term)?;
    let file = {
        let guard = handle
            .file_ref()
            .lock()
            .expect("PrimFileHandle mutex poisoned in read");
        match &*guard {
            None => return Ok(NativeOutcome::Return(error_term(atom_einval()))),
            Some(f) => f.try_clone().map_err(|_| Exception::badarg_no_interner())?,
        }
    };

    Ok(NativeOutcome::Return(blocking_read(&file, size)))
}

/// Blocking `read(2)` -- reads up to `size` bytes from the current position.
///
/// Returns `eof` on first-byte EOF, `{ok, Binary}` for a partial or full read,
/// `{error, Reason}` on I/O failure.
///
/// OTP's `read_nif` returns however many bytes a single `read(2)` call
/// provided; short reads are not errors -- the `file.erl` caller reassembles.
fn blocking_read(file: &File, size: usize) -> Term {
    use rustix::io::{Errno, read};
    use std::os::unix::io::AsFd;

    if size == 0 {
        return ok_binary(vec![]);
    }

    let mut buf = vec![0u8; size];
    loop {
        match read(file.as_fd(), &mut buf[..]) {
            Ok(0) => return atom_eof(),
            Ok(n) => {
                buf.truncate(n);
                return ok_binary(buf);
            }
            Err(Errno::INTR) => continue, // retry on EINTR
            Err(e) => return error_term(errno_to_atom(e)),
        }
    }
}

// ---------------------------------------------------------------------------
// prim_file:position/2
// ---------------------------------------------------------------------------

/// `prim_file:position(Fd, Location) -> {ok, NewPos} | {error, Reason}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:306`.
///
/// Location shapes (matching OTP's `position/2` clauses, `prim_file.erl:322-325`):
/// - bare integer N or atom `bof` -> absolute seek from start (bof = 0).
/// - `{bof, N}` -> absolute seek, N must be >= 0.
/// - atom `cur` or `{cur, N}` -> seek relative to current position.
/// - atom `eof` or `{eof, N}` -> seek relative to end of file.
pub(crate) fn position(fd_term: &Term, location_term: &Term) -> Result<NativeOutcome, Exception> {
    // OTP's `prim_file:position/2` wraps the seek in `try ... catch
    // error:badarg -> {error, badarg}` (`prim_file.erl:306-320`): a malformed
    // `Location` (bad mark atom, non-integer offset, wrong shape) is returned
    // as the VALUE `{error, badarg}`, never raised. Raising here would crash
    // the calling `file_io_server` gen_server, so every later op on the handle
    // sees `{error, terminated}` -- a silent BEAM divergence. Keep the badarg
    // as a value.
    let Some(seek_from) = parse_location(location_term) else {
        return Ok(NativeOutcome::Return(badarg_value()));
    };

    let handle = crate::handles::extract_handle(fd_term)?;
    let file = {
        let guard = handle
            .file_ref()
            .lock()
            .expect("PrimFileHandle mutex poisoned in position");
        match &*guard {
            None => return Ok(NativeOutcome::Return(error_term(atom_einval()))),
            Some(f) => f.try_clone().map_err(|_| Exception::badarg_no_interner())?,
        }
    };

    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_seek(&file, seek_from))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Parse an OTP `Location` into a `rustix::fs::SeekFrom`.
///
/// OTP shapes (`prim_file.erl:306-325`):
/// - `{bof, Offset}` or `bof` -> `SeekFrom::Start(Offset)`.
/// - `{cur, Offset}` or `cur` -> `SeekFrom::Current(Offset)`.
/// - `{eof, Offset}` or `eof` -> `SeekFrom::End(Offset)`.
/// - bare integer N -> `SeekFrom::Start(N)` (equiv to `{bof, N}`).
///
/// A *negative* absolute offset (`{bof, -1}`, bare `-5`) is **not** a `badarg`:
/// OTP forwards the signed offset straight to `lseek(fd, N, SEEK_SET)`, which
/// returns `EINVAL`, surfaced as `{error, einval}` (`prim_file.erl:325` ->
/// `seek_nif/3` -> `prim_file_nif.c:782` `enif_get_int64` -> `unix_prim_file.c:508`
/// `efile_seek`). We mirror that by casting the signed offset to `u64` and
/// handing it to `SeekFrom::Start`: rustix casts it back to `i64` ("Silently
/// cast; we'll get `EINVAL` if the value is negative") so the kernel produces
/// the same `EINVAL`. Rejecting it here with `badarg` instead crashed the
/// io-server -- the caller observed `{error, terminated}`.
///
/// Returns `None` for a malformed `Location` (bad mark atom, non-integer
/// offset, wrong shape). The caller turns that into the VALUE `{error, badarg}`
/// rather than raising, matching OTP's `try ... catch error:badarg ->
/// {error, badarg}` wrapper (`prim_file.erl:306-320`): a `badarg` raise here
/// would crash the `file_io_server` and the handle would go `terminated`.
fn parse_location(loc: &Term) -> Option<rustix::fs::SeekFrom> {
    match loc.view() {
        // bare integer: absolute seek (`position(Fd, N)` -> `position(Fd, {bof, N})`).
        // The offset may exceed the i61 immediate range (boxed bignum); OTP
        // accepts a large integer offset (ADR 0013), so go through the
        // bignum-aware extractor rather than matching only ReprView::Int.
        // A negative N flows through as a wrapped `u64` -> EINVAL at lseek.
        ReprView::Int(_) | ReprView::BigInt(_) => {
            let n = crate::signed_offset_arg(loc)?;
            Some(rustix::fs::SeekFrom::Start(n as u64))
        }
        // {bof, N} or {cur, N} or {eof, N}
        ReprView::Tuple(elems) if elems.len() == 2 => {
            let ReprView::Atom(mark_atom) = elems[0].view() else {
                return None;
            };
            let mark = mark_atom.atom().as_str();
            let offset = crate::signed_offset_arg(&elems[1])?;
            match mark {
                // A negative `bof` offset is forwarded to lseek (-> EINVAL),
                // matching OTP -- not rejected here as badarg.
                "bof" => Some(rustix::fs::SeekFrom::Start(offset as u64)),
                "cur" => Some(rustix::fs::SeekFrom::Current(offset)),
                "eof" => Some(rustix::fs::SeekFrom::End(offset)),
                _ => None,
            }
        }
        // bare atom: bof, cur, eof
        ReprView::Atom(a) => match a.atom().as_str() {
            "bof" => Some(rustix::fs::SeekFrom::Start(0)),
            "cur" => Some(rustix::fs::SeekFrom::Current(0)),
            "eof" => Some(rustix::fs::SeekFrom::End(0)),
            _ => None,
        },
        _ => None,
    }
}

/// Blocking `lseek(2)` using `rustix::fs::seek`.
fn blocking_seek(file: &File, seek_from: rustix::fs::SeekFrom) -> Term {
    use rustix::fs::seek;
    use std::os::unix::io::AsFd;

    match seek(file.as_fd(), seek_from) {
        Ok(new_pos) => ok_int(new_pos as i64),
        Err(e) => error_term(errno_to_atom(e)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:truncate/1
// ---------------------------------------------------------------------------

/// `prim_file:truncate(Fd) -> ok | {error, Reason}`.
///
/// Truncates the open file at the **current seek position**.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:265` `truncate/1` ->
/// `truncate_nif/1`. The NIF reads the current seek offset (via
/// `lseek(fd, 0, SEEK_CUR)`) then calls `ftruncate(fd, pos)`.
pub(crate) fn truncate(fd_term: &Term) -> Result<NativeOutcome, Exception> {
    let handle = crate::handles::extract_handle(fd_term)?;
    let file = {
        let guard = handle
            .file_ref()
            .lock()
            .expect("PrimFileHandle mutex poisoned in truncate");
        match &*guard {
            None => return Ok(NativeOutcome::Return(error_term(atom_einval()))),
            Some(f) => f.try_clone().map_err(|_| Exception::badarg_no_interner())?,
        }
    };

    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_truncate(&file))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Blocking truncate: seek to get current position, then `ftruncate(2)`.
///
/// `ftruncate(2)` takes a length, not a mark -- so we must query the current
/// position first. OTP's `truncate_nif` does the same
/// (`erts/emulator/drivers/unix/unix_efile.c`: `efile_ftruncate` calls
/// `lseek(fd, 0, SEEK_CUR)` then `ftruncate(fd, length)`).
fn blocking_truncate(file: &File) -> Term {
    use rustix::fs::{ftruncate, seek};
    use std::os::unix::io::AsFd;

    let cur_pos = match seek(file.as_fd(), rustix::fs::SeekFrom::Current(0)) {
        Ok(pos) => pos,
        Err(e) => return error_term(errno_to_atom(e)),
    };

    match ftruncate(file.as_fd(), cur_pos) {
        Ok(()) => atom_ok(),
        Err(e) => error_term(errno_to_atom(e)),
    }
}

// ---------------------------------------------------------------------------
// Async dispatch helper
// ---------------------------------------------------------------------------

/// Drive an async I/O future synchronously and return the result as a Term.
///
/// Uses `tokio::task::block_in_place` (multi-thread mode) or creates a fresh
/// current-thread runtime (when outside any runtime) to drive the future to
/// completion without blocking the tokio event loop.
///
/// OTP: prim_file NIFs run on a dirty-scheduler pool (blocking I/O without
/// halting the emulator). DREAM approximates this with synchronous blocking;
/// the full async trap equivalent is a later v0.6 optimisation.
fn trap_io(
    fut: impl std::future::Future<Output = Term> + Send + 'static,
) -> Result<NativeOutcome, Exception> {
    // Try block_in_place first: works when inside a multi-thread tokio runtime.
    // block_in_place temporarily moves the current task off the thread so
    // blocking code can run without starving the event loop. It panics in
    // current-thread runtimes; we catch that by checking `try_current` first.
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            // We are inside a tokio runtime. Use block_in_place so we can
            // synchronously drive `fut` (which calls spawn_blocking internally)
            // without panicking on "already inside a runtime". block_in_place
            // requires a multi-thread runtime; if this panics in a single-thread
            // context, the test should use a multi-thread runtime.
            let result = tokio::task::block_in_place(|| handle.block_on(fut));
            Ok(NativeOutcome::Return(result))
        }
        Err(_) => {
            // Outside any runtime (unit tests): create a fresh runtime.
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("trap_io off-runtime fallback");
            Ok(NativeOutcome::Return(rt.block_on(fut)))
        }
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

/// The `{error, badarg}` VALUE returned by `prim_file` ops on malformed args.
///
/// OTP's `prim_file:read/2`, `position/2`, `pread/2,3`, `pwrite/2,3` all wrap
/// their body in `try ... catch error:badarg -> {error, badarg}`
/// (`prim_file.erl`), so a malformed argument is a RETURNED value, never a
/// raised exception. Raising would crash the calling `file_io_server`
/// gen_server, leaving the handle `terminated` -- a silent BEAM divergence.
pub(crate) fn badarg_value() -> Term {
    error_term(Atom::from_utf8(b"badarg").expect("static atom"))
}

/// The closed-descriptor error reason.
///
/// OTP's prim_file NIF `file_handle_wrapper` returns `{error, einval}` for any
/// operation on a CLOSED descriptor (the read/2, position/2, truncate/1
/// wrappers pass the tuple through unchanged). Reference:
/// `erts/emulator/nifs/common/prim_file_nif.c:339-354`,
/// `erts/preloaded/src/prim_file.erl:162-171,265-272,306-330`.
fn atom_einval() -> Atom {
    Atom::from_utf8(b"einval").expect("static atom")
}

fn atom_closed() -> Atom {
    Atom::from_utf8(b"closed").expect("static atom")
}

fn error_term(reason: Atom) -> Term {
    let atom_error = Atom::from_utf8(b"error").expect("static atom");
    Term::tuple(vec![Term::atom(atom_error), Term::atom(reason)])
}

fn ok_binary(bytes: Vec<u8>) -> Term {
    Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"ok").expect("static atom")),
        Term::binary(bytes),
    ])
}

fn ok_int(n: i64) -> Term {
    Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"ok").expect("static atom")),
        Term::from(n),
    ])
}

/// Map a `rustix::io::Errno` to a posix `Atom` for use in `{error, Atom}` terms.
///
/// Covers the errno values that `read(2)`, `lseek(2)`, and `ftruncate(2)`
/// can plausibly return. Unknown codes fall through to `eio` (consistent with
/// the fallback in `sendfile.rs`).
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
        Errno::NOBUFS => "enobufs",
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
    use dreamvm_term::{ErasedResource, ReprView};
    use tempfile::NamedTempFile;

    /// Shared tokio runtime for off-slot BIF tests.
    ///
    /// Tests enter the runtime via `rt().enter()` (not `block_on`) so that
    /// `Handle::try_current()` succeeds in the BIF body and `owning_pid_attribution()`
    /// returns `None` (off-slot). The BIF body then calls `handle.block_on(fut)`
    /// directly. This matches the pattern used in `prim_file_copy.rs` integration
    /// tests.
    fn rt() -> &'static tokio::runtime::Runtime {
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"))
    }

    /// Open a temp file with [read, write] modes via `handles::open`, returning the
    /// `{file_descriptor, prim_file, <Resource>}` term and the NamedTempFile
    /// (kept alive to avoid dropping the temp path).
    fn open_temp_fd() -> (Term, NamedTempFile) {
        let tmp = NamedTempFile::new().expect("tempfile");
        // [read, write, binary] -- OTP: `read_write` is not a valid mode list atom
        // (file.erl:1455); use separate `read` + `write` atoms instead.
        let modes = Term::cons(
            Term::atom(Atom::from_utf8(b"read").expect("atom")),
            Term::cons(
                Term::atom(Atom::from_utf8(b"write").expect("atom")),
                Term::cons(
                    Term::atom(Atom::from_utf8(b"binary").expect("atom")),
                    Term::nil(),
                ),
            ),
        );
        let fd_result =
            crate::handles::open(tmp.path(), &modes).expect("handles::open should not raise");
        // fd_result = {ok, {file_descriptor, prim_file, <Resource>}}
        let fd_term = if let ReprView::Tuple(elems) = fd_result.view() {
            elems[1].clone()
        } else {
            panic!("expected outer ok-tuple from open");
        };
        (fd_term, tmp)
    }

    /// Extract the result kind ("ok", "eof", "error") from a reply term.
    fn term_tag(t: &Term) -> &str {
        match t.view() {
            ReprView::Atom(a) => a.atom().as_str(),
            ReprView::Tuple(elems) => {
                if let ReprView::Atom(a) = elems[0].view() {
                    a.atom().as_str()
                } else {
                    "<unknown>"
                }
            }
            _ => "<unknown>",
        }
    }

    /// Extract the inner `Term` from a `NativeOutcome::Return`, panicking on `Trap`.
    fn unwrap_bif(br: NativeOutcome) -> Term {
        match br {
            NativeOutcome::Return(t) => t,
            NativeOutcome::Except(exc) => panic!("unexpected Except in off-slot test: {exc:?}"),
            NativeOutcome::Trap(_) => panic!("unexpected Trap in off-slot test"),
            NativeOutcome::ApplyFunCall { .. } => panic!("unexpected ApplyFunCall"),
        }
    }

    #[test]
    fn read_happy_path() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"hello world").expect("write content");

        // Seek to beginning.
        let bof = Term::atom(Atom::from_utf8(b"bof").expect("atom"));
        let pos_r = unwrap_bif(position(&fd, &bof).expect("position ok"));
        assert_eq!(term_tag(&pos_r), "ok");

        // Read 5 bytes.
        let size = Term::from(5i64);
        let result = unwrap_bif(read(&fd, &size).expect("read ok"));
        let (tag, data_bytes) = if let ReprView::Tuple(elems) = result.view() {
            let tag = term_tag(&elems[0]).to_owned();
            let bytes = if let ReprView::Binary(b) = elems[1].view() {
                b.to_vec()
            } else {
                panic!("expected binary in read result");
            };
            (tag, bytes)
        } else {
            panic!("expected tuple from read");
        };
        assert_eq!(tag, "ok");
        assert_eq!(data_bytes.as_slice(), b"hello");
    }

    #[test]
    fn read_eof_returns_eof_atom() {
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        // File is empty; reading should return eof.
        let size = Term::from(10i64);
        let result = unwrap_bif(read(&fd, &size).expect("read ok"));
        assert_eq!(term_tag(&result), "eof");
    }

    #[test]
    fn position_bof_tuple_happy_path() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"abcdefgh").expect("write");

        let loc = Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"bof").expect("atom")),
            Term::from(4i64),
        ]);
        let result = unwrap_bif(position(&fd, &loc).expect("position ok"));
        let (tag, new_pos) = if let ReprView::Tuple(elems) = result.view() {
            let tag = term_tag(&elems[0]).to_owned();
            let pos = if let ReprView::Int(n) = elems[1].view() {
                n
            } else {
                panic!("expected int new_pos");
            };
            (tag, pos)
        } else {
            panic!("expected tuple from position");
        };
        assert_eq!(tag, "ok");
        assert_eq!(new_pos, 4);
    }

    #[test]
    fn position_negative_bof_is_einval_not_badarg() {
        // OTP forwards a negative absolute offset to `lseek(fd, N, SEEK_SET)`,
        // which returns EINVAL -> `{error, einval}`; it is NOT a `badarg` at the
        // Erlang layer (`prim_file.erl:325` -> `seek_nif/3` ->
        // `unix_prim_file.c:508` `efile_seek`). Probed on OTP 29.0.1:
        // `file:position(Fd, {bof, -1})` -> `{error, einval}`.
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        let loc = Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"bof").expect("atom")),
            Term::from(-1i64),
        ]);
        let result = unwrap_bif(position(&fd, &loc).expect("position ok"));
        if let ReprView::Tuple(elems) = result.view() {
            assert_eq!(term_tag(&elems[0]), "error", "{result:?}");
            assert_eq!(term_tag(&elems[1]), "einval", "{result:?}");
        } else {
            panic!("expected {{error, einval}} tuple, got {result:?}");
        }
    }

    #[test]
    fn position_bare_negative_offset_is_einval_not_badarg() {
        // bare `-5` == `{bof, -5}` -> EINVAL at lseek, same as `{bof, -5}`.
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        let result = unwrap_bif(position(&fd, &Term::from(-5i64)).expect("position ok"));
        if let ReprView::Tuple(elems) = result.view() {
            assert_eq!(term_tag(&elems[0]), "error", "{result:?}");
            assert_eq!(term_tag(&elems[1]), "einval", "{result:?}");
        } else {
            panic!("expected {{error, einval}} tuple, got {result:?}");
        }
    }

    #[test]
    fn position_bad_location_is_badarg_value_not_raise() {
        // OTP's `prim_file:position/2` wraps the seek in `try ... catch
        // error:badarg -> {error, badarg}` (`prim_file.erl:306-320`): a
        // malformed Location returns the VALUE `{error, badarg}`, it does NOT
        // raise. Raising would crash the calling file_io_server gen_server, so
        // `file:position(Fd, {bogus,0})` would surface `{error, terminated}`
        // and the handle would be dead. Probed on OTP 29.0.1:
        // `file:position(Fd, {bogus,0})` -> `{error, badarg}` and the handle
        // still works afterward.
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();

        let bad_specs = [
            // {bogus, 0} -- unknown mark atom
            Term::tuple(vec![
                Term::atom(Atom::from_utf8(b"bogus").expect("atom")),
                Term::from(0i64),
            ]),
            // {bof, not_int} -- non-integer offset
            Term::tuple(vec![
                Term::atom(Atom::from_utf8(b"bof").expect("atom")),
                Term::atom(Atom::from_utf8(b"not_int").expect("atom")),
            ]),
            // bare bad atom
            Term::atom(Atom::from_utf8(b"bogus_atom").expect("atom")),
        ];
        for loc in &bad_specs {
            let result = unwrap_bif(
                position(&fd, loc).expect("position must return a value, never raise badarg"),
            );
            if let ReprView::Tuple(elems) = result.view() {
                assert_eq!(term_tag(&elems[0]), "error", "{loc:?} -> {result:?}");
                assert_eq!(term_tag(&elems[1]), "badarg", "{loc:?} -> {result:?}");
            } else {
                panic!("expected {{error, badarg}} tuple for {loc:?}, got {result:?}");
            }
        }
    }

    #[test]
    fn position_large_bignum_offset_is_accepted() {
        // ADR 0013: an offset beyond the i61 immediate range is a boxed bignum
        // (ReprView::BigInt), not ReprView::Int. OTP accepts a large integer
        // offset -- probed on OTP 29.0.1, `file:position(Fd, 1 bsl 61)` returns
        // `{ok, 2305843009213693952}`. Pre-fix `parse_location` matched only
        // ReprView::Int and wrongly badarg'd. A sparse lseek to 2^61 succeeds
        // without allocating storage.
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();

        let big: i64 = 1 << 61; // out of i61 range -> boxed bignum argument
        let loc_bare = Term::from(big);
        assert!(
            matches!(loc_bare.view(), ReprView::BigInt(_)),
            "test premise: 2^61 must be a boxed bignum"
        );
        let result = unwrap_bif(position(&fd, &loc_bare).expect("position ok"));
        assert_eq!(
            term_tag(&result),
            "ok",
            "large bare offset must seek, not badarg"
        );
        if let ReprView::Tuple(elems) = result.view() {
            assert_eq!(
                elems[1],
                Term::from(big),
                "new_pos echoes the seeked offset"
            );
        } else {
            panic!("expected ok-tuple from position");
        }

        // Same through the {bof, N} tuple form.
        let loc_tuple = Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"bof").expect("atom")),
            Term::from(big),
        ]);
        let result2 = unwrap_bif(position(&fd, &loc_tuple).expect("position ok"));
        assert_eq!(
            term_tag(&result2),
            "ok",
            "{{bof, big}} must seek, not badarg"
        );
    }

    #[test]
    fn truncate_happy_path() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"hello world").expect("write");

        // Seek to offset 5.
        let loc = Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"bof").expect("atom")),
            Term::from(5i64),
        ]);
        let _ = unwrap_bif(position(&fd, &loc).expect("position"));

        let result = unwrap_bif(truncate(&fd).expect("truncate ok"));
        assert_eq!(term_tag(&result), "ok");

        let meta = std::fs::metadata(tmp.path()).expect("metadata");
        assert_eq!(meta.len(), 5, "file should be truncated to 5 bytes");
    }

    #[test]
    fn truncate_closed_fd_returns_einval() {
        // Closed handle: OTP's prim_file NIF `file_handle_wrapper` returns
        // `{error, einval}` for a CLOSED descriptor; `truncate/1` passes the
        // tuple through unchanged
        // (`erts/preloaded/src/prim_file.erl:265-272`). Returned before I/O.
        let (fd, _tmp) = open_temp_fd();
        crate::handles::extract_handle(&fd)
            .expect("extract")
            .force_close();
        // truncate checks closed before async dispatch -> NativeOutcome::Return({error, einval})
        let _guard = rt().enter();
        let result = unwrap_bif(truncate(&fd).expect("truncate should not raise"));
        let (tag, reason_str) = if let ReprView::Tuple(elems) = result.view() {
            let tag = term_tag(&elems[0]).to_owned();
            let reason = if let ReprView::Atom(a) = elems[1].view() {
                a.atom().as_str().to_owned()
            } else {
                panic!("expected atom reason");
            };
            (tag, reason)
        } else {
            panic!("expected error tuple from truncate");
        };
        assert_eq!(tag, "error");
        assert_eq!(reason_str, "einval");
    }
}
