//! File handle resource for streaming `prim_file:open` / `write` / `close`.
//!
//! ## Design
//!
//! OTP's `prim_file:open/2` returns `#file_descriptor{module=prim_file,
//! data=#{handle=>NifRef, owner=>Pid}}`. The `data` field is a NIF resource
//! (an Erlang reference pointing at a C `efile_data_t`). DREAM has no NIF
//! boundary for file ops; instead, `prim_file:open/2` is a BIF that opens a
//! real `std::fs::File` and wraps it in a `PrimFileHandle` resource.
//!
//! The returned term shape is:
//! ```text
//! {ok, {file_descriptor, prim_file, <Resource>}}
//! ```
//! where `<Resource>` is a `Repr::Resource(PrimFileHandle)`. The 3-element
//! `{file_descriptor, prim_file, Data}` tuple is what OTP's `is_record(X,
//! file_descriptor)` guard checks (tuple of size 3, element 1 =
//! `file_descriptor`).
//!
//! `prim_file:write/2` and `prim_file:close/1` extract the resource from
//! position 3 of the tuple. The internal layout is DREAM-private; the
//! interpreted `file` module only observes `element(2, Fd) =:= prim_file` and
//! element(3) opaquely.
//!
//! ## Modes
//!
//! A subset of OTP's `prim_file:open/2` mode atoms are accepted:
//! - `write`: create/overwrite; start at offset 0.
//! - `append`: create/append; writes go to the end.
//! - `read_write`: create/read-write.
//! - `read`: read-only (equivalent to the existing `read_file` BIFs but via
//!   a handle; required when `file_server_2` routes `{open, ..., [read]}`).
//! - `exclusive`: `O_EXCL`; opening an existing file fails with
//!   `{error, eexist}`. Implies write intent (OTP treats `exclusive` as
//!   "open for writing").
//! - `sync`: `O_SYNC`, so writes reach storage before returning.
//! - `directory`: `O_DIRECTORY`, so the path must be a directory and a regular
//!   file fails with `{error, enotdir}`.
//! - `skip_type_check`: suppresses the post-open `{error, eisdir}` check, so a
//!   directory can be opened for reading.
//! - `binary`: accepted but inert (DREAM always returns binaries on read).
//! - `raw`: accepted but inert (DREAM's BIF layer is always raw).
//! - Every other proper-list element, including non-atoms: ignored by the raw
//!   NIF translator; an improper tail still fails in `build_fd_data/5`.
//!
//! ## Thread safety
//!
//! `PrimFileHandle` is `Send + Sync` (required by `ErasedResource`). The
//! inner `File` is accessed only by one operation at a time. The `Mutex` guard
//! is coarse-grained (whole file). A trapped write holds it on the dirty-I/O
//! worker while the calling process is parked, never on the scheduler thread.

use std::any::Any;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::cancel::CancelToken;
use dreamvm_term::{ErasedResource, ReprView, ResourceRef, Term};
use erly_file::PosixError;
use erly_file_host_core::posix::io_error_to_posix;
use erly_symbols::Atom;

use crate::iolist::flatten_iolist;

// ---------------------------------------------------------------------------
// PrimFileHandle
// ---------------------------------------------------------------------------

/// A DREAM-native file handle wrapping a `std::fs::File`.
///
/// Stored as `Repr::Resource` inside the `data` field of a DREAM
/// `#file_descriptor{module=prim_file}` tuple.
pub(crate) struct PrimFileHandle {
    /// The underlying file; `None` after `close` (idempotent).
    file: Mutex<Option<File>>,
}

impl PrimFileHandle {
    /// Create a `PrimFileHandle` from an open `File`.
    fn new(file: File) -> Arc<Self> {
        Arc::new(Self {
            file: Mutex::new(Some(file)),
        })
    }

    /// Produce a `ResourceRef` from this `Arc<PrimFileHandle>`.
    pub(crate) fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<PrimFileHandle>())
    }

    /// Borrow the inner `Mutex<Option<File>>`.
    ///
    /// Used by `sendfile.rs` to `try_clone()` the `File` for the async
    /// sendfile task without duplicating the extraction/downcast logic.
    pub(crate) fn file_ref(&self) -> &Mutex<Option<File>> {
        &self.file
    }
}

impl ErasedResource for PrimFileHandle {
    fn is_closed(&self) -> bool {
        self.file
            .lock()
            .expect("PrimFileHandle mutex poisoned in is_closed")
            .is_none()
    }

    fn force_close(&self) {
        // Drop the File, which flushes any OS-level buffer and closes the fd.
        let _ = self
            .file
            .lock()
            .expect("PrimFileHandle mutex poisoned in force_close")
            .take();
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// Open
// ---------------------------------------------------------------------------

/// Open a file at `path` with the given mode atoms list, returning the
/// `{ok, #file_descriptor{}} | {error, Posix}` reply term.
///
/// OTP reference: `prim_file:open/2` -> `open_nif/2`.
pub(crate) fn open(path: &Path, modes: &Term) -> Result<Term, Exception> {
    let modes = parse_modes(modes)?;
    Ok(blocking_open(path, modes, None))
}

/// Open a file on the dirty-I/O pool when called from a scheduler slot.
///
/// Filename and mode decoding complete before the process parks. The worker
/// owns only the host `open` and post-open metadata calls.
pub(crate) fn open_trapped(path: PathBuf, modes: &Term) -> Result<NativeOutcome, Exception> {
    let modes = parse_modes(modes)?;
    crate::trap::trap_io_cancellable(move |token| blocking_open(&path, modes, Some(&token)))
}

fn blocking_open(path: &Path, modes: Modes, cancel: Option<&CancelToken>) -> Term {
    let Modes {
        mut write,
        append,
        read,
        exclusive,
        sync,
        skip_type_check,
        directory,
    } = modes;

    // OTP prim_file_nif.c:528-531: 'append' and 'exclusive' are documented as
    // "open for writing", so either one implies write intent.
    if append || exclusive {
        write = true;
    }

    // OTP prim_file_nif.c (unix_prim_file.c:142-172):
    // - read only:    O_RDONLY
    // - write only:   O_WRONLY | O_CREAT | O_TRUNC
    // - read+write:   O_RDWR  | O_CREAT  (no O_TRUNC -- preserves existing content)
    // - append:       O_WRONLY | O_CREAT | O_APPEND (clears O_TRUNC from write)
    // - exclusive:    adds O_EXCL (with O_CREAT this rejects an existing file
    //                 with EEXIST). `OpenOptions::create_new` sets O_EXCL|O_CREAT
    //                 and forbids O_TRUNC, matching the NIF's flag combination.
    let mut opts = OpenOptions::new();
    configure_open_options(&mut opts, read, write, append, exclusive);

    // `sync` and `directory` have no `OpenOptions` equivalent, so they go
    // through as raw `open(2)` flags. OTP sets them in `get_flags` and
    // `efile_open` respectively (`unix_prim_file.c:163-186`). `O_DIRECTORY`
    // makes the kernel reject a non-directory with `ENOTDIR`, and combined
    // with write intent it reports `EINVAL` -- both are OTP's answers too.
    let mut extra_flags = rustix::fs::OFlags::empty();
    if sync {
        extra_flags |= rustix::fs::OFlags::SYNC;
    }
    if directory {
        extra_flags |= rustix::fs::OFlags::DIRECTORY;
    }
    if !extra_flags.is_empty() {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(extra_flags.bits() as i32);
    }

    if cancel.is_some_and(CancelToken::is_cancelled) {
        return error_closed_term();
    }
    let file_result = opts.open(path);

    match file_result {
        Ok(file) => {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return error_closed_term();
            }
            // OTP rejects opening a directory without write intent: on Linux
            // `open(dir, O_RDONLY)` succeeds and returns a dirfd, but
            // subsequent `read` calls return EISDIR.  Erlang's `file:open`
            // must return `{error, eisdir}` in that case, matching the
            // behaviour of OTP's `prim_file_nif.c` / `unix_prim_file.c`
            // which checks `S_ISDIR` on the opened fd and returns EISDIR.
            //
            // The check is conditional on the caller not having asked for a
            // directory: OTP runs it only when neither `skip_type_check` nor
            // `directory` is set (`unix_prim_file.c:205-211`). Either flag
            // means a dirfd is what the caller wanted.
            //
            // Detect the directory case via `metadata` on the std::fs::File
            // (which calls `fstat` -- no TOCTOU race).
            if !skip_type_check
                && !directory
                && !write
                && !append
                && file.metadata().is_ok_and(|m| m.is_dir())
            {
                return error_posix_term(PosixError::Eisdir);
            }
            let handle = PrimFileHandle::new(file);
            let resource = Term::resource(handle.into_resource_ref());
            ok_file_descriptor(resource)
        }
        Err(e) => error_posix_term(io_error_to_posix(&e)),
    }
}

/// Open the host file used by the whole-file write helpers with the same core
/// flag composition as [`open`].
///
/// In particular, `append` clears truncation while `exclusive` composes with
/// it via `O_CREAT | O_EXCL`: `[append, exclusive]` must reject an existing
/// path instead of silently appending to it.
pub(crate) fn open_whole_file_for_write(
    path: &Path,
    append: bool,
    exclusive: bool,
) -> Result<File, PosixError> {
    let mut opts = OpenOptions::new();
    configure_open_options(&mut opts, false, true, append, exclusive);
    opts.open(path).map_err(|error| io_error_to_posix(&error))
}

fn configure_open_options(
    opts: &mut OpenOptions,
    read: bool,
    write: bool,
    append: bool,
    exclusive: bool,
) {
    opts.read(read || (!write && !append))
        .write(write)
        .append(append);
    if exclusive {
        opts.create_new(true);
    } else {
        opts.create(write || append)
            .truncate(write && !append && !read);
    }
}

// ---------------------------------------------------------------------------
// Write
// ---------------------------------------------------------------------------

/// Write `data` to the handle embedded in a `#file_descriptor{}` term.
///
/// OTP reference: `prim_file:write/2` -> `write_nif/2`.
/// The `data` argument is an iolist or binary; OTP converts via
/// `erlang:iolist_to_iovec`; DREAM flattens here using the same byte
/// semantics. OTP's surrounding `try` converts invalid iodata to the value
/// `{error, badarg}`.
pub(crate) fn write(fd_term: &Term, data: &Term) -> Result<Term, Exception> {
    let handle = extract_handle(fd_term)?;
    let Some(bytes) = flatten_iolist(data) else {
        return Ok(error_badarg_term());
    };
    Ok(blocking_write(handle, &bytes, None))
}

/// Write an open handle on the dirty-I/O pool when called from a scheduler
/// slot.
///
/// Descriptor and iodata validation complete before the process parks. The
/// owned resource keeps the handle alive until the worker finishes or observes
/// cancellation between writes.
pub(crate) fn write_trapped(fd_term: &Term, data: &Term) -> Result<NativeOutcome, Exception> {
    let handle = extract_handle_owned(fd_term)?;
    let Some(bytes) = flatten_iolist(data) else {
        return Ok(NativeOutcome::Return(error_badarg_term()));
    };
    crate::trap::trap_io_cancellable(move |token| {
        blocking_write(handle.as_ref(), &bytes, Some(&token))
    })
}

fn blocking_write(handle: &PrimFileHandle, bytes: &[u8], cancel: Option<&CancelToken>) -> Term {
    let mut guard = handle
        .file
        .lock()
        .expect("PrimFileHandle mutex poisoned in write");
    match guard.as_mut() {
        // OTP's prim_file NIF `file_handle_wrapper` returns `{error, einval}`
        // for any operation on a CLOSED descriptor (the `data` map is still
        // present so `get_fd_data/1` succeeds and the owner check passes; the
        // NIF then hits its CLOSED state arm -> `posix_error_to_tuple(EINVAL)`).
        // Reference: `erts/emulator/nifs/common/prim_file_nif.c:339-354`,
        // wrapper passes the tuple through unchanged for `write/2`
        // (`erts/preloaded/src/prim_file.erl:247-262`).
        None => error_posix_term(PosixError::Einval),
        Some(file) => write_all_cancellable(file, bytes, cancel),
    }
}

fn write_all_cancellable(file: &mut File, mut bytes: &[u8], cancel: Option<&CancelToken>) -> Term {
    while !bytes.is_empty() {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return error_closed_term();
        }
        match file.write(bytes) {
            Ok(0) => {
                let error = std::io::Error::from(ErrorKind::WriteZero);
                return error_posix_term(io_error_to_posix(&error));
            }
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return error_posix_term(io_error_to_posix(&error)),
        }
    }
    atom_ok()
}

// ---------------------------------------------------------------------------
// Close
// ---------------------------------------------------------------------------

/// Close the handle embedded in a `#file_descriptor{}` term.
///
/// OTP reference: `prim_file:close/1` -> `close_nif/1`.
/// Idempotent: closing an already-closed handle returns `ok`.
pub(crate) fn close(fd_term: &Term) -> Result<Term, Exception> {
    let handle = extract_handle(fd_term)?;
    // force_close drops the File, flushing and closing the underlying fd.
    handle.force_close();
    Ok(atom_ok())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Extract the `PrimFileHandle` resource from a `#file_descriptor{}` term.
///
/// Accepted shape: `{file_descriptor, prim_file, <Resource>}` (3-element
/// tuple, element 1 = `file_descriptor` atom, element 2 = `prim_file` atom,
/// element 3 = our `Repr::Resource(PrimFileHandle)`).
///
/// Every other shape raises `error:function_clause`, which is what C BEAM
/// does: `prim_file`'s handle operations reach the descriptor through
/// `get_fd_data/1`, whose only clause heads on `#file_descriptor{}`
/// (`erts/preloaded/src/prim_file.erl`), and the surrounding
/// `catch error:badarg` does not swallow a `function_clause`. Probed on OTP
/// 29.0.1: `prim_file:read(foo, 10)`, `position/2`, `truncate/1`, `close/1`,
/// `read_line/1`, `sync/1`, `advise/4`, `allocate/3`, `pread/3`, `pwrite/3`,
/// `write/2` and `sendfile/8` all raise `error:function_clause` on a
/// non-descriptor argument. `{error, badarg}` is the `file` module's own
/// wrapper answer, not `prim_file`'s.
pub(crate) fn extract_handle(term: &Term) -> Result<&PrimFileHandle, Exception> {
    extract_handle_resource(term)?
        .as_erased_any()
        .downcast_ref::<PrimFileHandle>()
        .ok_or_else(Exception::function_clause_no_interner)
}

fn extract_handle_owned(term: &Term) -> Result<Arc<PrimFileHandle>, Exception> {
    Arc::downcast::<PrimFileHandle>(extract_handle_resource(term)?.clone_any_arc())
        .map_err(|_| Exception::function_clause_no_interner())
}

fn extract_handle_resource(term: &Term) -> Result<&ResourceRef, Exception> {
    let ReprView::Tuple(elems) = term.view() else {
        return Err(Exception::function_clause_no_interner());
    };
    if elems.len() != 3 {
        return Err(Exception::function_clause_no_interner());
    }
    let ReprView::Atom(tag) = elems[0].view() else {
        return Err(Exception::function_clause_no_interner());
    };
    if tag.atom().as_str() != "file_descriptor" {
        return Err(Exception::function_clause_no_interner());
    }
    // element 2 must be `prim_file` (DREAM's module name in the fd).
    let ReprView::Atom(module) = elems[1].view() else {
        return Err(Exception::function_clause_no_interner());
    };
    if module.atom().as_str() != "prim_file" {
        return Err(Exception::function_clause_no_interner());
    }
    let ReprView::Resource(res_ref) = elems[2].view() else {
        return Err(Exception::function_clause_no_interner());
    };
    if res_ref.type_name() != std::any::type_name::<PrimFileHandle>() {
        return Err(Exception::function_clause_no_interner());
    }
    Ok(res_ref)
}

/// The open-mode flags DREAM derives from a `prim_file:open/2` mode list.
#[derive(Clone, Copy)]
struct Modes {
    write: bool,
    append: bool,
    read: bool,
    exclusive: bool,
    sync: bool,
    skip_type_check: bool,
    directory: bool,
}

/// Parse the mode list into the [`Modes`] DREAM acts on.
///
/// OTP reference: `efile_translate_modelist`
/// (`erts/emulator/nifs/common/prim_file_nif.c:505-523`). `exclusive` maps to
/// `O_EXCL`, `sync` to `O_SYNC`, and `directory` to `O_DIRECTORY` in
/// `get_flags` / `efile_open`. The translator ignores every unknown
/// proper-list head, regardless of its term type. The Erlang wrapper later
/// traverses the list in `build_fd_data/5`, so an improper tail raises an
/// exact `function_clause` from that helper.
/// (`erts/emulator/nifs/unix/unix_prim_file.c:159-186`); `skip_type_check`
/// suppresses the post-open `EISDIR` check there. Unrecognised atoms are
/// ignored (the NIF's "handled further up the chain" arm covers `raw` /
/// `binary` / `delayed_write` / etc).
fn parse_modes(modes: &Term) -> Result<Modes, Exception> {
    let mut m = Modes {
        write: false,
        append: false,
        read: false,
        exclusive: false,
        sync: false,
        skip_type_check: false,
        directory: false,
    };
    let mut cur = modes;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Atom(a) = cell_h.view() {
                    match a.atom().as_str() {
                        "write" => m.write = true,
                        "append" => m.append = true,
                        "read" => m.read = true,
                        "exclusive" => m.exclusive = true,
                        "sync" => m.sync = true,
                        "skip_type_check" => m.skip_type_check = true,
                        "directory" => m.directory = true,
                        // binary, raw, delayed_write, read_ahead -- inert
                        // at this layer. `compressed` / `compressed_one` are also
                        // inert HERE by design: transparent gzip is a layer ABOVE
                        // the prim_file handle, served by OTP's auto-loaded
                        // `raw_file_io_inflate` / `raw_file_io_deflate` bytecode,
                        // which wraps this raw device in a streaming `zlib` stream
                        // (`dreamvm-bif-erlang::zlib_mod`). See
                        // `dreamvm-cli/tests/dream_file_compressed_diff.rs`.
                        _ => {}
                    }
                }
                // Unknown tuples, integers, binaries, maps, and every other
                // proper-list head are ignored by `efile_translate_modelist`.
                cur = cell_t;
            }
            // The NIF itself accepts the translated prefix, but OTP's
            // `build_fd_data/5` then walks the original modes and has no
            // improper-tail clause. DREAM intercepts the wrapper, so attach
            // that helper as the synthetic top frame explicitly.
            _ => return Err(build_fd_data_function_clause()),
        }
    }
    Ok(m)
}

fn build_fd_data_function_clause() -> Exception {
    Exception::function_clause_no_interner().with_synthetic_top_frame(
        atom_prim_file(),
        Term::atom(Atom::from_utf8(b"build_fd_data").expect("static atom")),
        Term::int(5),
    )
}

// ---------------------------------------------------------------------------
// Term constructors
// ---------------------------------------------------------------------------

fn atom_ok() -> Term {
    static CACHE: OnceLock<Atom> = OnceLock::new();
    Term::atom(
        CACHE
            .get_or_init(|| Atom::from_utf8(b"ok").expect("static atom"))
            .clone(),
    )
}

fn atom_prim_file() -> Term {
    static CACHE: OnceLock<Atom> = OnceLock::new();
    Term::atom(
        CACHE
            .get_or_init(|| Atom::from_utf8(b"prim_file").expect("static atom"))
            .clone(),
    )
}

fn atom_file_descriptor() -> Term {
    static CACHE: OnceLock<Atom> = OnceLock::new();
    Term::atom(
        CACHE
            .get_or_init(|| Atom::from_utf8(b"file_descriptor").expect("static atom"))
            .clone(),
    )
}

fn atom_error() -> Term {
    static CACHE: OnceLock<Atom> = OnceLock::new();
    Term::atom(
        CACHE
            .get_or_init(|| Atom::from_utf8(b"error").expect("static atom"))
            .clone(),
    )
}

/// `{ok, {file_descriptor, prim_file, Resource}}`.
fn ok_file_descriptor(resource: Term) -> Term {
    let fd = Term::tuple(vec![atom_file_descriptor(), atom_prim_file(), resource]);
    Term::tuple(vec![atom_ok(), fd])
}

/// `{error, Posix}`.
fn error_posix_term(p: PosixError) -> Term {
    let posix_atom = Term::atom(Atom::from_utf8(p.to_atom_str().as_bytes()).expect("posix atom"));
    Term::tuple(vec![atom_error(), posix_atom])
}

/// `{error, badarg}` for the invalid-iodata arm caught by `prim_file:write/2`.
fn error_badarg_term() -> Term {
    Term::tuple(vec![
        atom_error(),
        Term::atom(Atom::from_utf8(b"badarg").expect("static atom")),
    ])
}

fn error_closed_term() -> Term {
    Term::tuple(vec![
        atom_error(),
        Term::atom(Atom::from_utf8(b"closed").expect("static atom")),
    ])
}

#[cfg(test)]
mod mode_tests {
    use super::*;

    #[test]
    fn unknown_proper_mode_elements_are_ignored_but_improper_tail_is_a_clause_error() {
        let unknown = Term::cons(
            Term::int(42),
            Term::cons(Term::binary(vec![1, 2]), Term::nil()),
        );
        assert!(parse_modes(&unknown).is_ok());

        let improper = Term::cons(Term::int(42), Term::int(7));
        let error = match parse_modes(&improper) {
            Ok(_) => panic!("improper mode list must fail"),
            Err(error) => error,
        };
        assert_eq!(
            error.synthetic_top_frame.as_deref(),
            Some(&(
                atom_prim_file(),
                Term::atom(Atom::from_utf8(b"build_fd_data").unwrap()),
                Term::int(5)
            ))
        );
    }
}
