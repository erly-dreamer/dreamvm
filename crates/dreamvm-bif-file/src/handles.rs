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
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LockResult, Mutex, MutexGuard, OnceLock, PoisonError};

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::cancel::CancelToken;
use dreamvm_resources::{NifResource, OnOwnerDown, Resource, ResourceOwner};
use dreamvm_term::{ErasedResource, Pid, ReprView, ResourceRef, Term};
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
    state: Arc<PrimFileState>,
    /// Whether OTP's `build_fd_data/5` installs the sequential-read buffer.
    ///
    /// `prim_file:read/2` and `read_line/1` reject a descriptor without that
    /// buffer before inspecting any later argument or entering the NIF.
    /// Positioned reads deliberately do not consult this capability because
    /// OTP sends them directly through `get_fd_data/1` and lets the syscall
    /// report an incompatible host access mode.
    sequential_readable: bool,
    /// VM-provenance-bearing pid of the process which opened the descriptor.
    /// `None` exists only for detached native tests without a BEAM slot.
    controller: Option<Pid>,
    /// Keeps the weak owner-down registration live as long as the descriptor.
    _owner_hook: Option<Resource<PrimFileOwnerHook>>,
}

impl PrimFileHandle {
    /// Create a handle and bind it to the opening BEAM process, when present.
    fn new(
        file: File,
        sequential_readable: bool,
        owner: Option<ResourceOwner>,
    ) -> Option<Arc<Self>> {
        let state = Arc::new(PrimFileState::new(file));
        let controller = owner.as_ref().map(ResourceOwner::pid);
        let owner_hook = if let Some(owner) = owner {
            let hook = Resource::new_unregistered(PrimFileOwnerHook {
                state: Arc::clone(&state),
            });
            hook.track_owner(&owner).ok()?;
            Some(hook)
        } else {
            None
        };
        Some(Arc::new(Self {
            state,
            sequential_readable,
            controller,
            _owner_hook: owner_hook,
        }))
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
    pub(crate) fn file_ref(&self) -> &PendingCloseMutex {
        &self.state.file
    }

    /// Report whether sequential reads are admitted by OTP's descriptor map.
    pub(crate) fn sequential_readable(&self) -> bool {
        self.sequential_readable
    }

    fn require_controller(&self) -> Result<(), Exception> {
        let Some(controller) = &self.controller else {
            return Ok(());
        };
        let current = ResourceOwner::current().map_err(|_| not_on_controlling_process())?;
        if current.pid().exact_local_identity_key() == controller.exact_local_identity_key() {
            Ok(())
        } else {
            Err(not_on_controlling_process())
        }
    }

    fn force_close(&self) -> bool {
        self.state.force_close()
    }
}

impl ErasedResource for PrimFileHandle {
    fn is_closed(&self) -> bool {
        self.state
            .file
            .lock()
            .expect("PrimFileHandle mutex poisoned in is_closed")
            .is_none()
    }

    fn force_close(&self) {
        // Drop the File, which flushes any OS-level buffer and closes the fd.
        self.state.force_close();
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// File state shared with the owner-down hook and any in-flight operation.
struct PrimFileState {
    file: PendingCloseMutex,
}

impl PrimFileState {
    fn new(file: File) -> Self {
        Self {
            file: PendingCloseMutex::new(file),
        }
    }

    fn force_close(&self) -> bool {
        self.file
            .lock()
            .expect("PrimFileHandle mutex poisoned in force_close")
            .take()
            .is_some()
    }

    /// Mark the handle closed without waiting behind a dirty-I/O worker.
    fn close_on_owner_down(&self) {
        self.file.close_pending.store(true, Ordering::Release);
        if let Ok(mut file) = self.file.inner.try_lock() {
            file.take();
        }
    }
}

/// Mutex whose guard completes a pending owner-down close after dirty work.
pub(crate) struct PendingCloseMutex {
    inner: Mutex<Option<File>>,
    close_pending: AtomicBool,
}

impl PendingCloseMutex {
    fn new(file: File) -> Self {
        Self {
            inner: Mutex::new(Some(file)),
            close_pending: AtomicBool::new(false),
        }
    }

    pub(crate) fn lock(&self) -> LockResult<PendingCloseGuard<'_>> {
        match self.inner.lock() {
            Ok(guard) => Ok(PendingCloseGuard {
                owner: self,
                guard: Some(guard),
            }),
            Err(poisoned) => Err(PoisonError::new(PendingCloseGuard {
                owner: self,
                guard: Some(poisoned.into_inner()),
            })),
        }
    }
}

pub(crate) struct PendingCloseGuard<'a> {
    owner: &'a PendingCloseMutex,
    guard: Option<MutexGuard<'a, Option<File>>>,
}

impl Deref for PendingCloseGuard<'_> {
    type Target = Option<File>;

    fn deref(&self) -> &Self::Target {
        self.guard.as_deref().expect("file guard remains live")
    }
}

impl DerefMut for PendingCloseGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.guard.as_deref_mut().expect("file guard remains live")
    }
}

impl Drop for PendingCloseGuard<'_> {
    fn drop(&mut self) {
        if self.owner.close_pending.load(Ordering::Acquire)
            && let Some(guard) = self.guard.as_mut()
        {
            guard.take();
        }
        // Unlock before the second check. This closes the race where owner-down
        // set the pending bit after the first check but could not try_lock.
        drop(self.guard.take());
        if self.owner.close_pending.load(Ordering::Acquire)
            && let Ok(mut file) = self.owner.inner.try_lock()
        {
            file.take();
        }
    }
}

struct PrimFileOwnerHook {
    state: Arc<PrimFileState>,
}

impl NifResource for PrimFileOwnerHook {
    const RESOURCE_NAME: &'static str = "prim_file_owner";

    fn live_count() -> &'static AtomicUsize {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        &COUNT
    }
}

impl OnOwnerDown for PrimFileOwnerHook {
    fn on_owner_down(&self, _owner: &Pid) {
        self.state.close_on_owner_down();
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
    let owner = ResourceOwner::current().ok();
    Ok(open_result_term(blocking_open(path, modes, owner, None)))
}

/// Open a file on the dirty-I/O pool when called from a scheduler slot.
///
/// Filename and mode decoding complete before the process parks. The worker
/// owns only the host `open` and post-open metadata calls.
pub(crate) fn open_trapped(path: PathBuf, modes: &Term) -> Result<NativeOutcome, Exception> {
    let modes = parse_modes(modes)?;
    let owner = ResourceOwner::current().ok();
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_open(&path, modes, owner, Some(&token)),
            open_result_term,
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_open(&path, modes, owner, Some(&token)),
            selected_open_result,
        )
    }
}

enum OpenResult {
    Open(ResourceRef),
    Posix(PosixError),
    Closed,
}

fn blocking_open(
    path: &Path,
    modes: Modes,
    owner: Option<ResourceOwner>,
    cancel: Option<&CancelToken>,
) -> OpenResult {
    // This is the mode selected by `prim_file:build_fd_data/5`, before the
    // native translator makes `append` and `exclusive` imply host write
    // access. A lone `write` selects the map without `r_buffer`; `read` or
    // the default mode installs it. Preserve that wrapper capability rather
    // than trying to reconstruct it later from host descriptor flags.
    let sequential_readable = modes.sequential_readable();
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
        return OpenResult::Closed;
    }
    let file_result = opts.open(path);

    match file_result {
        Ok(file) => {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return OpenResult::Closed;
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
                return OpenResult::Posix(PosixError::Eisdir);
            }
            let Some(handle) = PrimFileHandle::new(file, sequential_readable, owner) else {
                return OpenResult::Posix(PosixError::Einval);
            };
            OpenResult::Open(handle.into_resource_ref())
        }
        Err(error) => OpenResult::Posix(io_error_to_posix(&error)),
    }
}

fn open_result_term(result: OpenResult) -> Term {
    match result {
        OpenResult::Open(resource) => ok_file_descriptor(Term::resource(resource)),
        OpenResult::Posix(posix) => error_posix_term(posix),
        OpenResult::Closed => error_closed_term(),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_open_result(result: OpenResult) -> crate::trap::FileReply {
    match result {
        OpenResult::Open(resource) => {
            let descriptor = crate::trap::FileReply::tuple([
                crate::trap::FileReply::atom("file_descriptor"),
                crate::trap::FileReply::atom("prim_file"),
                crate::trap::FileReply::resource(resource),
            ]);
            crate::trap::FileReply::ok_value(descriptor)
        }
        OpenResult::Posix(posix) => crate::reply::selected_error_posix(posix),
        OpenResult::Closed => crate::reply::selected_error_named_reason("closed"),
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
    Ok(write_result_term(blocking_write(handle, &bytes, None)))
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_write(handle.as_ref(), &bytes, Some(&token)),
            write_result_term,
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_write(handle.as_ref(), &bytes, Some(&token)),
            selected_write_result,
        )
    }
}

enum WriteResult {
    Ok,
    Posix(PosixError),
    Closed,
}

fn blocking_write(
    handle: &PrimFileHandle,
    bytes: &[u8],
    cancel: Option<&CancelToken>,
) -> WriteResult {
    let mut guard = handle
        .file_ref()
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
        None => WriteResult::Posix(PosixError::Einval),
        Some(file) => write_all_cancellable(file, bytes, cancel),
    }
}

fn write_all_cancellable(
    file: &mut File,
    mut bytes: &[u8],
    cancel: Option<&CancelToken>,
) -> WriteResult {
    while !bytes.is_empty() {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return WriteResult::Closed;
        }
        match file.write(bytes) {
            Ok(0) => {
                let error = std::io::Error::from(ErrorKind::WriteZero);
                return WriteResult::Posix(io_error_to_posix(&error));
            }
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return WriteResult::Posix(io_error_to_posix(&error)),
        }
    }
    WriteResult::Ok
}

fn write_result_term(result: WriteResult) -> Term {
    match result {
        WriteResult::Ok => atom_ok(),
        WriteResult::Posix(posix) => error_posix_term(posix),
        WriteResult::Closed => error_closed_term(),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_write_result(result: WriteResult) -> crate::trap::FileReply {
    match result {
        WriteResult::Ok => crate::trap::FileReply::ok(),
        WriteResult::Posix(posix) => crate::reply::selected_error_posix(posix),
        WriteResult::Closed => crate::reply::selected_error_named_reason("closed"),
    }
}

// ---------------------------------------------------------------------------
// Close
// ---------------------------------------------------------------------------

/// Close the handle embedded in a `#file_descriptor{}` term.
///
/// OTP reference: `prim_file:close/1` -> `close_nif/1`.
/// Closing an already-closed handle returns `{error, einval}`.
pub(crate) fn close(fd_term: &Term) -> Result<Term, Exception> {
    let handle = extract_handle(fd_term)?;
    // force_close drops the File, flushing and closing the underlying fd.
    Ok(if handle.force_close() {
        atom_ok()
    } else {
        error_posix_term(PosixError::Einval)
    })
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
/// 29.0.5: `prim_file:read(foo, 10)`, `position/2`, `truncate/1`, `close/1`,
/// `read_line/1`, `sync/1`, `advise/4`, `allocate/3`, `pread/3`, `pwrite/3`,
/// `write/2` and `sendfile/8` all raise `error:function_clause` on a
/// non-descriptor argument. `{error, badarg}` is the `file` module's own
/// wrapper answer, not `prim_file`'s.
pub(crate) fn extract_handle(term: &Term) -> Result<&PrimFileHandle, Exception> {
    let handle = extract_handle_resource(term)?
        .as_erased_any()
        .downcast_ref::<PrimFileHandle>()
        .ok_or_else(Exception::function_clause_no_interner)?;
    handle.require_controller()?;
    Ok(handle)
}

pub(crate) fn extract_handle_owned(term: &Term) -> Result<Arc<PrimFileHandle>, Exception> {
    let handle = Arc::downcast::<PrimFileHandle>(extract_handle_resource(term)?.clone_any_arc())
        .map_err(|_| Exception::function_clause_no_interner())?;
    handle.require_controller()?;
    Ok(handle)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedHandleFailure {
    FunctionClause,
    NotController,
}

/// Recover one selected raw-file owner from its projected resource identity.
///
/// The caller has already checked the enclosing `#file_descriptor{}` tuple.
/// Controller identity is compared with the pid captured when the yielding
/// continuation was admitted, rather than consulting thread-local scheduler
/// state after a later resume.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_handle_from_resource(
    reference: &ResourceRef,
    owner: Option<&Pid>,
) -> Result<Arc<PrimFileHandle>, SelectedHandleFailure> {
    if reference.type_name() != std::any::type_name::<PrimFileHandle>() {
        return Err(SelectedHandleFailure::FunctionClause);
    }
    let handle = Arc::downcast::<PrimFileHandle>(reference.clone_any_arc())
        .map_err(|_| SelectedHandleFailure::FunctionClause)?;
    match (handle.controller.as_ref(), owner) {
        (None, _) => Ok(handle),
        (Some(expected), Some(actual))
            if expected.exact_local_identity_key() == actual.exact_local_identity_key() =>
        {
            Ok(handle)
        }
        (Some(_), _) => Err(SelectedHandleFailure::NotController),
    }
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
    // OTP's `get_fd_data/1` matches the record tag and extracts `data`; it
    // deliberately does not constrain the record's module field. The opaque
    // resource type below remains the actual authority check.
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

impl Modes {
    /// Match `prim_file:build_fd_data/5`'s read-buffer mode selection.
    fn sequential_readable(self) -> bool {
        self.read || !self.write
    }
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

fn not_on_controlling_process() -> Exception {
    static CACHE: OnceLock<Atom> = OnceLock::new();
    Exception::error(Term::atom(
        CACHE
            .get_or_init(|| Atom::from_utf8(b"not_on_controlling_process").expect("static atom"))
            .clone(),
    ))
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
    use dreamvm_resources::{ResourceOwnerRegistry, resource_registry};
    use dreamvm_term::VmIdentityDomain;
    use tempfile::NamedTempFile;

    fn mode_list(names: &[&str]) -> Term {
        names.iter().rev().fold(Term::nil(), |tail, name| {
            Term::cons(
                Term::atom(Atom::from_utf8(name.as_bytes()).expect("mode atom")),
                tail,
            )
        })
    }

    fn open_fd(path: &Path) -> Term {
        let modes = mode_list(&["read", "write"]);
        let reply = open(path, &modes).expect("open must return a value");
        let ReprView::Tuple(reply) = reply.view() else {
            panic!("expected open tuple")
        };
        reply[1].clone()
    }

    #[test]
    fn sequential_read_capability_matches_build_fd_data_modes() {
        for (names, expected) in [
            (&[][..], true),
            (&["read"][..], true),
            (&["write"][..], false),
            (&["write", "read"][..], true),
            (&["append"][..], true),
            (&["exclusive"][..], true),
            (&["append", "write"][..], false),
        ] {
            let modes = parse_modes(&mode_list(names)).expect("proper mode list");
            assert_eq!(
                modes.sequential_readable(),
                expected,
                "unexpected sequential-read capability for {names:?}"
            );
        }
    }

    fn assert_not_controller(error: Exception) {
        assert!(matches!(error.class, dreamvm_error::Class::Error));
        assert!(
            matches!(error.value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "not_on_controlling_process")
        );
    }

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

    #[test]
    fn controller_identity_survives_slots_and_rejects_siblings_and_other_vms() {
        let domain = VmIdentityDomain::new();
        let owner = domain.mint_pid(10, 0).unwrap();
        let sibling = domain.mint_pid(11, 0).unwrap();
        let registry = Arc::new(ResourceOwnerRegistry::new(domain));
        resource_registry::set_current_registry(Arc::clone(&registry));
        resource_registry::set_current_process(owner.clone());

        let temp = NamedTempFile::new().unwrap();
        let fd = open_fd(temp.path());
        assert!(extract_handle(&fd).is_ok(), "the opener remains controller");

        resource_registry::clear_current_process();
        resource_registry::set_current_process(owner.clone());
        assert!(
            extract_handle(&fd).is_ok(),
            "a later scheduler slot with the same pid remains controller"
        );
        resource_registry::set_current_process(sibling);
        assert_not_controller(match extract_handle(&fd) {
            Ok(_) => panic!("sibling must not control the descriptor"),
            Err(error) => error,
        });

        let other_domain = VmIdentityDomain::new();
        let colliding_pid = other_domain.mint_pid(10, 0).unwrap();
        let other_registry = Arc::new(ResourceOwnerRegistry::new(other_domain));
        resource_registry::set_current_registry(other_registry);
        resource_registry::set_current_process(colliding_pid);
        assert_not_controller(match extract_handle(&fd) {
            Ok(_) => panic!("same pid coordinates from another VM must not match"),
            Err(error) => error,
        });

        resource_registry::clear_current_process();
        resource_registry::clear_current_registry();
    }

    #[test]
    fn owner_exit_closes_after_an_in_flight_file_guard_releases() {
        let domain = VmIdentityDomain::new();
        let owner = domain.mint_pid(20, 0).unwrap();
        let registry = Arc::new(ResourceOwnerRegistry::new(domain));
        resource_registry::set_current_registry(Arc::clone(&registry));
        resource_registry::set_current_process(owner.clone());

        let temp = NamedTempFile::new().unwrap();
        let fd = open_fd(temp.path());
        let handle = extract_handle(&fd).unwrap();
        let guard = handle.file_ref().lock().unwrap();
        assert!(guard.is_some());

        assert_eq!(registry.fire_owner_down(&owner), 1);
        assert!(guard.is_some(), "an in-flight operation retains its file");
        drop(guard);
        assert!(
            handle.is_closed(),
            "pending owner-down close completes on release"
        );

        resource_registry::clear_current_process();
        resource_registry::clear_current_registry();
    }
}
