//! `prim_file:sync/1` and `prim_file:datasync/1`.
//!
//! ## OTP contracts
//!
//! - `prim_file:sync(Fd) -> ok | {error, Reason}`.
//!   Flushes OS page-cache writes to the storage device (full `fsync`).
//!   OTP reference: `prim_file.erl:290` `sync/1` -> `sync_nif(FRef, 0)`.
//!
//! - `prim_file:datasync(Fd) -> ok | {error, Reason}`.
//!   Like `sync/1` but does not flush file metadata that is not needed to
//!   recover the data (partial `fdatasync`). OTP reference: `prim_file.erl:298`
//!   `datasync/1` -> `sync_nif(FRef, 1)`. The OTP `sync_nif` uses the second
//!   argument as a `data_only` flag: 0 = `fsync`, 1 = `fdatasync`.
//!
//! ## Async dispatch
//!
//! `fsync(2)` / `fdatasync(2)` can block for arbitrarily long on HDDs or
//! remote filesystems. Both use `NativeOutcome::Trap(future)` per the established
//! pattern from `sendfile.rs` / `copy.rs`.

use std::fs::File;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::async_bif;
use dreamvm_term::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// prim_file:sync/1
// ---------------------------------------------------------------------------

/// `prim_file:sync(Fd) -> ok | {error, Reason}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:290`.
pub(crate) fn sync(fd_term: &Term) -> Result<NativeOutcome, Exception> {
    let Some(file) = extract_file(fd_term)? else {
        return Ok(NativeOutcome::Return(error_term(atom_einval())));
    };
    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_fsync(&file))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Blocking `fsync(2)` via `rustix::fs::fsync`.
fn blocking_fsync(file: &File) -> Term {
    use rustix::fs::fsync;
    use std::os::unix::io::AsFd;

    match fsync(file.as_fd()) {
        Ok(()) => atom_ok(),
        Err(e) => error_term(errno_to_atom(e)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:datasync/1
// ---------------------------------------------------------------------------

/// `prim_file:datasync(Fd) -> ok | {error, Reason}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:298`.
pub(crate) fn datasync(fd_term: &Term) -> Result<NativeOutcome, Exception> {
    let Some(file) = extract_file(fd_term)? else {
        return Ok(NativeOutcome::Return(error_term(atom_einval())));
    };
    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_fdatasync(&file))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Blocking `fdatasync(2)` via `rustix::fs::fdatasync`.
fn blocking_fdatasync(file: &File) -> Term {
    use rustix::fs::fdatasync;
    use std::os::unix::io::AsFd;

    match fdatasync(file.as_fd()) {
        Ok(()) => atom_ok(),
        Err(e) => error_term(errno_to_atom(e)),
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Extract the underlying `File` from a `#file_descriptor{}` term.
///
/// Returns `Ok(None)` when the handle is already closed. OTP's prim_file NIF
/// `file_handle_wrapper` returns `{error, einval}` for a CLOSED descriptor, and
/// `sync/1` / `datasync/1` pass the tuple through unchanged
/// (`erts/preloaded/src/prim_file.erl:290-304`,
/// `erts/emulator/nifs/common/prim_file_nif.c:339-354`); the caller emits that
/// term. `Err(badarg)` is reserved for a malformed fd term (wrong tuple shape).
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

/// Spawn an async task and return `NativeOutcome::Trap`, or drive synchronously
/// when running outside the scheduler (unit tests). Mirrors `trap_io` in
/// `read_pos.rs`.
fn trap_io(
    fut: impl std::future::Future<Output = Term> + Send + 'static,
) -> Result<NativeOutcome, Exception> {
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
        Ok(NativeOutcome::Trap(trap))
    } else {
        Ok(NativeOutcome::Return(handle.block_on(fut)))
    }
}

// ---------------------------------------------------------------------------
// Term constructors
// ---------------------------------------------------------------------------

fn atom_ok() -> Term {
    Term::atom(Atom::from_utf8(b"ok").expect("static atom"))
}

fn atom_closed() -> Atom {
    Atom::from_utf8(b"closed").expect("static atom")
}

/// The closed-descriptor error reason (`{error, einval}`); see `extract_file`.
fn atom_einval() -> Atom {
    Atom::from_utf8(b"einval").expect("static atom")
}

fn error_term(reason: Atom) -> Term {
    let atom_error = Atom::from_utf8(b"error").expect("static atom");
    Term::tuple(vec![Term::atom(atom_error), Term::atom(reason)])
}

/// Map a `rustix::io::Errno` to a posix `Atom`.
///
/// Covers the errno values that `fsync(2)` and `fdatasync(2)` can plausibly
/// return. Unknown codes fall through to `eio`.
fn errno_to_atom(e: rustix::io::Errno) -> Atom {
    use rustix::io::Errno;
    let s = match e {
        Errno::BADF => "ebadf",
        Errno::IO => "eio",
        Errno::INVAL => "einval",
        Errno::NOSPC => "enospc",
        Errno::NOSYS => "enosys",
        Errno::ROFS => "erofs",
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

    fn rt() -> &'static tokio::runtime::Runtime {
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"))
    }

    fn unwrap_bif(br: NativeOutcome) -> Term {
        match br {
            NativeOutcome::Return(t) => t,
            NativeOutcome::Except(exc) => panic!("unexpected Except in off-slot test: {exc:?}"),
            NativeOutcome::Trap(_) => panic!("unexpected Trap in off-slot test"),
            NativeOutcome::ApplyFunCall { .. } => panic!("unexpected ApplyFunCall"),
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
