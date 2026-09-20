//! `prim_file:copy/3`: fd-to-fd file copy.
//!
//! ## OTP contract
//!
//! `prim_file:copy(Source, Dest, Length)` copies at most `Length` bytes from
//! the open file `Source` to the open file `Dest`. `Length` is either a
//! non-negative integer or the atom `infinity` (copy to EOF). Returns
//! `{ok, BytesCopied}` or `{error, Reason}`.
//!
//! OTP reference: `prim_file:copy/3` guards that both args are
//! `#file_descriptor{module=prim_file}`, then delegates to
//! `file:copy_opened/3`, whose `copy_opened_int/4` is a read/write loop
//! (64 KB chunks, recurses until `Length` bytes copied or EOF).
//!
//! ## Linux optimisation
//!
//! On Linux 4.5+, `copy_file_range(2)` copies data between two file
//! descriptors entirely in the kernel when both are regular files on the same
//! filesystem, with no userspace buffer round-trip. DREAM tries this first; if
//! the kernel returns `ENOSYS` (too old) or `EXDEV` (different filesystems /
//! unsupported fd type), it falls back to the portable read/write loop.
//!
//! OTP's prim_file source comments that the C BEAM does NOT use
//! `copy_file_range`; DREAM's Linux path is an additive optimisation.
//!
//! ## Non-Linux / fallback
//!
//! Portable read/write loop with chunks up to 128 KB (2x OTP's 64 KB) using
//! `rustix::io::{read, write}`. Finite limits below one chunk bound the
//! userspace buffer to that limit.
//!
//! ## Worker dispatch
//!
//! `copy_file_range(2)` and read/write loops can block for arbitrarily long on
//! large files. Under a scheduler slot, the body returns a trap and runs on
//! Tokio's blocking pool or DREAM's bounded no-runtime fallback. Direct
//! off-slot calls remain synchronous.

use std::fs::{File, OpenOptions};

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_file::PosixError;
use erly_file_host_core::posix::io_error_to_posix;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Copy between two filename terms without blocking a scheduler thread.
///
/// This is the interpreter-facing path for bare-filename
/// `file:copy/2,3`. Path decoding and length validation are pure; opening,
/// copying, and closing both files run as one dirty-I/O operation. Outside a
/// scheduler slot the operation remains synchronous for direct native callers.
///
/// `length_term` accepts the same shapes as OTP's `file:copy/3`: any atom
/// means copy to EOF, while a non-negative integer caps the transfer.
///
/// # Errors
///
/// Malformed paths or a negative/non-integer length return `{error, badarg}`.
/// Filesystem failures return `{error, Posix}`. Failure to admit dirty work
/// raises `system_limit`.
pub fn copy_paths(
    src_term: &Term,
    dst_term: &Term,
    length_term: &Term,
) -> Result<NativeOutcome, Exception> {
    let Ok(src_path) = crate::path::extract_path(src_term) else {
        return Ok(NativeOutcome::Return(error_term(atom_badarg())));
    };
    let Ok(dst_path) = crate::path::extract_path(dst_term) else {
        return Ok(NativeOutcome::Return(error_term(atom_badarg())));
    };
    let Some(limit) = copy_limit(length_term) else {
        return Ok(NativeOutcome::Return(error_term(atom_badarg())));
    };

    let operation = move |_token: dreamvm_resources::cancel::CancelToken| {
        let src = match File::open(&src_path) {
            Ok(file) => file,
            Err(error) => return Err(io_error_to_posix(&error)),
        };
        // `File::open` permits directories on Unix, while OTP's
        // `prim_file:open(Name, [read,binary])` rejects one before opening the
        // destination. Preserve both the error and the lack of destination
        // side effects.
        match src.metadata() {
            Ok(metadata) if metadata.is_dir() => {
                return Err(PosixError::Eisdir);
            }
            Ok(_) => {}
            Err(error) => return Err(io_error_to_posix(&error)),
        }
        let dst = match OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&dst_path)
        {
            Ok(file) => file,
            Err(error) => return Err(io_error_to_posix(&error)),
        };
        transfer_blocking(&src, &dst, limit)
    };
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(operation, |result| match result {
            Ok(copied) => crate::reply::ok_u64(copied),
            Err(posix) => error_term(posix_atom(posix)),
        })
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(operation, |result| match result {
            Ok(copied) => crate::reply::selected_ok_u64(copied),
            Err(posix) => crate::reply::selected_error_posix(posix),
        })
    }
}

/// `prim_file:copy(Source, Dest, Length) -> {ok, BytesCopied} | {error, Reason}`.
///
/// OTP reference: `prim_file:copy/3`.
pub(crate) fn copy(
    src_term: &Term,
    dst_term: &Term,
    length_term: &Term,
) -> Result<NativeOutcome, Exception> {
    // `prim_file:copy/3` guards Length before entering its body. Validate it
    // before either descriptor so invalid lengths raise from copy/3 even when
    // a descriptor term is also malformed.
    let Some(limit) = copy_limit(length_term) else {
        return Err(copy_function_clause());
    };

    // Extract both file handles. Both must be #file_descriptor{module=prim_file}.
    let src_handle = crate::handles::extract_handle(src_term)?;
    let dst_handle = crate::handles::extract_handle(dst_term)?;

    // Length: non-negative integer or atom (infinity). Matches OTP's guard:
    //   when is_integer(Length), Length >= 0; is_atom(Length)
    // `u64::MAX` is used internally as the "copy to EOF" sentinel.
    //
    // Length caps the bytes copied, so a value past the i61 immediate range
    // (boxed bignum) is valid -- OTP just copies to EOF. Probed on OTP 29.0.5:
    // `file:copy(Src, Dst, 1 bsl 61)` returns `{ok, 11}` for an 11-byte file,
    // not badarg. Accept the i64-fitting bignum (ADR 0013); a bignum beyond
    // i64 saturates to the EOF sentinel (it is far larger than any file).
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
// Worker dispatch
// ---------------------------------------------------------------------------

/// Offload the copy and return `NativeOutcome::Trap` under a scheduler slot.
///
/// The shared file helper selects Tokio's blocking pool or the bounded
/// no-runtime fallback and owns cancellation, accounting, completion wakeup,
/// and the `{error, closed}` dead-worker arm.
fn trap_io_copy(src: File, dst: File, limit: u64) -> Result<NativeOutcome, Exception> {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| transfer_blocking(&src, &dst, limit),
            |result| match result {
                Ok(copied) => crate::reply::ok_u64(copied),
                Err(posix) => error_term(posix_atom(posix)),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| transfer_blocking(&src, &dst, limit),
            |result| match result {
                Ok(copied) => crate::reply::selected_ok_u64(copied),
                Err(posix) => crate::reply::selected_error_posix(posix),
            },
        )
    }
}

/// Blocking copy executed on the selected offload worker.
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
/// OTP note: prim_file comments that the C BEAM does NOT use
/// `copy_file_range`; this is a DREAM-only optimisation, additive to BEAM
/// semantics.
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
/// Uses the current seek position of each fd, advancing them as data flows,
/// identical semantics to OTP's `file:copy_opened_int/4` which calls
/// `file:read/2` + `file:write/2` on the live handles.
///
/// Maximum chunk size: 128 KB, 2x OTP's 64 KB, matching the chunk size used in
/// `sendfile.rs` for consistency. A smaller finite limit bounds the initial
/// allocation to the most bytes this call can copy.
///
/// OTP reference: `file:copy_opened_int/4`.
fn transfer_readwrite(src: &File, dst: &File, limit: u64) -> Result<u64, PosixError> {
    use rustix::io::{read, write};
    use std::os::unix::io::AsFd;

    let buffer_len = readwrite_buffer_len(limit);
    if buffer_len == 0 {
        return Ok(0);
    }
    let mut buf = vec![0u8; buffer_len];
    let mut copied_total: u64 = 0;

    loop {
        let want = if limit == u64::MAX {
            buffer_len
        } else {
            std::cmp::min(limit - copied_total, buffer_len as u64) as usize
        };
        if want == 0 {
            break;
        }
        let n_read = read(src.as_fd(), &mut buf[..want]).map_err(errno_to_posix)?;
        if n_read == 0 {
            break; // EOF
        }
        // Write the chunk fully (short writes are retried). A successful
        // zero-byte write is classified through the same boundary as
        // `std::io::Write::write_all` instead of spinning this worker.
        crate::io_progress::write_all_with(&buf[..n_read], |remaining| {
            write(dst.as_fd(), remaining).map_err(errno_to_posix)
        })?;
        copied_total += n_read as u64;
    }
    Ok(copied_total)
}

const READWRITE_CHUNK: usize = 128 * 1024;

fn readwrite_buffer_len(limit: u64) -> usize {
    if limit == u64::MAX {
        READWRITE_CHUNK
    } else {
        std::cmp::min(limit, READWRITE_CHUNK as u64) as usize
    }
}

// ---------------------------------------------------------------------------
// Errno mapping
// ---------------------------------------------------------------------------

use crate::errno::errno_to_posix;

// ---------------------------------------------------------------------------
// Term constructors
// ---------------------------------------------------------------------------

/// The closed-descriptor error reason (`{error, einval}`); see the closed-handle
/// arms in `copy`.
fn atom_einval() -> Atom {
    Atom::from_utf8(b"einval").expect("static atom")
}

fn atom_badarg() -> Atom {
    Atom::from_utf8(b"badarg").expect("static atom")
}

fn copy_limit(length_term: &Term) -> Option<u64> {
    match length_term.view() {
        ReprView::Int(n) if n >= 0 => Some(n as u64),
        ReprView::BigInt(b) if b.sign() != num_bigint::Sign::Minus => {
            Some(num_traits::ToPrimitive::to_u64(b).unwrap_or(u64::MAX))
        }
        ReprView::Atom(_) => Some(u64::MAX),
        _ => None,
    }
}

fn copy_function_clause() -> Exception {
    Exception::function_clause_no_interner().with_synthetic_top_frame(
        Term::atom(Atom::from_utf8(b"prim_file").expect("static atom")),
        Term::atom(Atom::from_utf8(b"copy").expect("static atom")),
        Term::int(3),
    )
}

fn posix_atom(p: PosixError) -> Atom {
    Atom::from_utf8(p.to_atom_str().as_bytes()).expect("posix atom")
}

fn error_term(reason: Atom) -> Term {
    let atom_error = Atom::from_utf8(b"error").expect("static atom");
    Term::tuple(vec![Term::atom(atom_error), Term::atom(reason)])
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use std::sync::Arc;
    use std::task::{Context, Poll};
    use std::time::{Duration, Instant};

    use dreamvm_resources::{async_bif, blocking_pool};

    #[test]
    fn opened_copy_invalid_lengths_fail_the_wrapper_clause_before_descriptors() {
        for length in [Term::int(-1), Term::float(1.0)] {
            let error = copy(&Term::nil(), &Term::nil(), &length).unwrap_err();
            assert_eq!(
                error.value,
                Term::atom(Atom::from_utf8(b"function_clause").unwrap())
            );
            assert_eq!(
                error.synthetic_top_frame.as_deref(),
                Some(&(
                    Term::atom(Atom::from_utf8(b"prim_file").unwrap()),
                    Term::atom(Atom::from_utf8(b"copy").unwrap()),
                    Term::int(3),
                ))
            );
        }
        assert_eq!(
            copy_limit(&Term::atom(Atom::from_utf8(b"anything").unwrap())),
            Some(u64::MAX)
        );
    }

    use super::*;

    fn test_pid() -> dreamvm_term::Pid {
        let node = Atom::from_utf8(b"nonode@nohost").expect("static atom");
        dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 1, 0, 0))
    }

    fn path_term(path: &std::path::Path) -> Term {
        Term::binary(path.as_os_str().as_encoded_bytes().to_vec())
    }

    #[test]
    fn readwrite_buffer_is_bounded_by_the_copy_limit() {
        assert_eq!(readwrite_buffer_len(0), 0);
        assert_eq!(readwrite_buffer_len(64), 64);
        assert_eq!(
            readwrite_buffer_len(READWRITE_CHUNK as u64),
            READWRITE_CHUNK
        );
        assert_eq!(
            readwrite_buffer_len(READWRITE_CHUNK as u64 + 1),
            READWRITE_CHUNK
        );
        assert_eq!(readwrite_buffer_len(u64::MAX), READWRITE_CHUNK);
    }

    #[test]
    fn readwrite_fallback_copies_a_small_finite_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src_path = dir.path().join("source");
        let dst_path = dir.path().join("destination");
        let content: Vec<u8> = (0..=255).collect();
        std::fs::write(&src_path, &content).expect("write source");
        let src = File::open(src_path).expect("open source");
        let dst = File::create(&dst_path).expect("create destination");

        assert_eq!(transfer_readwrite(&src, &dst, 64), Ok(64));
        drop(dst);
        assert_eq!(
            std::fs::read(dst_path).expect("read destination"),
            content[..64]
        );
    }

    /// A scheduler-attributed path copy must return before the filesystem work
    /// completes and hand the result back through a trap.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn attributed_path_copy_traps_and_completes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("source");
        let dst = dir.path().join("destination");
        std::fs::write(&src, b"scheduler-safe-copy").expect("write source");

        let accounting = Arc::new(blocking_pool::BlockingPoolAccounting::with_known_pool_size(
            1,
        ));
        blocking_pool::set_current(Arc::clone(&accounting));
        async_bif::set_current_pid(test_pid());
        let outcome = copy_paths(
            &path_term(&src),
            &path_term(&dst),
            &Term::atom(Atom::from_utf8(b"infinity").expect("static atom")),
        )
        .expect("path copy admission");
        async_bif::clear_current_pid();
        blocking_pool::clear_current();

        let NativeOutcome::Trap(mut trap) = outcome else {
            panic!("scheduler-attributed path copy must trap, got {outcome:?}");
        };
        // Trap futures are polled by the scheduler at slot boundaries and
        // intentionally do not register the ordinary task waker. Mirror that
        // polling discipline here.
        let waker = std::task::Waker::noop();
        let mut context = Context::from_waker(waker);
        let deadline = Instant::now() + Duration::from_secs(2);
        let result = loop {
            match trap.as_mut().poll(&mut context) {
                Poll::Ready(result) => break result.expect("path copy completion"),
                Poll::Pending if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Poll::Pending => panic!("path copy trap did not complete"),
            }
        };
        assert!(matches!(
            result.view(),
            ReprView::Tuple(fields)
                if fields.len() == 2
                    && matches!(fields[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok")
                    && matches!(
                        fields[1].view(),
                        ReprView::Int(n) if n == b"scheduler-safe-copy".len() as i64
                    )
        ));
        assert_eq!(
            std::fs::read(&dst).expect("read destination"),
            b"scheduler-safe-copy"
        );
        let drain_deadline = Instant::now() + Duration::from_secs(2);
        while accounting.in_flight() != 0 && Instant::now() < drain_deadline {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            accounting.in_flight(),
            0,
            "blocking-pool accounting must drain after completion"
        );
    }
}
