//! `prim_file:read_line/1` and `prim_file:read_handle_info/1,2`.
//!
//! ## `prim_file:read_line/1`
//!
//! Read bytes from an open handle up to and including the next `\n`, then
//! return `{ok, Binary}`.  When end-of-file is reached with no bytes buffered,
//! return the bare atom `eof`.  When end-of-file is reached with pending bytes
//! (file does not end with `\n`), return `{ok, Partial}`.
//!
//! CRLF (`\r\n`) is normalised to `\n`: if the byte immediately before the
//! found `\n` is `\r`, the `\r` is stripped and `\n` appended.  This matches
//! OTP's `read_line_1/4` CRLF branch:
//!
//! ```erlang
//! <<Line:CRIndex/binary, "\r\n">> -> {ok, <<Line/binary, "\n">>};
//! ```
//!
//! Returned shapes:
//! - `{ok, <<"hello\n">>}` for a line with trailing LF.
//! - `{ok, <<"hello">>}` for end-of-file before a newline.
//! - `eof` when already at end of file.
//!
//! A line has no fixed size bound and may require many blocking reads. Under a
//! scheduler slot the complete scan therefore runs on DREAM's bounded
//! dirty-I/O pool and parks only the calling BEAM process. Direct calls outside
//! a scheduler slot retain the synchronous behavior used by native re-entry and
//! focused tests.
//!
//! ## `prim_file:read_handle_info/1,2`
//!
//! Call `fstat(2)` on the open file handle and render the result as a
//! `{ok, #file_info{}}` tuple, identical shape to `read_file_info/1,2` but
//! operating on an already-open fd rather than a path.
//!
//! OTP reference: `prim_file:read_handle_info/1,2` (`read_handle_info_nif/1`,
//! which calls `efileReadHandleInfo` and `fstat(2)`).
//!
//! The `{time, posix | local | universal}` option is honoured through the same
//! `TimeOpt` machinery as `read_file_info/2`.  An unrecognised `{time, _}` atom
//! yields `{error, badarg}` after the stat succeeds (stat-first ordering,
//! mirroring OTP's `catch error:_ -> {error, badarg}` in `read_handle_info_1/2`).
//!
//! ## Approach for `read_handle_info`
//!
//! Rust's `std::fs::File::metadata()` calls `fstat(2)` on the open file
//! descriptor, the same syscall the OTP NIF uses.  DREAM uses this to obtain
//! the `std::fs::Metadata` for the handle through
//! `erly_file_host_core::fs_ops::read_handle_info`.  That shared operation
//! renders the same `FileInfo` and time formats as path metadata without
//! resolving the path again.  An open handle therefore remains inspectable
//! after its directory entry is unlinked, including the zero link count on
//! Unix.

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::Term;
use erly_file::FileTimeFormat;
use erly_file_host_core::fs_ops;
use erly_symbols::Atom;

use crate::handles::extract_handle;
use crate::ops::TimeOpt;
use crate::reply::{error_named_reason, ok_binary, ok_file_info};

// ---------------------------------------------------------------------------
// prim_file:read_line/1
// ---------------------------------------------------------------------------

/// `prim_file:read_line(Fd) -> {ok, Binary} | eof | {error, Reason}`.
///
/// Read bytes from the current file position to the next `\n` (inclusive) or
/// to EOF, whichever comes first.  CRLF (`\r\n`) is normalised to `\n`.
///
/// OTP reference: `prim_file:read_line/1`.
pub(crate) fn read_line(fd_term: &Term) -> Result<NativeOutcome, Exception> {
    let handle = extract_handle(fd_term)?;
    if !handle.sequential_readable() {
        return Ok(NativeOutcome::Return(error_named_reason("ebadf")));
    }

    // Clone the File so we can call read(2) without holding the mutex across
    // the blocking I/O.  A closed handle returns {error, einval} (same as the
    // OTP NIF's CLOSED state arm for read/2).
    let file = {
        let guard = handle
            .file_ref()
            .lock()
            .expect("PrimFileHandle mutex poisoned in read_line");
        match &*guard {
            None => return Ok(NativeOutcome::Return(error_einval())),
            Some(f) => f.try_clone().map_err(|_| Exception::badarg_no_interner())?,
        }
    };

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_read_line(file, &token),
            read_line_result_term,
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_read_line(file, &token),
            selected_read_line_result,
        )
    }
}

enum ReadLineResult {
    Eof,
    Bytes(Vec<u8>),
    Error(Atom),
    Closed,
}

/// Blocking read-line loop: reads one byte at a time until `\n` or EOF.
///
/// OTP's `prim_file:read_line/1` uses a `prim_buffer` read-ahead cache and
/// calls `read_nif` in larger chunks. DREAM does not retain a read-ahead
/// buffer at this boundary, so it scans one byte at a time to avoid consuming
/// data beyond the returned line.
///
/// Byte-at-a-time reads preserve the exact shared file position without
/// reading past the newline (important for pipes and for alternating
/// `read_line` / `read` calls). The whole scan runs off-slot, and the loop
/// checks cancellation between syscalls so an abandoned long line releases
/// its worker promptly once the current syscall returns.
fn blocking_read_line(
    file: std::fs::File,
    cancel: &dreamvm_resources::cancel::CancelToken,
) -> ReadLineResult {
    use rustix::io::{Errno, read as rustix_read};
    use std::os::unix::io::AsFd;

    let mut buf = Vec::new();
    let mut byte = [0u8; 1];

    loop {
        if cancel.is_cancelled() {
            return ReadLineResult::Closed;
        }
        match rustix_read(file.as_fd(), &mut byte[..]) {
            Ok(0) => {
                // EOF.
                return if buf.is_empty() {
                    ReadLineResult::Eof
                } else {
                    ReadLineResult::Bytes(buf)
                };
            }
            Ok(_) => {
                let b = byte[0];
                if b == b'\n' {
                    // OTP CRLF normalisation: if the accumulated line ends with
                    // `\r` (i.e., the last byte before this `\n` was `\r`),
                    // strip the `\r` and emit `\n` in its place.
                    // Reference: `prim_file.erl:239-241`.
                    if buf.last() == Some(&b'\r') {
                        buf.pop();
                    }
                    buf.push(b'\n');
                    return ReadLineResult::Bytes(buf);
                }
                buf.push(b);
            }
            Err(Errno::INTR) => continue, // retry EINTR
            Err(e) => {
                return ReadLineResult::Error(crate::errno::errno_to_atom(e));
            }
        }
    }
}

fn read_line_result_term(result: ReadLineResult) -> Term {
    match result {
        ReadLineResult::Eof => atom_eof(),
        ReadLineResult::Bytes(bytes) => ok_binary(bytes),
        ReadLineResult::Error(reason) => error_term(reason),
        ReadLineResult::Closed => error_term(Atom::from_utf8(b"closed").expect("static atom")),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_read_line_result(result: ReadLineResult) -> crate::trap::FileReply {
    match result {
        ReadLineResult::Eof => crate::trap::FileReply::atom("eof"),
        ReadLineResult::Bytes(bytes) => crate::reply::selected_ok_binary(bytes),
        ReadLineResult::Error(reason) => crate::trap::FileReply::error(reason),
        ReadLineResult::Closed => crate::reply::selected_error_named_reason("closed"),
    }
}

// ---------------------------------------------------------------------------
// prim_file:read_handle_info/1
// ---------------------------------------------------------------------------

/// `prim_file:read_handle_info(Fd) -> {ok, #file_info{}} | {error, Posix}`.
///
/// fstat on the open file handle, defaulting to `{time, local}`.
///
/// OTP reference: `prim_file:read_handle_info/1`.
pub(crate) fn read_handle_info_1(fd_term: &Term) -> Result<Term, Exception> {
    read_handle_info_with_time_opt(fd_term, TimeOpt::Known(FileTimeFormat::Local))
}

// ---------------------------------------------------------------------------
// prim_file:read_handle_info/2
// ---------------------------------------------------------------------------

/// `prim_file:read_handle_info(Fd, Opts) -> {ok, #file_info{}} | {error, Posix}`.
///
/// fstat on the open handle with optional `{time, posix | local | universal}`.
///
/// OTP reference: `prim_file:read_handle_info/2`.
pub(crate) fn read_handle_info_2(fd_term: &Term, opts: &Term) -> Result<Term, Exception> {
    read_handle_info_with_time_opt(fd_term, crate::ops::time_opt_from_opts(opts)?)
}

/// fstat the open handle and render `#file_info{}`, honouring `time_opt`.
///
/// Uses `erly_file_host_core::fs_ops::read_handle_info` directly on the
/// borrowed `std::fs::File`, which provides the same calendar rendering and
/// `clamp_to_otp_filetime` bound OTP's `read_handle_info_nif` applies.
///
/// OTP stat-first + badarg ordering:
/// - Stat (fstat) runs first.
/// - A closed handle returns `{error, einval}` (like `read/2` on a closed fd).
/// - A malformed fd returns `{error, badarg}` from the wrapper's `try`/`catch`.
/// - An unrecognised `{time, _}` value returns `{error, badarg}` only after
///   the stat succeeds (`read_handle_info_1/2` `catch error:_` arm).
fn read_handle_info_with_time_opt(fd_term: &Term, time_opt: TimeOpt) -> Result<Term, Exception> {
    // OTP's read_handle_info_1/2 catches errors raised while extracting the
    // file descriptor and returns the value `{error, badarg}`.
    let handle = match extract_handle(fd_term) {
        Ok(handle) => handle,
        Err(_) => return Ok(error_named_reason("badarg")),
    };

    // Keep the guard through metadata conversion. `close/1` and force-close
    // use the same mutex, so the handle cannot change from open to closed
    // between validation and fstat.
    let guard = handle
        .file_ref()
        .lock()
        .expect("PrimFileHandle mutex poisoned in read_handle_info");
    let Some(file) = &*guard else {
        return Ok(error_einval());
    };

    let result = match time_opt {
        TimeOpt::Known(format) => fs_ops::read_handle_info(file, format),
        // Preserve OTP's stat-first ordering: prove the handle is readable
        // before the unknown time format becomes `{error, badarg}`.
        TimeOpt::Badarg => {
            return match fs_ops::read_handle_info(file, FileTimeFormat::Posix) {
                Ok(_) => Ok(error_named_reason("badarg")),
                Err(posix) => Ok(crate::reply::error_posix(posix)),
            };
        }
    };

    match result {
        Ok(info) => Ok(ok_file_info(info)),
        Err(posix) => Ok(crate::reply::error_posix(posix)),
    }
}

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

fn atom_eof() -> Term {
    Term::atom(Atom::from_utf8(b"eof").expect("static atom"))
}

fn error_einval() -> Term {
    error_term(Atom::from_utf8(b"einval").expect("static atom"))
}

fn error_term(reason: Atom) -> Term {
    Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"error").expect("static atom")),
        Term::atom(reason),
    ])
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod read_line_tests {
    use std::task::{Context, Poll};
    use std::time::{Duration, Instant};

    use dreamvm_resources::{async_bif, blocking_pool};
    use dreamvm_term::ReprView;

    use super::*;

    fn atom(name: &[u8]) -> Term {
        Term::atom(Atom::from_utf8(name).expect("static atom"))
    }

    fn list(items: impl IntoIterator<Item = Term>) -> Term {
        items
            .into_iter()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .fold(Term::nil(), |tail, head| Term::cons(head, tail))
    }

    fn test_pid() -> dreamvm_term::Pid {
        let node = Atom::from_utf8(b"nonode@nohost").expect("static atom");
        dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 1, 0, 0))
    }

    fn open_with_modes(path: &std::path::Path, modes: impl IntoIterator<Item = Term>) -> Term {
        let modes = list(modes);
        let reply = crate::handles::open(path, &modes).expect("open fixture");
        let ReprView::Tuple(fields) = reply.view() else {
            panic!("expected open reply, got {reply:?}");
        };
        assert!(
            matches!(fields[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "expected successful open, got {reply:?}"
        );
        fields[1].clone()
    }

    fn open_for_read(path: &std::path::Path) -> Term {
        open_with_modes(path, [atom(b"read"), atom(b"binary")])
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn write_only_read_line_rejects_before_trap_admission() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("write-only");
        let fd = open_with_modes(&path, [atom(b"write"), atom(b"binary")]);

        let accounting = std::sync::Arc::new(
            blocking_pool::BlockingPoolAccounting::with_known_pool_size(1),
        );
        blocking_pool::set_current(std::sync::Arc::clone(&accounting));
        async_bif::set_current_pid(test_pid());
        let outcome = read_line(&fd).expect("write-only read-line admission");
        async_bif::clear_current_pid();
        blocking_pool::clear_current();

        let NativeOutcome::Return(result) = outcome else {
            panic!("write-only read_line must not trap, got {outcome:?}");
        };
        assert_eq!(result, error_named_reason("ebadf"));
        assert_eq!(
            accounting.in_flight(),
            0,
            "mode rejection must not enter the blocking pool"
        );
    }

    /// A scheduler-attributed scan traps for a line well beyond OTP's minimum
    /// read-line chunk, returns its complete value, and leaves the shared
    /// offset at the byte immediately after the newline.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn attributed_long_line_traps_and_preserves_position() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("long-line");
        let mut first_line = vec![b'x'; 64 * 1024];
        first_line.push(b'\n');
        let mut contents = first_line.clone();
        contents.extend_from_slice(b"tail\n");
        std::fs::write(&path, contents).expect("write fixture");
        let fd = open_for_read(&path);

        let accounting = std::sync::Arc::new(
            blocking_pool::BlockingPoolAccounting::with_known_pool_size(1),
        );
        blocking_pool::set_current(std::sync::Arc::clone(&accounting));
        async_bif::set_current_pid(test_pid());
        let outcome = read_line(&fd).expect("read-line admission");
        async_bif::clear_current_pid();
        blocking_pool::clear_current();

        let NativeOutcome::Trap(mut trap) = outcome else {
            panic!("scheduler-attributed read_line must trap, got {outcome:?}");
        };
        let waker = std::task::Waker::noop();
        let mut context = Context::from_waker(waker);
        let deadline = Instant::now() + Duration::from_secs(5);
        let first = loop {
            match trap.as_mut().poll(&mut context) {
                Poll::Ready(result) => break result.expect("read-line completion"),
                Poll::Pending if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Poll::Pending => panic!("read-line trap did not complete"),
            }
        };
        assert_eq!(first, ok_binary(first_line));
        assert_eq!(
            accounting.in_flight(),
            0,
            "blocking-pool accounting must drain after completion"
        );

        let second = read_line(&fd).expect("direct read-line");
        let NativeOutcome::Return(second) = second else {
            panic!("off-slot read_line must remain synchronous, got {second:?}");
        };
        assert_eq!(second, ok_binary(b"tail\n".to_vec()));
    }
}
