//! `prim_file:copy/3` -- fd-to-fd file copy.
//!
//! ## OTP contract
//!
//! `prim_file:copy(Source, Dest, Length)` copies at most `Length` bytes from
//! the open file `Source` to the open file `Dest`. `Length` is either a
//! non-negative integer or the atom `infinity` (copy to EOF). Returns
//! `{ok, BytesCopied}` or `{error, Reason}`.
//!
//! OTP reference:
//! - `erts/preloaded/src/prim_file.erl:124` `copy/3`: guards that both args
//!   are `#file_descriptor{module=prim_file}`, then delegates to
//!   `file:copy_opened/3`.
//! - `lib/kernel/src/file.erl:2141` `copy_opened_int/4`: the read/write loop
//!   (64 KB chunks, recurses until `Length` bytes copied or EOF).
//!
//! ## Linux optimisation
//!
//! On Linux 4.5+, `copy_file_range(2)` copies data between two file
//! descriptors entirely in the kernel when both are regular files on the same
//! filesystem -- no userspace buffer round-trip. DREAM tries this first; if
//! the kernel returns `ENOSYS` (too old) or `EXDEV` (different filesystems /
//! unsupported fd type), it falls back to the portable read/write loop.
//!
//! OTP's comment in `prim_file.erl:129` ("XXX Should be moved down to the
//! driver for optimization") acknowledges that the C BEAM does NOT use
//! `copy_file_range`; DREAM's Linux path is an additive optimisation.
//!
//! ## Non-Linux / fallback
//!
//! Portable read/write loop with 128 KB chunks (2x OTP's 64 KB from
//! `file.erl:2142`) using `rustix::io::{read, write}`.
//!
//! ## Async dispatch
//!
//! `copy_file_range(2)` and read/write loops can block for arbitrarily long on
//! large files. The body returns `NativeOutcome::Trap(future)` so the scheduler
//! thread is not wedged. Mirrors the pattern in `sendfile.rs`.

use std::fs::File;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::async_bif;
use dreamvm_term::{ReprView, Term};
use erly_file::PosixError;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// `prim_file:copy(Source, Dest, Length) -> {ok, BytesCopied} | {error, Reason}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:124`.
pub(crate) fn copy(
    src_term: &Term,
    dst_term: &Term,
    length_term: &Term,
) -> Result<NativeOutcome, Exception> {
    // Extract both file handles. Both must be #file_descriptor{module=prim_file}.
    let src_handle = crate::handles::extract_handle(src_term)?;
    let dst_handle = crate::handles::extract_handle(dst_term)?;

    // Length: non-negative integer or atom (infinity). Matches OTP's guard:
    //   when is_integer(Length), Length >= 0; is_atom(Length)
    // `u64::MAX` is used internally as the "copy to EOF" sentinel.
    //
    // Length caps the bytes copied, so a value past the i61 immediate range
    // (boxed bignum) is valid -- OTP just copies to EOF. Probed on OTP 29.0.1:
    // `file:copy(Src, Dst, 1 bsl 61)` returns `{ok, 11}` for an 11-byte file,
    // not badarg. Accept the i64-fitting bignum (ADR 0013); a bignum beyond
    // i64 saturates to the EOF sentinel (it is far larger than any file).
    let limit: u64 = match length_term.view() {
        ReprView::Int(n) if n >= 0 => n as u64,
        ReprView::BigInt(b) if b.sign() != num_bigint::Sign::Minus => {
            num_traits::ToPrimitive::to_u64(b).unwrap_or(u64::MAX)
        }
        ReprView::Atom(_) => u64::MAX, // infinity (atom > integer in OTP term order)
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Clone both Files for the async task (same pattern as sendfile.rs).
    //
    // OTP `prim_file:copy/3` delegates to `file:copy_opened/3`, which drives
    // `file:read/2` + `file:write/2` on the live handles. On a CLOSED handle
    // the underlying prim_file NIF returns `{error, einval}` (the NIF's CLOSED
    // state arm), which the copy loop surfaces unchanged. Reference:
    // `erts/preloaded/src/prim_file.erl:124-141`, `lib/kernel/src/file.erl`
    // `copy_opened_int/4`, `erts/emulator/nifs/common/prim_file_nif.c:339-354`.
    let src_file = {
        let guard = src_handle
            .file_ref()
            .lock()
            .expect("PrimFileHandle mutex poisoned in copy (src)");
        match &*guard {
            None => return Ok(NativeOutcome::Return(error_term(atom_einval()))),
            Some(f) => f.try_clone().map_err(|_| Exception::badarg_no_interner())?,
        }
    };
    let dst_file = {
        let guard = dst_handle
            .file_ref()
            .lock()
            .expect("PrimFileHandle mutex poisoned in copy (dst)");
        match &*guard {
            None => return Ok(NativeOutcome::Return(error_term(atom_einval()))),
            Some(f) => f.try_clone().map_err(|_| Exception::badarg_no_interner())?,
        }
    };

    trap_io_copy(src_file, dst_file, limit)
}

// ---------------------------------------------------------------------------
// Async dispatch
// ---------------------------------------------------------------------------

/// Spawn the copy I/O work as a tokio task and return `NativeOutcome::Trap`.
///
/// Off-slot path (unit tests): drives synchronously via `block_on`.
/// Mirrors `trap_io_sendfile` in `sendfile.rs`.
fn trap_io_copy(src: File, dst: File, limit: u64) -> Result<NativeOutcome, Exception> {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(h) => h,
        Err(_) => return Err(Exception::badarg_no_interner()),
    };

    let fut = async move { do_copy(src, dst, limit).await };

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
        tracing::trace!(target: "dreamvm_bif_file::copy", "copy_trap_armed");
        Ok(NativeOutcome::Trap(trap))
    } else {
        // Off-slot (unit tests): drive synchronously.
        Ok(NativeOutcome::Return(handle.block_on(fut)))
    }
}

// ---------------------------------------------------------------------------
// Core transfer logic
// ---------------------------------------------------------------------------

/// Drive the actual copy on the tokio blocking pool.
async fn do_copy(src: File, dst: File, limit: u64) -> Term {
    let result = tokio::task::spawn_blocking(move || transfer_blocking(&src, &dst, limit)).await;

    match result {
        Ok(Ok(copied)) => ok_int(copied as i64),
        Ok(Err(posix)) => error_term(posix_atom(posix)),
        Err(_join_err) => error_term(atom_closed()),
    }
}

/// Blocking copy executed on the tokio blocking pool.
///
/// On Linux: attempts `copy_file_range(2)` first; falls back to the
/// read/write loop on `ENOSYS` or `EXDEV`.
/// On non-Linux: read/write loop directly.
fn transfer_blocking(src: &File, dst: &File, limit: u64) -> Result<u64, PosixError> {
    #[cfg(target_os = "linux")]
    {
        match transfer_copy_file_range(src, dst, limit) {
            Ok(n) => return Ok(n),
            Err(CopyFileRangeOutcome::Unsupported) => {} // fall through to read/write loop
            Err(CopyFileRangeOutcome::Posix(e)) => return Err(e),
        }
    }
    transfer_readwrite(src, dst, limit)
}

// ---------------------------------------------------------------------------
// Linux: copy_file_range(2)
// ---------------------------------------------------------------------------

/// Outcome of a `copy_file_range(2)` attempt.
#[cfg(target_os = "linux")]
enum CopyFileRangeOutcome {
    /// Syscall unsupported (`ENOSYS`) or cross-device (`EXDEV`): caller should
    /// fall back to the read/write loop.
    Unsupported,
    /// A real I/O error.
    Posix(PosixError),
}

/// Try `copy_file_range(2)` for the whole transfer.
///
/// `copy_file_range(2)` reads from the current file offset of `src` and writes
/// to the current file offset of `dst` when `off_in` / `off_out` are `None`.
/// This matches OTP's `file:copy_opened_int/4` which calls `read/2` + `write/2`
/// on the live file handles (consuming the current seek position in each).
///
/// OTP note: `prim_file.erl:129` comments "XXX Should be moved down to the
/// driver for optimization" -- C BEAM does NOT use `copy_file_range`; this
/// is a DREAM-only optimisation, additive to BEAM semantics.
#[cfg(target_os = "linux")]
fn transfer_copy_file_range(
    src: &File,
    dst: &File,
    limit: u64,
) -> Result<u64, CopyFileRangeOutcome> {
    use rustix::fs::copy_file_range;
    use rustix::io::Errno;
    use std::os::unix::io::AsFd;

    // 512 MB per call: large enough to copy most files in one syscall,
    // small enough to avoid overflow on usize-constrained platforms.
    const CHUNK: usize = 512 * 1024 * 1024;

    let mut copied_total: u64 = 0;
    loop {
        let want = if limit == u64::MAX {
            CHUNK
        } else {
            std::cmp::min(limit - copied_total, CHUNK as u64) as usize
        };
        if want == 0 {
            break;
        }
        // Pass `None` for both offsets: use the file descriptors' current
        // seek positions, advancing them as data is copied.
        match copy_file_range(src.as_fd(), None, dst.as_fd(), None, want) {
            Ok(0) => break, // EOF on source
            Ok(n) => {
                copied_total += n as u64;
            }
            Err(Errno::NOSYS) | Err(Errno::XDEV) => {
                if copied_total == 0 {
                    // Nothing copied yet -- safe to fall back.
                    return Err(CopyFileRangeOutcome::Unsupported);
                }
                // Partially through and now XDEV (shouldn't happen in practice;
                // treat as a hard error at this point).
                return Err(CopyFileRangeOutcome::Posix(PosixError::Exdev));
            }
            Err(e) => return Err(CopyFileRangeOutcome::Posix(errno_to_posix(e))),
        }
    }
    Ok(copied_total)
}

// ---------------------------------------------------------------------------
// Portable: read/write loop
// ---------------------------------------------------------------------------

/// Portable read/write loop using `rustix::io::{read, write}`.
///
/// Uses the current seek position of each fd, advancing them as data flows --
/// identical semantics to OTP's `file:copy_opened_int/4` (`file.erl:2141`)
/// which calls `file:read/2` + `file:write/2` on the live handles.
///
/// Chunk size: 128 KB -- 2x OTP's 64 KB (`file.erl:2142`), matching the
/// chunk size used in `sendfile.rs` for consistency.
///
/// OTP reference: `lib/kernel/src/file.erl:2141` `copy_opened_int/4`.
fn transfer_readwrite(src: &File, dst: &File, limit: u64) -> Result<u64, PosixError> {
    use rustix::io::{read, write};
    use std::os::unix::io::AsFd;

    const CHUNK: usize = 128 * 1024;
    let mut buf = vec![0u8; CHUNK];
    let mut copied_total: u64 = 0;

    loop {
        let want = if limit == u64::MAX {
            CHUNK
        } else {
            std::cmp::min(limit - copied_total, CHUNK as u64) as usize
        };
        if want == 0 {
            break;
        }
        let n_read = read(src.as_fd(), &mut buf[..want]).map_err(errno_to_posix)?;
        if n_read == 0 {
            break; // EOF
        }
        // Write the chunk fully (short writes are retried).
        let mut written = 0usize;
        while written < n_read {
            let n = write(dst.as_fd(), &buf[written..n_read]).map_err(errno_to_posix)?;
            written += n;
        }
        copied_total += n_read as u64;
    }
    Ok(copied_total)
}

// ---------------------------------------------------------------------------
// Errno mapping
// ---------------------------------------------------------------------------

/// Map a `rustix::io::Errno` to a `PosixError`.
fn errno_to_posix(e: rustix::io::Errno) -> PosixError {
    use rustix::io::Errno;
    match e {
        Errno::AGAIN => PosixError::Eagain,
        Errno::BADF => PosixError::Ebadf,
        Errno::INVAL => PosixError::Einval,
        Errno::IO => PosixError::Eio,
        Errno::NXIO => PosixError::Enxio,
        Errno::NOSPC => PosixError::Enospc,
        Errno::XDEV => PosixError::Exdev,
        _ => PosixError::Eio,
    }
}

// ---------------------------------------------------------------------------
// Term constructors
// ---------------------------------------------------------------------------

/// The closed-descriptor error reason (`{error, einval}`); see the closed-handle
/// arms in `copy`.
fn atom_einval() -> Atom {
    Atom::from_utf8(b"einval").expect("static atom")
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
