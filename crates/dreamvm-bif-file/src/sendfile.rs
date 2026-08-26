//! `prim_file:sendfile/8`: zero-copy file-to-socket transfer.
//!
//! ## OTP contract
//!
//! `prim_file:sendfile(Fd, Socket, Offset, Bytes, ChunkSize, Headers, Trailers, Flags)`
//! transfers `Bytes` bytes from the open file `Fd` starting at `Offset` to
//! the TCP socket `Socket`. `ChunkSize` and `Flags` are no-ops on the native
//! path in modern OTP. The sendfile/8 clause requires empty Headers and
//! Trailers and otherwise returns `{error, enotsup}`; DREAM does the same.
//! Returns `{ok, BytesSent}` or `{error, Reason}`.
//!
//! `Bytes = 0` means "send the whole file from Offset to EOF", matching OTP's
//! `sendfile_1/4` which maps 0 -> `(1 bsl 63) - 1`. `Bytes` must be an integer:
//! OTP's `prim_inet:sendfile/4` guards `not is_integer(Length) -> {error,
//! badarg}`, so a non-integer (e.g. an atom) yields `{error, badarg}`, not a
//! whole-file send.
//!
//! OTP reference: `prim_file:sendfile/8` and `prim_inet:sendfile/4`.
//!
//! ## Linux path
//!
//! On Linux, `rustix::fs::sendfile` wraps the `sendfile(2)` syscall, which
//! copies data from a file fd to a socket fd in kernel space without a
//! userspace buffer round-trip. This is the zero-copy path Bandit / Cowboy
//! exploit for efficient static-file serving.
//!
//! ## Non-Linux fallback
//!
//! On macOS and BSD, `sendfile(2)` exists but with a different signature.
//! Rather than pulling in per-OS sendfile wrappers, DREAM falls back to a
//! chunked `pread` + `write` loop using `rustix::io::{pread, write}`. The
//! fallback is functionally correct; zero-copy performance on non-Linux is
//! deferred pending criterion evidence that justifies OS-specific paths.
//!
//! ## Worker dispatch
//!
//! `sendfile(2)` can block for arbitrarily long (e.g. large files, slow
//! clients). Under a scheduler slot, the body returns a trap and runs on
//! Tokio's blocking pool or DREAM's bounded no-runtime fallback. Direct
//! off-slot calls remain synchronous.

use std::os::unix::io::OwnedFd;
use std::sync::Arc;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_file::PosixError;
use erly_file_host_core::posix::io_error_to_posix;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// prim_file:internal_get_nif_resource/1 -- file-fd handoff for socket:sendfile
// ---------------------------------------------------------------------------

/// `prim_file:internal_get_nif_resource(FileHandle) -> FRef`
///
/// `socket:sendfile/5` calls this on the source file handle to obtain the
/// file's NIF resource, then passes it to `prim_socket:sendfile/5`. OTP's
/// `prim_file` reads the esock NIF resource out of the descriptor; DREAM's
/// `#file_descriptor{}` carries a `PrimFileHandle` resource instead, so here we
/// dup the underlying fd and wrap it in the handle type defined by
/// `dreamvm-bif-inet` (the lower crate) that `prim_socket:sendfile/5` consumes.
/// There is no dependency cycle, since `bif-file` already depends on
/// `bif-inet`.
///
/// OTP reference: `prim_file:internal_get_nif_resource/1`.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "internal_get_nif_resource",
    arity = 1,
    cost = 3
)]
pub fn bif_prim_file_internal_get_nif_resource_1(fd_term: Term) -> Result<Term, Exception> {
    use std::os::unix::io::AsFd;

    let handle = crate::handles::extract_handle(&fd_term)?;
    // Dup the fd so the resulting handle owns an independent descriptor over the
    // same open file description (positioned `sendfile(2)` reads are safe, and
    // the handle's lifetime is decoupled from a later `file:close/1`).
    let owned: OwnedFd = {
        let guard = handle
            .file_ref()
            .lock()
            .expect("PrimFileHandle mutex poisoned in internal_get_nif_resource");
        match &*guard {
            None => return Err(Exception::badarg_no_interner()),
            Some(f) => f
                .as_fd()
                .try_clone_to_owned()
                .map_err(|_| Exception::badarg_no_interner())?,
        }
    };
    Ok(dreamvm_bif_inet::make_sendfile_file_handle(owned))
}

/// Return OTP's native-byte representation of the underlying Unix file
/// descriptor. The public wrapper reaches the same controller-checked handle
/// extraction seam as every other raw operation.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "get_handle", arity = 1, cost = 3)]
pub fn bif_prim_file_get_handle_1(fd_term: Term) -> Result<Term, Exception> {
    use std::os::fd::AsRawFd;

    let handle = crate::handles::extract_handle(&fd_term)?;
    let guard = handle
        .file_ref()
        .lock()
        .expect("PrimFileHandle mutex poisoned in get_handle");
    match &*guard {
        Some(file) => Ok(Term::binary(file.as_raw_fd().to_ne_bytes().to_vec())),
        None => Ok(error_term(Atom::from_utf8(b"einval").expect("static atom"))),
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Send a named file over a DREAM classic TCP socket.
///
/// This is the interpreter seam for `file:sendfile/2`. DREAM's classic socket
/// is a resource rather than the port or `{'$inet', Module, Handle}` shape
/// matched by OTP's `file.erl`, so the public call must reach the already
/// implemented native transfer before that wrapper performs its socket-shape
/// case. Filename decoding is synchronous; opening, transferring, and closing
/// the file run together on the dirty-I/O worker.
///
/// # Errors
///
/// Raises `system_limit` when the bounded dirty-I/O pool cannot admit the
/// transfer. Filename and filesystem failures remain `{error, Reason}` values.
pub fn sendfile_path(filename: &Term, socket: &Term) -> Result<NativeOutcome, Exception> {
    let Ok(path) = crate::path::extract_path(filename) else {
        return Ok(NativeOutcome::Return(error_term(atom_badarg())));
    };
    let Some(socket_fd) = dreamvm_bif_inet::extract_socket_fd(socket) else {
        return Ok(NativeOutcome::Return(error_term(atom_badarg())));
    };

    let operation = move |_token: dreamvm_resources::cancel::CancelToken| {
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) => return Err(io_error_to_posix(&error)),
        };
        match file.metadata() {
            Ok(metadata) if metadata.is_dir() => {
                return Err(PosixError::Eisdir);
            }
            Ok(_) => {}
            Err(error) => return Err(io_error_to_posix(&error)),
        }
        transfer_blocking(&file, &socket_fd, 0, 0)
    };
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(operation, |result| match result {
            Ok(sent) => crate::reply::ok_u64(sent),
            Err(posix) => error_term(posix_atom(posix)),
        })
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(operation, |result| match result {
            Ok(sent) => crate::reply::selected_ok_u64(sent),
            Err(posix) => crate::reply::selected_error_posix(posix),
        })
    }
}

/// Send from a raw file descriptor over a DREAM classic TCP socket.
///
/// This mirrors `file:sendfile/5`'s option validation before delegating to the
/// same `prim_file:sendfile/8` implementation used by the internal path. Only
/// `{chunk_size, Integer}` affects wrapper validation; the compiled native
/// backend does not use the fallback chunk size, matching OTP.
///
/// # Errors
///
/// Raises `function_clause` for a malformed raw descriptor and `system_limit`
/// when the bounded dirty-I/O pool cannot admit the transfer. Public argument
/// and host failures remain `{error, Reason}` values.
pub fn sendfile_handle(
    fd: &Term,
    socket: &Term,
    offset: &Term,
    bytes: &Term,
    opts: &Term,
) -> Result<NativeOutcome, Exception> {
    if !valid_public_options(opts) {
        return Ok(NativeOutcome::Return(error_term(atom_badarg())));
    }
    let chunk_size = Term::from(1_i64 << 20);
    let empty = Term::nil();
    sendfile(fd, socket, offset, bytes, &chunk_size, &empty, &empty, opts)
}

/// Reproduce `proplists:get_value(chunk_size, Opts, Default)` followed by
/// `is_integer/1` in OTP's `file:sendfile/5` wrapper.
fn valid_public_options(opts: &Term) -> bool {
    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Nil => return true,
            ReprView::Cons(head, tail) => {
                if let ReprView::Atom(key) = head.view()
                    && key.atom().as_str() == "chunk_size"
                {
                    return false;
                }
                if let ReprView::Tuple(elements) = head.view()
                    && elements.len() == 2
                    && matches!(elements[0].view(), ReprView::Atom(key) if key.atom().as_str() == "chunk_size")
                {
                    return matches!(elements[1].view(), ReprView::Int(_) | ReprView::BigInt(_));
                }
                current = tail;
            }
            _ => return false,
        }
    }
}

/// `prim_file:sendfile(Fd, Socket, Offset, Bytes, ChunkSize, Headers, Trailers, Flags)`
///
/// OTP reference: `prim_file:sendfile/8`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sendfile(
    fd_term: &Term,
    socket_term: &Term,
    offset_term: &Term,
    bytes_term: &Term,
    _chunk_size: &Term,
    headers: &Term,
    trailers: &Term,
    _flags: &Term,
) -> Result<NativeOutcome, Exception> {
    // OTP prim_file.erl:438: the supported clause requires `[], [], _` for
    // Headers, Trailers, and Flags respectively. Only non-empty Headers or
    // Trailers fall through to `{error, enotsup}`; Flags remain ignored.
    if !is_nil(headers) || !is_nil(trailers) {
        return Ok(NativeOutcome::Return(error_term(atom_enotsup())));
    }

    // Extract the file handle.
    let file_handle = crate::handles::extract_handle(fd_term)?;

    // Duplicate the `std::fs::File` for the async task.  The BIF body runs
    // synchronously on the scheduler thread; the task closure must own the
    // resources it touches.  `try_clone()` gives an independent handle over
    // the same fd (the OS will track two descriptors pointing at the same
    // file description, so positioned reads via `pread(2)` are safe).
    let cloned_file = {
        let guard = file_handle
            .file_ref()
            .lock()
            .expect("PrimFileHandle mutex poisoned in sendfile");
        match &*guard {
            None => return Ok(NativeOutcome::Return(error_term(atom_ebadf()))),
            Some(f) => f.try_clone().map_err(|_| Exception::badarg_no_interner())?,
        }
    };

    // Extract the socket fd from the inet socket resource term.
    let socket_fd: Arc<OwnedFd> = dreamvm_bif_inet::extract_socket_fd(socket_term)
        .ok_or_else(Exception::badarg_no_interner)?;

    // OTP `prim_inet:sendfile/4` guards `not is_integer(Offset)` /
    // `not is_integer(Length)` -> `{error, badarg}`, and `prim_file:sendfile/8`
    // wraps the call in `catch error:badarg -> {error, badarg}`
    // (`erts/preloaded/src/prim_inet.erl:729-735`,
    // `erts/preloaded/src/prim_file.erl:432-437`). So a non-integer Offset or
    // Bytes yields the tuple `{error, badarg}`, not a raised exception.
    // Offset is a file position and may exceed the i61 immediate range (boxed
    // bignum); OTP accepts a large integer offset (ADR 0013). Bytes is a
    // transfer-length count bounded by the file (and by addressable memory), so
    // it stays Int-only -- a >1 EB byte count is not a real value.
    let ReprView::Int(bytes_n) = bytes_term.view() else {
        return Ok(NativeOutcome::Return(error_term(atom_badarg())));
    };
    let Some(offset) = crate::unsigned_offset_arg(offset_term) else {
        return Ok(NativeOutcome::Return(error_term(atom_badarg())));
    };
    if bytes_n < 0 {
        return Ok(NativeOutcome::Return(error_term(atom_badarg())));
    }
    // Bytes = 0 is OTP's whole-file sentinel (`prim_inet.erl:767`); there is no
    // `infinity` shorthand -- a non-integer Bytes is rejected above.
    let byte_count = bytes_n as u64;

    // Dispatch the blocking I/O to the selected worker so the scheduler thread
    // is not wedged for the duration of the transfer.
    trap_io_sendfile(cloned_file, socket_fd, offset, byte_count)
}

// ---------------------------------------------------------------------------
// Worker dispatch
// ---------------------------------------------------------------------------

/// Offload sendfile and return `NativeOutcome::Trap` under a scheduler slot.
///
/// The shared file helper selects Tokio's blocking pool or the bounded
/// no-runtime fallback and owns cancellation, accounting, completion wakeup,
/// and the `{error, closed}` dead-worker arm. Off-slot unit tests remain
/// synchronous.
fn trap_io_sendfile(
    file: std::fs::File,
    socket_fd: Arc<OwnedFd>,
    offset: u64,
    byte_count: u64,
) -> Result<NativeOutcome, Exception> {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| transfer_blocking(&file, &socket_fd, offset, byte_count),
            |result| match result {
                Ok(sent) => crate::reply::ok_u64(sent),
                Err(posix) => error_term(posix_atom(posix)),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| transfer_blocking(&file, &socket_fd, offset, byte_count),
            |result| match result {
                Ok(sent) => crate::reply::selected_ok_u64(sent),
                Err(posix) => crate::reply::selected_error_posix(posix),
            },
        )
    }
}

// ---------------------------------------------------------------------------
// Core transfer logic
// ---------------------------------------------------------------------------

/// Blocking transfer executed on the selected offload worker.
///
/// On Linux: uses `rustix::fs::sendfile` (the `sendfile(2)` zero-copy syscall).
/// On non-Linux: chunked `pread` + `write` loop via `rustix::io`.
///
/// Returns `Ok(bytes_sent)` or `Err(PosixError)`.
fn transfer_blocking(
    file: &std::fs::File,
    socket_fd: &OwnedFd,
    offset: u64,
    byte_count: u64,
) -> Result<u64, PosixError> {
    // `byte_count = 0` means "send everything from offset to EOF".
    // We use `u64::MAX` as the sentinel for "all remaining" in the loop.
    let remaining_limit = if byte_count == 0 {
        u64::MAX
    } else {
        byte_count
    };

    #[cfg(target_os = "linux")]
    {
        transfer_linux(file, socket_fd, offset, remaining_limit)
    }

    #[cfg(not(target_os = "linux"))]
    {
        transfer_fallback(file, socket_fd, offset, remaining_limit)
    }
}

/// Linux zero-copy path using `sendfile(2)` via `rustix::fs::sendfile`.
///
/// `sendfile(2)` moves data from a file fd to a socket fd entirely in the
/// kernel: no userspace buffer round-trip, no extra copy. It can send up to
/// `count` bytes per call; loop until `byte_count` bytes have been sent or
/// EOF is reached.
///
/// OTP analogue: `prim_inet:sendfile_1/4` issues
/// `ctl_cmd(S, TCP_REQ_SENDFILE, ...)` which maps to the `sendfile(2)` call
/// in `inet_drv`.
#[cfg(target_os = "linux")]
fn transfer_linux(
    file: &std::fs::File,
    socket_fd: &OwnedFd,
    offset: u64,
    remaining_limit: u64,
) -> Result<u64, PosixError> {
    use rustix::fs::sendfile;
    use std::os::unix::io::AsFd;

    let mut sent_total: u64 = 0;
    // `sendfile(2)` takes the offset by mutable pointer; it advances the
    // pointer by the number of bytes sent.  We track `cur_offset` ourselves.
    let mut cur_offset = offset;

    // Chunk size: OTP's inet_drv.c uses 128 KB per sendfile(2) call.
    // This bounds latency on large files while keeping syscall overhead low.
    const CHUNK: usize = 128 * 1024;

    loop {
        let want = std::cmp::min(remaining_limit - sent_total, CHUNK as u64) as usize;
        if want == 0 {
            break;
        }
        let mut file_offset = cur_offset;
        match sendfile(
            socket_fd.as_fd(),
            file.as_fd(),
            Some(&mut file_offset),
            want,
        ) {
            Ok(0) => break, // EOF
            Ok(n) => {
                sent_total += n as u64;
                cur_offset += n as u64;
            }
            Err(e) => {
                let posix = rustix_errno_to_posix(e);
                return Err(posix);
            }
        }
    }
    Ok(sent_total)
}

/// Portable read/write loop fallback for non-Linux platforms.
///
/// Reads `CHUNK` bytes at a time from the file at `cur_offset` via
/// `rustix::io::pread` (positioned read, does not advance the file offset),
/// then writes each chunk to the socket fd via `rustix::io::write`.
///
/// This is semantically correct but not zero-copy. It matches what OTP's
/// `prim_file` would need to do on a platform without a suitable
/// `sendfile(2)` variant.
#[cfg(not(target_os = "linux"))]
fn transfer_fallback(
    file: &std::fs::File,
    socket_fd: &OwnedFd,
    offset: u64,
    remaining_limit: u64,
) -> Result<u64, PosixError> {
    use rustix::io::{pread, write};
    use std::os::unix::io::AsFd;

    const CHUNK: usize = 128 * 1024;
    let mut buf = vec![0u8; CHUNK];
    let mut sent_total: u64 = 0;
    let mut cur_offset = offset;

    loop {
        let want = std::cmp::min(remaining_limit - sent_total, CHUNK as u64) as usize;
        if want == 0 {
            break;
        }
        // `pread` reads from the file at the given offset without seeking.
        let n_read = pread(file.as_fd(), &mut buf[..want], cur_offset)
            .map_err(|e| rustix_errno_to_posix(e))?;
        if n_read == 0 {
            break; // EOF
        }
        // Write the chunk to the socket. Short writes advance; a non-empty
        // zero-progress result is a typed error rather than an infinite loop.
        crate::io_progress::write_all_with(&buf[..n_read], |remaining| {
            write(socket_fd.as_fd(), remaining).map_err(rustix_errno_to_posix)
        })?;
        sent_total += n_read as u64;
        cur_offset += n_read as u64;
    }
    Ok(sent_total)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Check whether a `Term` is the Erlang empty-list `[]`.
fn is_nil(t: &Term) -> bool {
    matches!(t.view(), ReprView::Nil)
}

use crate::errno::errno_to_posix as rustix_errno_to_posix;

// ---------------------------------------------------------------------------
// Term constructors
// ---------------------------------------------------------------------------

fn atom_enotsup() -> Atom {
    Atom::from_utf8(b"enotsup").expect("static atom")
}

fn atom_badarg() -> Atom {
    Atom::from_utf8(b"badarg").expect("static atom")
}

fn atom_ebadf() -> Atom {
    Atom::from_utf8(b"ebadf").expect("static atom")
}

fn posix_atom(p: PosixError) -> Atom {
    Atom::from_utf8(p.to_atom_str().as_bytes()).expect("posix atom")
}

fn error_term(reason: Atom) -> Term {
    let atom_error = Atom::from_utf8(b"error").expect("static atom");
    Term::tuple(vec![Term::atom(atom_error), Term::atom(reason)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(name: &str) -> Term {
        Term::atom(Atom::from_utf8(name.as_bytes()).expect("test atom"))
    }

    #[test]
    fn public_sendfile_options_match_file_wrapper_validation() {
        assert!(valid_public_options(&Term::nil()));
        assert!(valid_public_options(&Term::cons(
            Term::tuple(vec![atom("other"), atom("value")]),
            Term::nil(),
        )));
        assert!(valid_public_options(&Term::cons(
            Term::tuple(vec![atom("chunk_size"), Term::from(-1_i64)]),
            Term::nil(),
        )));
        assert!(!valid_public_options(&Term::cons(
            atom("chunk_size"),
            Term::nil(),
        )));
        assert!(!valid_public_options(&Term::cons(
            Term::tuple(vec![atom("chunk_size"), atom("large")]),
            Term::nil(),
        )));
        assert!(!valid_public_options(&atom("not_a_list")));
    }
}
