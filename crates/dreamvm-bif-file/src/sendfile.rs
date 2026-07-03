//! `prim_file:sendfile/8` -- zero-copy file-to-socket transfer.
//!
//! ## OTP contract
//!
//! `prim_file:sendfile(Fd, Socket, Offset, Bytes, ChunkSize, Headers, Trailers, Flags)`
//! transfers `Bytes` bytes from the open file `Fd` starting at `Offset` to
//! the TCP socket `Socket`. The `ChunkSize`, `Headers`, `Trailers`, and
//! `Flags` arguments are no-op'd in modern OTP (the sendfile/8 clause that
//! accepts non-empty Headers / Trailers / Flags returns `{error, enotsup}`;
//! DREAM does the same). Returns `{ok, BytesSent}` or `{error, Reason}`.
//!
//! `Bytes = 0` means "send the whole file from Offset to EOF", matching OTP's
//! `sendfile_1/4` which maps 0 -> `(1 bsl 63) - 1`. `Bytes` must be an integer:
//! OTP's `prim_inet:sendfile/4` guards `not is_integer(Length) -> {error,
//! badarg}`, so a non-integer (e.g. an atom) yields `{error, badarg}`, not a
//! whole-file send.
//!
//! OTP reference:
//! - `erts/preloaded/src/prim_file.erl:420` `sendfile/8`.
//! - `erts/preloaded/src/prim_inet.erl:735` `sendfile/4`.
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
//! ## Async dispatch
//!
//! `sendfile(2)` can block for arbitrarily long (e.g. large files, slow
//! clients). To avoid wedging the scheduler thread, the body spawns the I/O
//! work as a tokio task and returns `NativeOutcome::Trap(future)`. The scheduler
//! resumes the process when the join handle resolves. This mirrors the trap
//! pattern in `dreamvm-bif-inet::trap` (K1).
//!
//! The off-slot path (unit tests without a scheduler) drives the future
//! synchronously via `block_on`, matching `dreamvm-bif-inet::trap::trap_io`.
//!
//! ## Layer
//!
//! This module is in `dreamvm-bif-file` (layer 6). It imports
//! `dreamvm_bif_inet::extract_socket_fd` (also layer 6; same-layer DAG
//! allowed per ADR 0001 / `crates/xtask/src/main.rs::layer_map`).

use std::os::unix::io::OwnedFd;
use std::sync::Arc;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::async_bif;
use dreamvm_term::{ReprView, Term};
use erly_file::PosixError;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// `prim_file:sendfile(Fd, Socket, Offset, Bytes, ChunkSize, Headers, Trailers, Flags)`
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:420`.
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
    // OTP prim_file.erl:438: the clause with non-empty Headers / Trailers /
    // Flags returns {error, enotsup}. The supported clause requires `[], [], _`
    // for those three. We follow the same guard here.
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

    // Dispatch the blocking I/O as a tokio task so the scheduler thread is
    // not wedged for the duration of the transfer.
    trap_io_sendfile(cloned_file, socket_fd, offset, byte_count)
}

// ---------------------------------------------------------------------------
// Async dispatch (mirrors trap_io in dreamvm-bif-inet::trap)
// ---------------------------------------------------------------------------

/// Spawn the sendfile I/O work as a tokio task and return `NativeOutcome::Trap`.
///
/// Off-slot path (unit tests): drives synchronously via `block_on` and
/// returns `NativeOutcome::Return`. Mirrors `dreamvm_bif_inet::trap::trap_io`.
fn trap_io_sendfile(
    file: std::fs::File,
    socket_fd: Arc<OwnedFd>,
    offset: u64,
    byte_count: u64,
) -> Result<NativeOutcome, Exception> {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(h) => h,
        Err(_) => return Err(Exception::badarg_no_interner()),
    };

    let fut = async move { do_sendfile(file, socket_fd, offset, byte_count).await };

    if async_bif::owning_pid_attribution().is_some() {
        // In-scheduler slot: spawn + wrap JoinHandle.
        let join_handle = handle.spawn(fut);
        let trap: std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Term, Exception>> + Send + 'static>,
        > = Box::pin(async move {
            match join_handle.await {
                Ok(result) => Ok(result),
                Err(_) => Ok(error_term(atom_closed())),
            }
        });
        tracing::trace!(target: "dreamvm_bif_file::sendfile", "sendfile_trap_armed");
        Ok(NativeOutcome::Trap(trap))
    } else {
        // Off-slot (unit tests): drive synchronously.
        Ok(NativeOutcome::Return(handle.block_on(fut)))
    }
}

// ---------------------------------------------------------------------------
// Core transfer logic
// ---------------------------------------------------------------------------

/// Perform the actual file-to-socket transfer.
///
/// Returns the `{ok, BytesSent}` or `{error, Reason}` Term.
async fn do_sendfile(
    file: std::fs::File,
    socket_fd: Arc<OwnedFd>,
    offset: u64,
    byte_count: u64,
) -> Term {
    // The actual I/O is blocking; run on the tokio blocking pool so we do not
    // stall the async runtime threads.
    let result = tokio::task::spawn_blocking(move || {
        transfer_blocking(&file, &socket_fd, offset, byte_count)
    })
    .await;

    match result {
        Ok(Ok(sent)) => ok_int(sent as i64),
        Ok(Err(posix)) => error_term(posix_atom(posix)),
        Err(_join_err) => error_term(atom_closed()),
    }
}

/// Blocking transfer executed on the tokio blocking pool.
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
/// OTP analogue: `prim_inet.erl:773` `sendfile_1/4` issues
/// `ctl_cmd(S, TCP_REQ_SENDFILE, ...)` which maps to the `sendfile(2)` call
/// in `inet_drv.c`.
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
/// `prim_file.erl` would need to do on a platform without a suitable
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
        // Write the chunk to the socket.
        let mut written = 0usize;
        while written < n_read {
            let n = write(socket_fd.as_fd(), &buf[written..n_read])
                .map_err(|e| rustix_errno_to_posix(e))?;
            written += n;
        }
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

/// Map a `rustix::io::Errno` to a `PosixError`.
///
/// Covers the errno values that `sendfile(2)` and `pread(2)` / `write(2)`
/// can plausibly return on the sendfile path. `PosixError` does not include
/// socket-specific codes (e.g. `ECONNRESET`); those fall through to `Eio`,
/// which surfaces as `{error, eio}` to the caller (OTP's sendfile path in
/// `prim_inet.erl:780` delivers any error as-is; the caller pattern-matches
/// `{error, Reason}` without inspecting the exact atom, so `eio` is safe).
fn rustix_errno_to_posix(e: rustix::io::Errno) -> PosixError {
    use rustix::io::Errno;
    match e {
        Errno::AGAIN => PosixError::Eagain,
        Errno::BADF => PosixError::Ebadf,
        Errno::INVAL => PosixError::Einval,
        Errno::IO => PosixError::Eio,
        Errno::NXIO => PosixError::Enxio,
        Errno::PIPE => PosixError::Epipe,
        _ => PosixError::Eio,
    }
}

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

fn atom_closed() -> Atom {
    Atom::from_utf8(b"closed").expect("static atom")
}

fn posix_atom(p: PosixError) -> Atom {
    Atom::from_utf8(p.to_atom_str().as_bytes()).expect("posix atom")
}

fn error_term(reason: Atom) -> Term {
    let atom_error = Atom::from_utf8(b"error").expect("static atom");
    Term::tuple(vec![Term::atom(atom_error), Term::atom(reason)])
}

fn ok_int(n: i64) -> Term {
    let atom_ok = Atom::from_utf8(b"ok").expect("static atom");
    Term::tuple(vec![Term::atom(atom_ok), Term::from(n)])
}
