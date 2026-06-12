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
//! (`erts/preloaded/src/prim_file.erl:239-241`).
//!
//! OTP 29.0.1 probed shapes:
//! - `{ok, <<"hello\n">>}` for a line with trailing LF.
//! - `{ok, <<"hello">>}` for end-of-file before a newline.
//! - `eof` when already at end of file.
//!
//! ## `prim_file:read_handle_info/1,2`
//!
//! Call `fstat(2)` on the open file handle and render the result as a
//! `{ok, #file_info{}}` tuple -- identical shape to `read_file_info/1,2` but
//! operating on an already-open fd rather than a path.
//!
//! OTP reference: `prim_file.erl:667` `read_handle_info/1,2` ->
//! `read_handle_info_nif/1` (`prim_file_nif.c:1040` `read_handle_info_nif_impl`
//! which calls `efile_read_handle_info` -> `fstat(2)`).
//!
//! The `{time, posix | local | universal}` option is honoured through the same
//! `TimeOpt` machinery as `read_file_info/2`.  An unrecognised `{time, _}` atom
//! yields `{error, badarg}` after the stat succeeds (stat-first ordering,
//! mirroring OTP's `catch error:_ -> {error, badarg}` in `read_handle_info_1/2`).
//!
//! ## Approach for `read_handle_info`
//!
//! Rust's `std::fs::File::metadata()` calls `fstat(2)` on the open file
//! descriptor -- the same syscall the OTP NIF uses.  DREAM uses this to obtain
//! the `std::fs::Metadata` for the handle, then re-uses the `fs_ops::read_file_info`
//! path by resolving the open fd via `/proc/self/fd/{N}` (a Linux procfs symlink
//! that `stat(2)` follows to the underlying file).  This gives access to the
//! same time-rendering path in `erly_file_host_core::fs_ops` -- including the
//! `localtime_r` / `gmtime_r` calendar conversion -- without duplicating or
//! bypassing erly's private `metadata_to_file_info` helper.
//!
//! On the invariant that the `#[forbid(unsafe_code)]` crate attribute is
//! respected: `AsRawFd` and `format!` for procfs path construction are both
//! safe Rust.

use std::os::unix::io::AsRawFd;

use dreamvm_error::{BifReturn, Exception};
use dreamvm_term::{Repr, Term};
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
/// OTP reference: `erts/preloaded/src/prim_file.erl:206` `read_line/1`.
pub(crate) fn read_line(fd_term: &Term) -> Result<BifReturn, Exception> {
    let handle = extract_handle(fd_term)?;

    // Clone the File so we can call read(2) without holding the mutex across
    // the blocking I/O.  A closed handle returns {error, einval} (same as the
    // OTP NIF's CLOSED state arm for read/2).
    let file = {
        let guard = handle
            .file_ref()
            .lock()
            .expect("PrimFileHandle mutex poisoned in read_line");
        match &*guard {
            None => return Ok(BifReturn::Term(error_einval())),
            Some(f) => f.try_clone().map_err(|_| Exception::badarg_no_interner())?,
        }
    };

    Ok(BifReturn::Term(blocking_read_line(file)))
}

/// Blocking read-line loop: reads one byte at a time until `\n` or EOF.
///
/// OTP's `prim_file:read_line/1` uses a `prim_buffer` read-ahead cache and
/// calls `read_nif` in larger chunks.  DREAM's BIF surface intercepts before
/// that buffer exists, so we use a simpler byte-by-byte scan.  This is
/// correct at the NIF-contract level (the NIF contract is "read to next `\n`
/// or EOF") and adequate for the log-processing use-case this BIF unblocks.
///
/// Byte-at-a-time reads are fine here: the underlying kernel buffers the
/// data; the main overhead is system-call count, not memcpy.  A larger
/// read-ahead could be a future optimisation if profiling shows it necessary.
fn blocking_read_line(file: std::fs::File) -> Term {
    use rustix::io::{Errno, read as rustix_read};
    use std::os::unix::io::AsFd;

    let mut buf = Vec::new();
    let mut byte = [0u8; 1];

    loop {
        match rustix_read(file.as_fd(), &mut byte[..]) {
            Ok(0) => {
                // EOF.
                return if buf.is_empty() {
                    atom_eof()
                } else {
                    ok_binary(buf)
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
                    return ok_binary(buf);
                }
                buf.push(b);
            }
            Err(Errno::INTR) => continue, // retry EINTR
            Err(e) => {
                let s = errno_to_str(e);
                let reason = Atom::from_utf8(s.as_bytes()).expect("posix atom");
                return error_term(reason);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// prim_file:read_handle_info/1
// ---------------------------------------------------------------------------

/// `prim_file:read_handle_info(Fd) -> {ok, #file_info{}} | {error, Posix}`.
///
/// fstat on the open file handle, defaulting to `{time, local}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:667` `read_handle_info/1`.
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
/// OTP reference: `erts/preloaded/src/prim_file.erl:669` `read_handle_info/2`.
pub(crate) fn read_handle_info_2(fd_term: &Term, opts: &Term) -> Result<Term, Exception> {
    read_handle_info_with_time_opt(fd_term, crate::ops::time_opt_from_opts(opts)?)
}

/// fstat the open handle and render `#file_info{}`, honouring `time_opt`.
///
/// Uses `/proc/self/fd/{N}` to route through `erly_file_host_core::fs_ops::read_file_info`,
/// which provides the `localtime_r` / `gmtime_r` calendar rendering and the
/// `clamp_to_otp_filetime` bound that OTP's `prim_file_nif.c` applies.
///
/// OTP stat-first + badarg ordering:
/// - Stat (fstat) runs first.
/// - A closed handle returns `{error, einval}` (like `read/2` on a closed fd).
/// - An unrecognised `{time, _}` value returns `{error, badarg}` only after
///   the stat succeeds (`read_handle_info_1/2` `catch error:_` arm).
fn read_handle_info_with_time_opt(fd_term: &Term, time_opt: TimeOpt) -> Result<Term, Exception> {
    let handle = extract_handle(fd_term)?;

    // Get the raw fd number from the locked File clone -- safe Rust.
    let raw_fd: i32 = {
        let guard = handle
            .file_ref()
            .lock()
            .expect("PrimFileHandle mutex poisoned in read_handle_info");
        match &*guard {
            None => return Ok(error_einval()),
            Some(f) => f.as_raw_fd(),
        }
    };

    // Build the procfs path and call read_file_info (stat follows the symlink).
    // This gives the same result as fstat(fd) for all fields DREAM models:
    // size, type, access, times, mode, links, dev/inode, uid/gid.
    let proc_path = std::path::PathBuf::from(format!("/proc/self/fd/{raw_fd}"));

    let fmt = match time_opt {
        TimeOpt::Known(f) => f,
        TimeOpt::Badarg => {
            // Stat first to check the fd is valid.
            return match fs_ops::read_file_info(&proc_path, FileTimeFormat::Posix) {
                Ok(_info) => Ok(error_named_reason("badarg")),
                Err(p) => Ok(crate::reply::error_posix(p)),
            };
        }
    };

    match fs_ops::read_file_info(&proc_path, fmt) {
        Ok(info) => Ok(ok_file_info(info)),
        Err(p) => Ok(crate::reply::error_posix(p)),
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
    Term(Repr::Tuple(Box::new(vec![
        Term::atom(Atom::from_utf8(b"error").expect("static atom")),
        Term::atom(reason),
    ])))
}

fn errno_to_str(e: rustix::io::Errno) -> &'static str {
    use rustix::io::Errno;
    match e {
        Errno::ACCESS => "eacces",
        Errno::AGAIN => "eagain",
        Errno::BADF => "ebadf",
        Errno::INVAL => "einval",
        Errno::IO => "eio",
        Errno::ISDIR => "eisdir",
        Errno::NOBUFS => "enobufs",
        Errno::NOSPC => "enospc",
        Errno::NXIO => "enxio",
        Errno::OVERFLOW => "eoverflow",
        Errno::PERM => "eperm",
        Errno::PIPE => "epipe",
        _ => "eio",
    }
}
