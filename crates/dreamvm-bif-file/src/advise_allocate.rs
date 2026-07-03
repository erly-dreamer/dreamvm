//! `prim_file:advise/4` and `prim_file:allocate/3`.
//!
//! ## OTP contracts
//!
//! - `prim_file:advise(Fd, Offset, Length, Advise) -> ok | {error, Reason}`.
//!   Declares the expected access pattern for a region of an open file via
//!   `posix_fadvise(2)`. OTP reference: `erts/preloaded/src/prim_file.erl:274`
//!   `advise/4` -> `advise_nif/4` -> `efile_advise`
//!   (`erts/emulator/nifs/unix/unix_prim_file.c:570`).
//!
//! - `prim_file:allocate(Fd, Offset, Length) -> ok | {error, Reason}`.
//!   Preallocates disk space for a region of an open file. On Linux OTP uses
//!   `fallocate(fd, 0, Offset, Length)` (mode 0 = plain allocation) and falls
//!   back to `posix_fallocate`. OTP reference: `prim_file.erl:282` `allocate/3`
//!   -> `allocate_nif/3` -> `efile_allocate`
//!   (`erts/emulator/nifs/unix/unix_prim_file.c:600`).
//!
//! ## Error shape (faithful to the OTP NIF)
//!
//! The Erlang wrappers wrap the NIF in `try ... catch error:badarg ->
//! {error, badarg} end`. That `badarg` only fires when `get_fd_data/1` or the
//! NIF's `enif_is_number` argument check raises -- i.e. a malformed fd or a
//! non-numeric `Offset`/`Length`. Inside the NIF:
//!
//! - A **negative** `Offset`/`Length` returns `{error, einval}` (not badarg) --
//!   `prim_file_nif.c:843` / `:867` `posix_error_to_tuple(EINVAL)`.
//! - An **unrecognised** `Advise` atom returns `{error, einval}` (not badarg) --
//!   "The tests check for EINVAL instead of badarg. Sigh." (`prim_file_nif.c:881`).
//! - A **closed** descriptor returns `{error, einval}` (the NIF's CLOSED state
//!   arm), matching the `sync`/`datasync`/`write` shims here.
//!
//! The wrapper's `catch error:badarg -> {error, badarg}` means a non-integer
//! offset/length is the **value** `{error, badarg}`, NOT a raised exception:
//! raising would crash the calling `file_io_server` gen_server before it
//! delivers the reply (the caller would see `{error, terminated}` and a dead
//! handle). So DREAM returns `{error, badarg}` as a value for a non-integer
//! offset/length, `{error, einval}` for the negative / unknown-advise / closed
//! cases, and reserves a raised `badarg` for a malformed fd term only (which
//! never reaches this layer through the io_server). Genuine syscall failures
//! map the errno to its posix atom.
//!
//! ## Async dispatch
//!
//! `posix_fadvise(2)` and `fallocate(2)` can block (the latter writes zero
//! extents, the former may evict cache); OTP marks both NIFs
//! `ERL_NIF_DIRTY_JOB_IO_BOUND`. Both shims use `NativeOutcome::Trap(future)` via
//! `spawn_blocking`, mirroring `sync_datasync.rs`.

use std::fs::File;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::async_bif;
use dreamvm_term::Term;
use erly_symbols::Atom;

use crate::signed_offset_arg;

/// The resolved `Advise` argument -> `rustix` advice value.
///
/// Mirrors the OTP atom set in `advise_nif_impl`
/// (`erts/emulator/nifs/common/prim_file_nif.c:869-882`).
enum Advise {
    /// A recognised advise atom mapped to its `posix_fadvise` advice.
    Known(rustix::fs::Advice),
    /// The atom is not one of the six recognised advise atoms; OTP returns
    /// `{error, einval}` for this (NOT badarg).
    Unknown,
}

/// Map an OTP advise atom to the `rustix::fs::Advice` for `posix_fadvise`.
///
/// OTP source: `prim_file_nif.c:869-882` (atom -> `EFILE_ADVISE_*`) and
/// `unix_prim_file.c:575-582` (`EFILE_ADVISE_*` -> `POSIX_FADV_*`).
fn parse_advise(advise: &Term) -> Advise {
    use dreamvm_term::ReprView;
    use rustix::fs::Advice;
    let ReprView::Atom(a) = advise.view() else {
        return Advise::Unknown;
    };
    match a.atom().as_str() {
        "normal" => Advise::Known(Advice::Normal),
        "random" => Advise::Known(Advice::Random),
        "sequential" => Advise::Known(Advice::Sequential),
        "will_need" => Advise::Known(Advice::WillNeed),
        "dont_need" => Advise::Known(Advice::DontNeed),
        "no_reuse" => Advise::Known(Advice::NoReuse),
        _ => Advise::Unknown,
    }
}

// ---------------------------------------------------------------------------
// prim_file:advise/4
// ---------------------------------------------------------------------------

/// `prim_file:advise(Fd, Offset, Length, Advise) -> ok | {error, Reason}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:274`.
pub(crate) fn advise(
    fd_term: &Term,
    offset_term: &Term,
    length_term: &Term,
    advise_term: &Term,
) -> Result<NativeOutcome, Exception> {
    // Non-integer Offset/Length -> the VALUE {error, badarg} (the NIF's
    // `enif_is_number` check, demoted to `{error, badarg}` by the wrapper's
    // catch). Returning a value, not raising, keeps the io_server alive to
    // deliver the reply.
    let (Some(offset), Some(length)) = (
        signed_offset_arg(offset_term),
        signed_offset_arg(length_term),
    ) else {
        return Ok(NativeOutcome::Return(badarg_value()));
    };

    // Negative Offset/Length -> {error, einval} (value, not exception).
    if offset < 0 || length < 0 {
        return Ok(NativeOutcome::Return(error_term(atom_einval())));
    }

    // Unknown advise atom -> {error, einval} (value, not exception).
    let advice = match parse_advise(advise_term) {
        Advise::Known(a) => a,
        Advise::Unknown => return Ok(NativeOutcome::Return(error_term(atom_einval()))),
    };

    // Closed fd -> {error, einval}; malformed fd term -> badarg.
    let Some(file) = extract_file(fd_term)? else {
        return Ok(NativeOutcome::Return(error_term(atom_einval())));
    };

    let offset = offset as u64;
    let length = length as u64;
    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_fadvise(&file, offset, length, advice))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Blocking `posix_fadvise(2)` via `rustix::fs::fadvise`.
///
/// `rustix` takes `len` as `Option<NonZeroU64>` where `None` means "to the end
/// of the file" -- exactly the POSIX `len == 0` semantics OTP relies on (it
/// passes `length` straight to `posix_fadvise`, and `posix_fadvise(fd, off, 0,
/// advice)` advises from `off` to EOF). So `NonZeroU64::new(length)` is the
/// faithful translation: `0 -> None`, positive `-> Some`.
fn blocking_fadvise(file: &File, offset: u64, length: u64, advice: rustix::fs::Advice) -> Term {
    use std::os::unix::io::AsFd;
    let len = std::num::NonZeroU64::new(length);
    match rustix::fs::fadvise(file.as_fd(), offset, len, advice) {
        Ok(()) => atom_ok(),
        Err(e) => error_term(errno_to_atom(e)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:allocate/3
// ---------------------------------------------------------------------------

/// `prim_file:allocate(Fd, Offset, Length) -> ok | {error, Reason}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:282`.
pub(crate) fn allocate(
    fd_term: &Term,
    offset_term: &Term,
    length_term: &Term,
) -> Result<NativeOutcome, Exception> {
    // Non-integer Offset/Length -> the VALUE {error, badarg} (see advise).
    let (Some(offset), Some(length)) = (
        signed_offset_arg(offset_term),
        signed_offset_arg(length_term),
    ) else {
        return Ok(NativeOutcome::Return(badarg_value()));
    };

    // Negative Offset/Length -> {error, einval} (value, not exception).
    if offset < 0 || length < 0 {
        return Ok(NativeOutcome::Return(error_term(atom_einval())));
    }

    // Closed fd -> {error, einval}; malformed fd term -> badarg.
    let Some(file) = extract_file(fd_term)? else {
        return Ok(NativeOutcome::Return(error_term(atom_einval())));
    };

    let offset = offset as u64;
    let length = length as u64;
    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_fallocate(&file, offset, length))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Blocking `fallocate(fd, 0, Offset, Length)` via `rustix::fs::fallocate`.
///
/// OTP uses `fallocate(u->fd, 0, offset, length)` on Linux
/// (`unix_prim_file.c:611`); the empty `FallocateFlags` set is mode 0 -- plain
/// preallocation, no `KEEP_SIZE` / `PUNCH_HOLE`. This grows the file to
/// `Offset + Length` if needed, exactly as OTP's `file:allocate/3` does.
fn blocking_fallocate(file: &File, offset: u64, length: u64) -> Term {
    use rustix::fs::FallocateFlags;
    use std::os::unix::io::AsFd;
    match rustix::fs::fallocate(file.as_fd(), FallocateFlags::empty(), offset, length) {
        Ok(()) => atom_ok(),
        Err(e) => error_term(errno_to_atom(e)),
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Extract the underlying `File` from a `#file_descriptor{}` term.
///
/// Returns `Ok(None)` when the handle is already closed (caller emits
/// `{error, einval}`). `Err(badarg)` is reserved for a malformed fd term.
/// Mirrors `sync_datasync::extract_file`.
fn extract_file(fd_term: &Term) -> Result<Option<File>, Exception> {
    let handle = crate::handles::extract_handle(fd_term)?;
    let guard = handle
        .file_ref()
        .lock()
        .expect("PrimFileHandle mutex poisoned in advise/allocate");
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
/// `sync_datasync.rs`.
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

/// The closed-descriptor / invalid-arg error reason (`{error, einval}`).
fn atom_einval() -> Atom {
    Atom::from_utf8(b"einval").expect("static atom")
}

fn error_term(reason: Atom) -> Term {
    let atom_error = Atom::from_utf8(b"error").expect("static atom");
    Term::tuple(vec![Term::atom(atom_error), Term::atom(reason)])
}

/// The `{error, badarg}` VALUE returned by `prim_file:advise/4` / `allocate/3`
/// on a non-integer offset/length. OTP's wrappers catch the NIF's badarg and
/// return it as a value (`prim_file.erl:274-289`); raising would crash the
/// calling `file_io_server` before it delivers the reply.
fn badarg_value() -> Term {
    error_term(Atom::from_utf8(b"badarg").expect("static atom"))
}

/// Map a `rustix::io::Errno` to a posix `Atom`.
///
/// Covers the errno values `posix_fadvise(2)` / `fallocate(2)` plausibly
/// return. Unknown codes fall through to `eio`.
fn errno_to_atom(e: rustix::io::Errno) -> Atom {
    use rustix::io::Errno;
    let s = match e {
        Errno::BADF => "ebadf",
        Errno::INVAL => "einval",
        Errno::FBIG => "efbig",
        Errno::IO => "eio",
        Errno::NODEV => "enodev",
        Errno::NOSPC => "enospc",
        Errno::NOSYS => "enosys",
        Errno::OPNOTSUPP => "eopnotsupp",
        Errno::PERM => "eperm",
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
        // [read, write, binary] -- a real open handle, same as sync_datasync tests.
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

    fn int(n: i64) -> Term {
        Term::int(n)
    }

    fn atom(name: &str) -> Term {
        Term::atom(Atom::from_utf8(name.as_bytes()).expect("atom"))
    }

    /// True when the exception's reason term is the `badarg` atom.
    fn is_badarg(err: &Exception) -> bool {
        matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg")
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

    // -- advise/4 -----------------------------------------------------------

    #[test]
    fn advise_sequential_happy_path() {
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        let result = unwrap_bif(
            advise(&fd, &int(0), &int(0), &atom("sequential")).expect("advise should not raise"),
        );
        assert_eq!(term_tag(&result), "ok", "advise(_,0,0,sequential) -> ok");
    }

    #[test]
    fn advise_all_known_atoms_ok() {
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        for a in [
            "normal",
            "random",
            "sequential",
            "will_need",
            "dont_need",
            "no_reuse",
        ] {
            let result = unwrap_bif(
                advise(&fd, &int(0), &int(0), &atom(a)).expect("advise should not raise"),
            );
            assert_eq!(term_tag(&result), "ok", "advise(_,0,0,{a}) -> ok");
        }
    }

    #[test]
    fn advise_unknown_atom_returns_einval() {
        // OTP returns `{error, einval}` (NOT badarg) for an unrecognised advise
        // atom -- `prim_file_nif.c:881` "check for EINVAL instead of badarg".
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        let result = unwrap_bif(
            advise(&fd, &int(0), &int(0), &atom("bogus_advise"))
                .expect("advise should not raise on a bad atom"),
        );
        assert_eq!(
            result,
            error_term(atom_einval()),
            "advise with an unknown advise atom must yield {{error, einval}}"
        );
    }

    #[test]
    fn advise_negative_offset_returns_einval() {
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        let result = unwrap_bif(
            advise(&fd, &int(-1), &int(0), &atom("normal")).expect("advise should not raise"),
        );
        assert_eq!(result, error_term(atom_einval()));
    }

    #[test]
    fn advise_non_integer_offset_is_badarg_value_not_raise() {
        // OTP's prim_file:advise/4 wrapper catches the NIF badarg and returns
        // the VALUE {error, badarg} (`prim_file.erl:274`). It must NOT raise:
        // raising crashes the calling file_io_server before it delivers the
        // reply, so the caller sees {error, terminated} and a dead handle.
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        let result = unwrap_bif(
            advise(&fd, &atom("not_an_int"), &int(0), &atom("normal"))
                .expect("non-integer offset must return a value, not raise"),
        );
        assert_eq!(
            result,
            error_term(Atom::from_utf8(b"badarg").expect("atom")),
            "non-integer offset -> {{error, badarg}} value"
        );
    }

    #[test]
    fn advise_closed_fd_returns_einval() {
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        crate::handles::extract_handle(&fd)
            .expect("extract handle")
            .force_close();
        let result = unwrap_bif(
            advise(&fd, &int(0), &int(0), &atom("normal"))
                .expect("advise should not raise on closed fd"),
        );
        assert_eq!(
            result,
            error_term(atom_einval()),
            "advise on a closed handle must yield {{error, einval}}"
        );
    }

    #[test]
    fn advise_malformed_fd_raises_badarg() {
        let _guard = rt().enter();
        let err = advise(&atom("not_an_fd"), &int(0), &int(0), &atom("normal"))
            .expect_err("malformed fd must raise");
        assert!(is_badarg(&err), "malformed fd term -> badarg");
    }

    // -- allocate/3 ---------------------------------------------------------

    #[test]
    fn allocate_happy_path_or_posix() {
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        let result =
            unwrap_bif(allocate(&fd, &int(0), &int(4096)).expect("allocate should not raise"));
        // `ok` on a tmpfs/ext4 backing the tempfile; a posix `{error, _}` on a
        // filesystem that rejects fallocate (e.g. some network FS). Never undef
        // / panic -- that is the contract we assert.
        match result.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ok", "allocate -> ok"),
            ReprView::Tuple(elems) => {
                assert_eq!(elems.len(), 2);
                assert_eq!(
                    term_tag(&result),
                    "error",
                    "allocate failure must be an {{error, Posix}} tuple"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Atom(_)),
                    "the error reason must be a posix atom"
                );
            }
            _ => panic!("allocate must return ok or {{error, Posix}}, got {result:?}"),
        }
    }

    #[test]
    fn allocate_grows_file() {
        // fallocate(fd, 0, 0, 4096) on a regular file should reserve 4096 bytes;
        // verify the file size grew (this is the observable OTP behaviour of
        // file:allocate/3 -- it extends the file when needed).
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        let result =
            unwrap_bif(allocate(&fd, &int(0), &int(4096)).expect("allocate should not raise"));
        if term_tag(&result) == "ok" {
            let len = std::fs::metadata(tmp.path()).expect("stat").len();
            assert_eq!(len, 4096, "allocate(_,0,4096) should grow the file to 4096");
        }
        // If the platform/FS rejected it, the previous test already covers the
        // error shape; nothing to assert here beyond no-panic.
    }

    #[test]
    fn allocate_negative_offset_returns_einval() {
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        let result =
            unwrap_bif(allocate(&fd, &int(-1), &int(4096)).expect("allocate should not raise"));
        assert_eq!(result, error_term(atom_einval()));
    }

    #[test]
    fn allocate_non_integer_length_is_badarg_value_not_raise() {
        // OTP's prim_file:allocate/3 wrapper catches the NIF badarg and returns
        // the VALUE {error, badarg} (`prim_file.erl:282`). Raising would crash
        // the calling file_io_server before it delivers the reply.
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        let result = unwrap_bif(
            allocate(&fd, &int(0), &atom("not_an_int"))
                .expect("non-integer length must return a value, not raise"),
        );
        assert_eq!(
            result,
            error_term(Atom::from_utf8(b"badarg").expect("atom")),
            "non-integer length -> {{error, badarg}} value"
        );
    }

    #[test]
    fn allocate_closed_fd_returns_einval() {
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        crate::handles::extract_handle(&fd)
            .expect("extract handle")
            .force_close();
        let result = unwrap_bif(
            allocate(&fd, &int(0), &int(4096)).expect("allocate should not raise on closed fd"),
        );
        assert_eq!(
            result,
            error_term(atom_einval()),
            "allocate on a closed handle must yield {{error, einval}}"
        );
    }

    #[test]
    fn allocate_malformed_fd_raises_badarg() {
        let _guard = rt().enter();
        let err =
            allocate(&atom("not_an_fd"), &int(0), &int(4096)).expect_err("malformed fd must raise");
        assert!(is_badarg(&err), "malformed fd term -> badarg");
    }
}
