//! `prim_file:sync/1` and `prim_file:datasync/1`.
//!
//! ## OTP contracts
//!
//! - `prim_file:sync(Fd) -> ok | {error, Reason}`.
//!   Flushes OS page-cache writes to the storage device (full `fsync`).
//!   OTP reference: `prim_file:sync/1` (`sync_nif(FRef, 0)`).
//!
//! - `prim_file:datasync(Fd) -> ok | {error, Reason}`.
//!   Like `sync/1` but does not flush file metadata that is not needed to
//!   recover the data (partial `fdatasync`). OTP reference:
//!   `prim_file:datasync/1` (`sync_nif(FRef, 1)`). The OTP `sync_nif` uses the
//!   second argument as a `data_only` flag: 0 = `fsync`, 1 = `fdatasync`.
//!
//! ## Async dispatch
//!
//! `fsync(2)` / `fdatasync(2)` can block for arbitrarily long on HDDs or
//! remote filesystems. Both use `NativeOutcome::Trap(future)` per the established
//! pattern from `sendfile.rs` / `copy.rs`.

use std::fs::File;

use dreamvm_error::{Exception, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_term::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// prim_file:sync/1
// ---------------------------------------------------------------------------

/// `prim_file:sync(Fd) -> ok | {error, Reason}`.
///
/// OTP reference: `prim_file:sync/1`.
pub(crate) fn sync(fd_term: &Term) -> Result<NativeOutcome, Exception> {
    let Some(file) = extract_file(fd_term)? else {
        return Ok(NativeOutcome::Return(error_term(atom_einval())));
    };
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable(move |_token| sync_result_term(blocking_fsync(&file)))
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_resume_with(
            move |_token| blocking_fsync(&file),
            |result| Ok(sync_result_term(result)),
            |result| Box::new(SyncResumeRecipe::io(result)),
            || Box::new(SyncResumeRecipe::closed()),
        )
    }
}

/// Blocking `fsync(2)` via `rustix::fs::fsync`.
fn blocking_fsync(file: &File) -> Result<(), rustix::io::Errno> {
    use rustix::fs::fsync;
    use std::os::unix::io::AsFd;

    fsync(file.as_fd())
}

// ---------------------------------------------------------------------------
// prim_file:datasync/1
// ---------------------------------------------------------------------------

/// `prim_file:datasync(Fd) -> ok | {error, Reason}`.
///
/// OTP reference: `prim_file:datasync/1`.
pub(crate) fn datasync(fd_term: &Term) -> Result<NativeOutcome, Exception> {
    let Some(file) = extract_file(fd_term)? else {
        return Ok(NativeOutcome::Return(error_term(atom_einval())));
    };
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable(move |_token| sync_result_term(blocking_fdatasync(&file)))
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_resume_with(
            move |_token| blocking_fdatasync(&file),
            |result| Ok(sync_result_term(result)),
            |result| Box::new(SyncResumeRecipe::io(result)),
            || Box::new(SyncResumeRecipe::closed()),
        )
    }
}

/// Blocking `fdatasync(2)` via `rustix::fs::fdatasync`.
fn blocking_fdatasync(file: &File) -> Result<(), rustix::io::Errno> {
    use rustix::fs::fdatasync;
    use std::os::unix::io::AsFd;

    fdatasync(file.as_fd())
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Extract the underlying `File` from a `#file_descriptor{}` term.
///
/// Returns `Ok(None)` when the handle is already closed. OTP's prim_file NIF
/// `file_handle_wrapper` returns `{error, einval}` for a CLOSED descriptor, and
/// `sync/1` / `datasync/1` pass the tuple through unchanged; the caller emits
/// that term. `Err(badarg)` is reserved for a malformed fd term (wrong tuple
/// shape).
fn extract_file(fd_term: &Term) -> Result<Option<File>, Exception> {
    let handle = crate::handles::extract_handle(fd_term)?;
    let guard = handle
        .file_ref()
        .lock()
        .expect("PrimFileHandle mutex poisoned in sync/datasync");
    match &*guard {
        None => Ok(None),
        Some(f) => f
            .try_clone()
            .map(Some)
            .map_err(|_| Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// Term constructors
// ---------------------------------------------------------------------------

fn atom_ok() -> Term {
    Term::atom(Atom::from_utf8(b"ok").expect("static atom"))
}

fn sync_result_term(result: Result<(), rustix::io::Errno>) -> Term {
    match result {
        Ok(()) => atom_ok(),
        Err(error) => error_term(errno_to_atom(error)),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SyncResumeResult {
    Io(Result<(), rustix::io::Errno>),
    Closed,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SyncResumeRecipe {
    result: SyncResumeResult,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SyncResumeRecipe {
    fn io(result: Result<(), rustix::io::Errno>) -> Self {
        Self {
            result: SyncResumeResult::Io(result),
        }
    }

    fn closed() -> Self {
        Self {
            result: SyncResumeResult::Closed,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SyncResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            match self.result {
                SyncResumeResult::Io(Ok(())) => {
                    let ok = builder.atom(Atom::known("ok"))?;
                    builder.select_result(ok)
                }
                SyncResumeResult::Io(Err(error)) => {
                    let error_tag = builder.atom(Atom::known("error"))?;
                    let reason = builder.atom(errno_to_atom(error))?;
                    let tuple = builder.tuple(&[error_tag, reason])?;
                    builder.select_result(tuple)
                }
                SyncResumeResult::Closed => {
                    let error_tag = builder.atom(Atom::known("error"))?;
                    let closed = builder.atom(Atom::known("closed"))?;
                    let tuple = builder.tuple(&[error_tag, closed])?;
                    builder.select_result(tuple)
                }
            }
        })
    }
}

/// The closed-descriptor error reason (`{error, einval}`); see `extract_file`.
fn atom_einval() -> Atom {
    Atom::from_utf8(b"einval").expect("static atom")
}

fn error_term(reason: Atom) -> Term {
    let atom_error = Atom::from_utf8(b"error").expect("static atom");
    Term::tuple(vec![Term::atom(atom_error), Term::atom(reason)])
}

use crate::errno::errno_to_atom;

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use super::*;
    use dreamvm_term::{ErasedResource, ReprView};
    use tempfile::NamedTempFile;

    fn rt() -> &'static tokio::runtime::Runtime {
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"))
    }

    fn unwrap_bif(br: NativeOutcome) -> Term {
        match br {
            NativeOutcome::Return(t) => t,
            NativeOutcome::Except(exc) => panic!("unexpected Except in off-slot test: {exc:?}"),
            NativeOutcome::Trap(_) => panic!("unexpected Trap in off-slot test"),
            NativeOutcome::Yielding(_) => panic!("unexpected Yielding in off-slot test"),
            NativeOutcome::ApplyFunCall { .. } => panic!("unexpected ApplyFunCall"),
            NativeOutcome::AwaitMailbox(_) => panic!("unexpected AwaitMailbox"),
        }
    }

    fn open_temp_fd() -> (Term, NamedTempFile) {
        let tmp = NamedTempFile::new().expect("tempfile");
        // [read, write, binary] -- OTP: `read_write` is not a valid mode list atom.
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
        let fd_term = if let ReprView::Tuple(elems) = fd_result.view() {
            elems[1].clone()
        } else {
            panic!("expected outer ok-tuple from open");
        };
        (fd_term, tmp)
    }

    fn term_tag(t: &Term) -> String {
        match t.view() {
            ReprView::Atom(a) => a.atom().as_str().to_owned(),
            ReprView::Tuple(elems) => {
                if let ReprView::Atom(a) = elems[0].view() {
                    a.atom().as_str().to_owned()
                } else {
                    "<unknown>".to_owned()
                }
            }
            _ => "<unknown>".to_owned(),
        }
    }

    #[test]
    fn sync_happy_path() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"durability check").expect("write");

        let result = unwrap_bif(sync(&fd).expect("sync should not raise"));
        assert_eq!(term_tag(&result), "ok", "sync should return ok");
    }

    #[test]
    fn sync_closed_fd_returns_einval() {
        // Closed handle: OTP's prim_file NIF returns `{error, einval}` for a
        // CLOSED descriptor and `sync/1` passes it through unchanged
        // (`erts/preloaded/src/prim_file.erl:290-296`). Returned before I/O.
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        crate::handles::extract_handle(&fd)
            .expect("extract handle")
            .force_close();
        let result = unwrap_bif(sync(&fd).expect("sync should not raise on closed fd"));
        assert_eq!(
            result,
            error_term(atom_einval()),
            "sync on closed handle must yield {{error, einval}}"
        );
    }

    #[test]
    fn datasync_happy_path() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"datasync check").expect("write");

        let result = unwrap_bif(datasync(&fd).expect("datasync should not raise"));
        assert_eq!(term_tag(&result), "ok", "datasync should return ok");
    }

    #[test]
    fn datasync_closed_fd_returns_einval() {
        // Closed handle: OTP returns `{error, einval}` for a CLOSED descriptor
        // and `datasync/1` passes it through unchanged
        // (`erts/preloaded/src/prim_file.erl:298-304`). Returned before I/O.
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        crate::handles::extract_handle(&fd)
            .expect("extract handle")
            .force_close();
        let result = unwrap_bif(datasync(&fd).expect("datasync should not raise on closed fd"));
        assert_eq!(
            result,
            error_term(atom_einval()),
            "datasync on closed handle must yield {{error, einval}}"
        );
    }
}
