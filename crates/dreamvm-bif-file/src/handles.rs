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
//! where `<Resource>` is the canonical resource handle. The 3-element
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
//! - `read_ahead` and `{read_ahead, Size}`: retain sequential bytes in the
//!   descriptor's existing read state.
//! - Every other proper-list element, including non-atoms: ignored by the raw
//!   NIF translator; an improper tail still fails in `build_fd_data/5`.
//!
//! ## Thread safety
//!
//! `PrimFileHandle` is `Send + Sync` (required by `ErasedResource`). The
//! inner `File` is accessed only by one operation at a time. The `Mutex` guard
//! is coarse-grained (whole file). A trapped write holds it on the dirty-I/O
//! worker while the calling process is parked, never on the scheduler thread.

use erly_file::PosixError;
use erly_file_host_core::posix::io_error_to_posix;
use std::any::Any;
use std::fs::{File, OpenOptions};
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LockResult, Mutex, MutexGuard, PoisonError};

use dreamvm_resources::{NifResource, OnOwnerDown, Resource, ResourceOwner};
use dreamvm_term::{ErasedResource, Pid, RegionSetNumber, ResourceRef};

// ---------------------------------------------------------------------------
// PrimFileHandle
// ---------------------------------------------------------------------------

/// A DREAM-native file handle wrapping a `std::fs::File`.
///
/// Stored as a resident resource inside the `data` field of a DREAM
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
    read_state: Mutex<SelectedReadState>,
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
        read_ahead: Option<RegionSetNumber>,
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
            read_state: Mutex::new(SelectedReadState {
                ahead: read_ahead,
                buffer: dreamvm_resources::prim_buffer::PrimBufferResource::new(),
            }),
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

    /// OTP positioned writes wipe cached reads without rewinding the file.
    /// Call only while holding the descriptor lock, preserving lock order.
    pub(crate) fn wipe_positioned_read_buffer(&self) -> Result<(), PosixError> {
        self.read_state
            .lock()
            .expect("PrimFileHandle read buffer mutex poisoned")
            .buffer
            .clear()
            .map_err(|_| PosixError::Enomem)
    }

    pub(crate) fn read_buffer_resource(&self) -> ResourceRef {
        Arc::clone(
            &self
                .read_state
                .lock()
                .expect("file read state lock poisoned")
                .buffer,
        )
        .into_resource_ref()
    }

    /// Report whether sequential reads are admitted by OTP's descriptor map.
    pub(crate) fn sequential_readable(&self) -> bool {
        self.sequential_readable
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedHandleFailure {
    FunctionClause,
    NotController,
}

/// Why an admitted socket sendfile start cannot duplicate its actual source.
#[derive(Debug)]
pub enum SelectedSendfileSourceFailure {
    /// The resource is not a raw file owned by this provider.
    InvalidResource,
    /// The caller differs from the file's controlling process.
    NotController,
    /// The descriptor is closed or the host refuses duplication.
    Host(std::io::Error),
}

/// Duplicate the actual file resource after the socket writer is admitted.
///
/// This operation creates no retained adapter. Its caller owns the returned
/// descriptor and must publish it into the selected socket operation or retire
/// it on rejection. The file mutex preserves the existing close and owner-down
/// ordering, including completion of a pending close when this guard drops.
///
/// # Errors
///
/// Returns a typed resource/controller refusal, or the host duplication error.
/// A closed source returns `EINVAL`, matching OTP's `prim_file` dyncall.
///
/// # Panics
///
/// Panics if the retained source file mutex is poisoned.
pub fn duplicate_selected_sendfile_resource(
    reference: &ResourceRef,
    caller: &Pid,
) -> Result<std::os::fd::OwnedFd, SelectedSendfileSourceFailure> {
    let handle =
        selected_handle_from_resource(reference, Some(caller)).map_err(
            |failure| match failure {
                SelectedHandleFailure::FunctionClause => {
                    SelectedSendfileSourceFailure::InvalidResource
                }
                SelectedHandleFailure::NotController => {
                    SelectedSendfileSourceFailure::NotController
                }
            },
        )?;
    let file = handle
        .file_ref()
        .lock()
        .expect("sendfile source mutex poisoned");
    let Some(file) = file.as_ref() else {
        return Err(SelectedSendfileSourceFailure::Host(std::io::Error::from(
            rustix::io::Errno::INVAL,
        )));
    };
    file.try_clone()
        .map(std::os::fd::OwnedFd::from)
        .map_err(SelectedSendfileSourceFailure::Host)
}

/// Recover one selected raw-file owner from its projected resource identity.
///
/// The caller has already checked the enclosing `#file_descriptor{}` tuple.
/// Controller identity is compared with the pid captured when the yielding
/// continuation was admitted, rather than consulting thread-local scheduler
/// state after a later resume.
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

/// Flags translated from the rooted open-mode list.
pub(crate) struct SelectedOpenModes {
    pub(crate) read_ahead: Option<RegionSetNumber>,
    pub(crate) read: bool,
    pub(crate) write: bool,
    pub(crate) append: bool,
    pub(crate) exclusive: bool,
    pub(crate) sync: bool,
    pub(crate) directory: bool,
    pub(crate) skip_type_check: bool,
}

impl Default for SelectedOpenModes {
    fn default() -> Self {
        Self {
            read_ahead: Some(RegionSetNumber::Small(0)),
            read: false,
            write: false,
            append: false,
            exclusive: false,
            sync: false,
            directory: false,
            skip_type_check: false,
        }
    }
}

struct SelectedReadState {
    ahead: Option<RegionSetNumber>,
    buffer: Arc<dreamvm_resources::prim_buffer::PrimBufferResource>,
}

/// Open on the dirty worker with the exact captured controlling process.
pub(crate) fn selected_open(
    path: &Path,
    modes: SelectedOpenModes,
    proper_modes: bool,
    owner: ResourceOwner,
    cancel: &dreamvm_resources::CancelToken,
) -> crate::trap::FileTrapTerminal {
    use crate::trap::{FileReply, FileTrapTerminal};
    let sequential_readable = modes.read || !modes.write;
    let write = modes.write || modes.append || modes.exclusive;
    let read = modes.read || !write;
    let mut options = OpenOptions::new();
    options.read(read).write(write).append(modes.append);
    if modes.exclusive {
        options.create_new(true);
    } else {
        options
            .create(write)
            .truncate(write && !read && !modes.append);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut flags = rustix::fs::OFlags::empty();
        if modes.sync {
            flags |= rustix::fs::OFlags::SYNC;
        }
        if modes.directory {
            flags |= rustix::fs::OFlags::DIRECTORY;
        }
        options.custom_flags(flags.bits() as i32);
    }
    #[cfg(not(unix))]
    if modes.sync || modes.directory {
        return FileTrapTerminal::Return(FileReply::error_named("enotsup"));
    }
    let closed = || FileTrapTerminal::Return(FileReply::error_named("closed"));
    if cancel.is_cancelled() {
        return closed();
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) => {
            return FileTrapTerminal::Return(crate::reply::selected_error_posix(
                io_error_to_posix(&error),
            ));
        }
    };
    if cancel.is_cancelled() {
        return closed();
    }
    if !modes.skip_type_check
        && !modes.directory
        && !write
        && file.metadata().is_ok_and(|metadata| metadata.is_dir())
    {
        return FileTrapTerminal::Return(crate::reply::selected_error_posix(PosixError::Eisdir));
    }
    // The wrapper traverses the original list only after native open succeeds.
    if !proper_modes {
        return FileTrapTerminal::RaiseBuildFdDataFunctionClause;
    }
    let Some(handle) =
        PrimFileHandle::new(file, sequential_readable, modes.read_ahead, Some(owner))
    else {
        return FileTrapTerminal::Return(crate::reply::selected_error_posix(PosixError::Einval));
    };
    if cancel.is_cancelled() {
        return closed();
    }
    FileTrapTerminal::Return(FileReply::ok_value(FileReply::tuple([
        FileReply::atom("file_descriptor"),
        FileReply::atom("prim_file"),
        FileReply::resource(handle.into_resource_ref()),
    ])))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectedSeekMark {
    Bof,
    Cur,
    Eof,
    Invalid,
}

pub(crate) enum SelectedHandleRequest {
    Position(
        Arc<PrimFileHandle>,
        SelectedSeekMark,
        Option<RegionSetNumber>,
    ),
    Truncate(Arc<PrimFileHandle>),
    Sync(Arc<PrimFileHandle>, bool),
    Allocate(
        Arc<PrimFileHandle>,
        Option<RegionSetNumber>,
        Option<RegionSetNumber>,
    ),
    Advise(
        Arc<PrimFileHandle>,
        Option<RegionSetNumber>,
        Option<RegionSetNumber>,
        Option<erly_symbols::Atom>,
    ),
    Close(Arc<PrimFileHandle>),
    Write(Arc<PrimFileHandle>, Option<Vec<u8>>),
    Read(Arc<PrimFileHandle>, Option<RegionSetNumber>),
    ReadLine(Arc<PrimFileHandle>),
    ReadHandleInfo(Arc<PrimFileHandle>, erly_file::FileTimeFormat, bool),
    GetHandle(Arc<PrimFileHandle>),
}

/// Serialize native descriptor effects with close and the owner-down hook.
pub(crate) fn selected_handle_io(
    request: SelectedHandleRequest,
    token: dreamvm_resources::CancelToken,
) -> crate::trap::FileTrapTerminal {
    use crate::trap::{FileReply, FileTrapTerminal};
    use std::io::{ErrorKind, Write};
    if token.is_cancelled() {
        return FileTrapTerminal::Return(FileReply::error_named("closed"));
    }
    let reply = match request {
        SelectedHandleRequest::GetHandle(handle) => {
            let guard = handle
                .file_ref()
                .lock()
                .expect("native handle lock poisoned");
            if token.is_cancelled() {
                return FileTrapTerminal::Return(FileReply::error_named("closed"));
            }
            let Some(file) = guard.as_ref() else {
                return FileTrapTerminal::Return(FileReply::error_named("einval"));
            };
            #[cfg(unix)]
            {
                use std::os::fd::AsRawFd;
                FileReply::binary(file.as_raw_fd().to_ne_bytes().to_vec())
            }
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawHandle;
                FileReply::binary((file.as_raw_handle() as usize).to_ne_bytes().to_vec())
            }
            #[cfg(not(any(unix, windows)))]
            {
                let _ = file;
                FileReply::error_named("enotsup")
            }
        }
        SelectedHandleRequest::ReadHandleInfo(handle, time, badarg_on_success) => {
            let guard = handle
                .file_ref()
                .lock()
                .expect("handle metadata lock poisoned");
            if token.is_cancelled() {
                return FileTrapTerminal::Return(FileReply::error_named("closed"));
            }
            let Some(file) = guard.as_ref() else {
                return FileTrapTerminal::Return(FileReply::error_named("einval"));
            };
            match erly_file_host_core::fs_ops::read_handle_info(file, time) {
                Ok(_) if badarg_on_success => FileReply::error_named("badarg"),
                Ok(info) => crate::reply::selected_ok_file_info(info),
                Err(error) => crate::reply::selected_error_posix(error),
            }
        }
        SelectedHandleRequest::Position(handle, mark, offset) => {
            return selected_seek(&handle, mark, offset, &token);
        }
        SelectedHandleRequest::Truncate(handle) => {
            use std::io::{Seek, SeekFrom};
            let mut guard = handle
                .file_ref()
                .lock()
                .expect("file truncate lock poisoned");
            let Some(file) = guard.as_mut() else {
                return FileTrapTerminal::Return(FileReply::error_named("einval"));
            };
            let state = handle
                .read_state
                .lock()
                .expect("file read state lock poisoned");
            if token.is_cancelled() {
                return FileTrapTerminal::Return(FileReply::error_named("closed"));
            }
            let mut buffer = match state.buffer.contiguous() {
                Ok(buffer) => buffer,
                Err(_) => return FileTrapTerminal::Return(FileReply::error_named("enomem")),
            };
            if !buffer.is_empty() {
                let offset = buffer.len() as i64;
                buffer.clear();
                let _ = file.seek(SeekFrom::Current(-offset));
            }
            return FileTrapTerminal::Return(
                match file
                    .stream_position()
                    .and_then(|offset| file.set_len(offset))
                {
                    Ok(()) => FileReply::ok(),
                    Err(error) => crate::reply::selected_error_posix(io_error_to_posix(&error)),
                },
            );
        }
        SelectedHandleRequest::Sync(handle, data_only) => {
            let guard = handle.file_ref().lock().expect("file sync lock poisoned");
            if token.is_cancelled() {
                return FileTrapTerminal::Return(FileReply::error_named("closed"));
            }
            let Some(file) = guard.as_ref() else {
                return FileTrapTerminal::Return(FileReply::error_named("einval"));
            };
            return FileTrapTerminal::Return(
                match if data_only {
                    file.sync_data()
                } else {
                    file.sync_all()
                } {
                    Ok(()) => FileReply::ok(),
                    Err(error) => crate::reply::selected_error_posix(io_error_to_posix(&error)),
                },
            );
        }
        SelectedHandleRequest::Allocate(handle, offset, length) => {
            return selected_range_io(&handle, offset, length, None, &token);
        }
        SelectedHandleRequest::Advise(handle, offset, length, advice) => {
            return selected_range_io(&handle, offset, length, Some(advice), &token);
        }
        SelectedHandleRequest::Read(handle, size) => {
            return selected_read(&handle, Some(size), &token);
        }
        SelectedHandleRequest::ReadLine(handle) => return selected_read(&handle, None, &token),
        SelectedHandleRequest::Close(handle) => {
            if token.is_cancelled() {
                FileReply::error_named("closed")
            } else if handle.force_close() {
                FileReply::ok()
            } else {
                crate::reply::selected_error_posix(PosixError::Einval)
            }
        }
        SelectedHandleRequest::Write(handle, bytes) => {
            let mut guard = handle.file_ref().lock().expect("file write lock poisoned");
            let state = handle
                .read_state
                .lock()
                .expect("file read state lock poisoned");
            if token.is_cancelled() {
                return FileTrapTerminal::Return(FileReply::error_named("closed"));
            }
            let mut buffer = match state.buffer.contiguous() {
                Ok(buffer) => buffer,
                Err(_) => return FileTrapTerminal::Return(FileReply::error_named("enomem")),
            };
            if !buffer.is_empty() {
                use std::io::{Seek, SeekFrom};
                let offset = i64::try_from(buffer.len()).expect("read buffer fits host offset");
                buffer.clear();
                // prim_file:reset_write_position/1 ignores a seek error value.
                if let Some(file) = guard.as_mut() {
                    let _ = file.seek(SeekFrom::Current(-offset));
                }
            }
            let Some(bytes) = bytes else {
                return FileTrapTerminal::Return(FileReply::error_named("badarg"));
            };
            let Some(file) = guard.as_mut() else {
                return FileTrapTerminal::Return(FileReply::error_named("einval"));
            };
            let mut remainder = bytes.as_slice();
            while !remainder.is_empty() {
                if token.is_cancelled() {
                    return FileTrapTerminal::Return(FileReply::error_named("closed"));
                }
                match file.write(remainder) {
                    Ok(0) => {
                        return FileTrapTerminal::Return(crate::reply::selected_error_posix(
                            io_error_to_posix(&std::io::Error::from(ErrorKind::WriteZero)),
                        ));
                    }
                    Ok(written) => remainder = &remainder[written..],
                    Err(error) if error.kind() == ErrorKind::Interrupted => {}
                    Err(error) => {
                        return FileTrapTerminal::Return(crate::reply::selected_error_posix(
                            io_error_to_posix(&error),
                        ));
                    }
                }
            }
            FileReply::ok()
        }
    };
    FileTrapTerminal::Return(reply)
}

fn selected_read(
    handle: &PrimFileHandle,
    request: Option<Option<RegionSetNumber>>,
    cancel: &dreamvm_resources::CancelToken,
) -> crate::trap::FileTrapTerminal {
    use crate::trap::{FileReply, FileTrapTerminal};
    use num_traits::ToPrimitive;
    let reply = |value| FileTrapTerminal::Return(value);
    let mut guard = handle.file_ref().lock().expect("file read lock poisoned");
    let state = handle
        .read_state
        .lock()
        .expect("file read state lock poisoned");
    if cancel.is_cancelled() {
        return reply(FileReply::error_named("closed"));
    }
    if !handle.sequential_readable() {
        return reply(FileReply::error_named("ebadf"));
    }
    let mut buffer = match state.buffer.contiguous() {
        Ok(buffer) => buffer,
        Err(_) => return FileTrapTerminal::Return(FileReply::error_named("enomem")),
    };
    let take = |buffer: &mut Vec<u8>, count: usize| -> Result<Vec<u8>, ()> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(count).map_err(|_| ())?;
        bytes.extend(buffer.drain(..count));
        Ok(bytes)
    };
    let integer = |number: &RegionSetNumber| -> Option<num_bigint::BigInt> {
        match number {
            RegionSetNumber::Small(value) => Some((*value).into()),
            RegionSetNumber::BigInt(value) => Some(value.clone()),
            RegionSetNumber::Float(_) => None,
        }
    };
    let read_block = |file: &mut File, size: i64| -> Result<Vec<u8>, PosixError> {
        use std::io::{ErrorKind, Read};
        let size = usize::try_from(size).map_err(|_| PosixError::Einval)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| PosixError::Enomem)?;
        bytes.resize(size, 0);
        let mut filled = 0;
        while filled < size {
            if cancel.is_cancelled() {
                return Err(PosixError::Einval);
            }
            match file.read(&mut bytes[filled..]) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(io_error_to_posix(&error)),
            }
        }
        bytes.truncate(filled);
        Ok(bytes)
    };
    if let Some(size) = request {
        let count = size.as_ref().and_then(integer);
        if let Some(count) = &count {
            if *count <= num_bigint::BigInt::from(buffer.len()) {
                let Some(count) = count.to_usize() else {
                    return reply(FileReply::error_named("badarg"));
                };
                return match take(&mut buffer, count) {
                    Ok(bytes) => reply(FileReply::ok_value(FileReply::binary(bytes))),
                    Err(()) => reply(FileReply::error_named("enomem")),
                };
            }
        } else if let Some(RegionSetNumber::Float(value)) = size.as_ref()
            && *value <= buffer.len() as f64
        {
            return reply(FileReply::error_named("badarg"));
        }
        // OTP consumes buffered bytes before evaluating the next native size.
        let mut bytes = std::mem::take(&mut *buffer);
        let Some(size) = size else {
            return FileTrapTerminal::RaiseBadarith;
        };
        let Some(ahead) = state.ahead.as_ref() else {
            return FileTrapTerminal::RaiseBadarith;
        };
        let Some(file) = guard.as_mut() else {
            return reply(FileReply::error_named("einval"));
        };
        let Some(count) = integer(&size) else {
            return reply(FileReply::error_named("einval"));
        };
        let Some(ahead) = integer(ahead) else {
            return reply(FileReply::error_named("einval"));
        };
        let remaining = count - num_bigint::BigInt::from(bytes.len());
        let Some(block_size) = (ahead + &remaining).to_i64().filter(|size| *size >= 0) else {
            return reply(FileReply::error_named("einval"));
        };
        let data = match read_block(file, block_size) {
            Ok(bytes) => bytes,
            Err(error) => return reply(crate::reply::selected_error_posix(error)),
        };
        if bytes.is_empty() && data.is_empty() {
            return reply(FileReply::atom("eof"));
        }
        let count = remaining.to_usize().unwrap_or(usize::MAX).min(data.len());
        if bytes.try_reserve_exact(count).is_err() {
            return reply(FileReply::error_named("enomem"));
        }
        bytes.extend_from_slice(&data[..count]);
        *buffer = data;
        buffer.drain(..count);
        return reply(FileReply::ok_value(FileReply::binary(bytes)));
    }
    loop {
        if let Some(lf) = buffer.iter().position(|byte| *byte == b'\n') {
            return match take(&mut buffer, lf + 1) {
                Ok(mut bytes) => {
                    if lf > 0 && bytes[lf - 1] == b'\r' {
                        bytes.remove(lf - 1);
                    }
                    reply(FileReply::ok_value(FileReply::binary(bytes)))
                }
                Err(()) => reply(FileReply::error_named("enomem")),
            };
        }
        let Some(file) = guard.as_mut() else {
            return reply(FileReply::error_named("einval"));
        };
        let block_size = match state.ahead.as_ref() {
            Some(RegionSetNumber::Float(value)) if *value <= 256.0 => 256,
            Some(number) => match integer(number) {
                Some(value) => match value.max(256.into()).to_i64() {
                    Some(size) => size,
                    None => return reply(FileReply::error_named("einval")),
                },
                None => return reply(FileReply::error_named("einval")),
            },
            None => return reply(FileReply::error_named("badarg")),
        };
        let data = match read_block(file, block_size) {
            Ok(bytes) => bytes,
            Err(error) => return reply(crate::reply::selected_error_posix(error)),
        };
        if data.is_empty() {
            return if buffer.is_empty() {
                reply(FileReply::atom("eof"))
            } else {
                reply(FileReply::ok_value(FileReply::binary(std::mem::take(
                    &mut *buffer,
                ))))
            };
        }
        if buffer.try_reserve_exact(data.len()).is_err() {
            return reply(FileReply::error_named("enomem"));
        }
        buffer.extend(data);
    }
}

fn selected_seek(
    handle: &PrimFileHandle,
    mark: SelectedSeekMark,
    offset: Option<RegionSetNumber>,
    cancel: &dreamvm_resources::CancelToken,
) -> crate::trap::FileTrapTerminal {
    use crate::trap::{FileReply, FileTrapTerminal};
    use num_traits::ToPrimitive;
    use std::io::{Seek, SeekFrom};
    let reply = |value| FileTrapTerminal::Return(value);
    let mut guard = handle.file_ref().lock().expect("file seek lock poisoned");
    let state = handle
        .read_state
        .lock()
        .expect("file read state lock poisoned");
    if cancel.is_cancelled() {
        return reply(FileReply::error_named("closed"));
    }
    let mut buffer = match state.buffer.contiguous() {
        Ok(buffer) => buffer,
        Err(_) => return FileTrapTerminal::Return(FileReply::error_named("enomem")),
    };
    let offset = match offset {
        Some(RegionSetNumber::Small(value)) => Some(num_bigint::BigInt::from(value)),
        Some(RegionSetNumber::BigInt(value)) => Some(value),
        Some(RegionSetNumber::Float(_)) => None,
        None if mark == SelectedSeekMark::Cur && handle.sequential_readable() => {
            return FileTrapTerminal::RaiseBadarith;
        }
        None => None,
    };
    let offset = if mark == SelectedSeekMark::Cur && handle.sequential_readable() {
        offset.map(|offset| offset - num_bigint::BigInt::from(buffer.len()))
    } else {
        offset
    };
    buffer.clear();
    if cancel.is_cancelled() {
        return reply(FileReply::error_named("closed"));
    }
    let Some(file) = guard.as_mut() else {
        return reply(FileReply::error_named("einval"));
    };
    let Some(offset) = offset.and_then(|offset| offset.to_i64()) else {
        return reply(FileReply::error_named("badarg"));
    };
    let seek = match mark {
        SelectedSeekMark::Bof => match u64::try_from(offset) {
            Ok(offset) => SeekFrom::Start(offset),
            Err(_) => return reply(FileReply::error_named("einval")),
        },
        SelectedSeekMark::Cur => SeekFrom::Current(offset),
        SelectedSeekMark::Eof => SeekFrom::End(offset),
        SelectedSeekMark::Invalid => return reply(FileReply::error_named("badarg")),
    };
    match file.seek(seek) {
        Ok(position) => reply(FileReply::ok_value(FileReply::integer(position))),
        Err(error) => reply(crate::reply::selected_error_posix(io_error_to_posix(
            &error,
        ))),
    }
}

// The resource lock precedes argument validation, as in file_handle_wrapper.
fn selected_range_io(
    handle: &PrimFileHandle,
    offset: Option<RegionSetNumber>,
    length: Option<RegionSetNumber>,
    advice: Option<Option<erly_symbols::Atom>>,
    cancel: &dreamvm_resources::CancelToken,
) -> crate::trap::FileTrapTerminal {
    use crate::trap::{FileReply, FileTrapTerminal};
    use num_traits::ToPrimitive;
    let reply = |value| FileTrapTerminal::Return(value);
    let guard = handle.file_ref().lock().expect("file range lock poisoned");
    if cancel.is_cancelled() {
        return reply(FileReply::error_named("closed"));
    }
    let Some(file) = guard.as_ref() else {
        return reply(FileReply::error_named("einval"));
    };
    let (Some(offset), Some(length)) = (offset, length) else {
        return reply(FileReply::error_named("badarg"));
    };
    let integer = |number: RegionSetNumber| match number {
        RegionSetNumber::Small(value) => Some(value),
        RegionSetNumber::BigInt(value) => value.to_i64(),
        RegionSetNumber::Float(_) => None,
    };
    let (Some(offset), Some(length)) = (integer(offset), integer(length)) else {
        return reply(FileReply::error_named("einval"));
    };
    if offset < 0 || length < 0 {
        return reply(FileReply::error_named("einval"));
    }
    if let Some(advice) = advice {
        let name = advice.as_ref().map(erly_symbols::Atom::as_str);
        if !matches!(
            name,
            Some("normal" | "random" | "sequential" | "will_need" | "dont_need" | "no_reuse")
        ) {
            return reply(FileReply::error_named("einval"));
        }
        #[cfg(all(
            unix,
            not(any(
                target_vendor = "apple",
                target_os = "netbsd",
                target_os = "openbsd",
                target_os = "dragonfly",
                target_os = "espidf",
                target_os = "haiku",
                target_os = "horizon",
                target_os = "redox",
                target_os = "solaris",
                target_os = "vita"
            ))
        ))]
        {
            use rustix::fs::Advice;
            let advice = match name {
                Some("normal") => Advice::Normal,
                Some("random") => Advice::Random,
                Some("sequential") => Advice::Sequential,
                Some("will_need") => Advice::WillNeed,
                Some("dont_need") => Advice::DontNeed,
                Some("no_reuse") => Advice::NoReuse,
                _ => unreachable!("validated advice"),
            };
            // OTP checks posix_fadvise for a negative result, although POSIX
            // returns positive errno values. Preserve its successful result.
            let _ = rustix::fs::fadvise(
                file,
                offset as u64,
                std::num::NonZeroU64::new(length as u64),
                advice,
            );
        }
        return reply(FileReply::ok());
    }
    #[cfg(target_vendor = "apple")]
    {
        return reply(selected_apple_allocate(file, offset, length, cancel));
    }
    #[cfg(target_os = "dragonfly")]
    {
        let result = loop {
            if cancel.is_cancelled() {
                return reply(FileReply::error_named("closed"));
            }
            let result = nix::fcntl::posix_fallocate(file, offset, length);
            if result != Err(nix::errno::Errno::EINTR) {
                break result;
            }
        };
        return reply(match result {
            Ok(()) => FileReply::ok(),
            Err(error) => crate::reply::selected_error_posix(io_error_to_posix(
                &std::io::Error::from_raw_os_error(error as i32),
            )),
        });
    }
    #[cfg(all(
        unix,
        not(any(
            target_vendor = "apple",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly",
            target_os = "espidf",
            target_os = "horizon",
            target_os = "nto",
            target_os = "redox",
            target_os = "vita"
        ))
    ))]
    {
        let result = loop {
            let result = rustix::fs::fallocate(
                file,
                rustix::fs::FallocateFlags::empty(),
                offset as u64,
                length as u64,
            );
            if result != Err(rustix::io::Errno::INTR) {
                break result;
            }
            if cancel.is_cancelled() {
                return reply(FileReply::error_named("closed"));
            }
        };
        // Linux OTP retries any failed fallocate through posix_fallocate.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let result = if result.is_err() {
            loop {
                if cancel.is_cancelled() {
                    return reply(FileReply::error_named("closed"));
                }
                let result = nix::fcntl::posix_fallocate(file, offset, length)
                    .map_err(|error| rustix::io::Errno::from_raw_os_error(error as i32));
                if result != Err(rustix::io::Errno::INTR) {
                    break result;
                }
                if cancel.is_cancelled() {
                    return reply(FileReply::error_named("closed"));
                }
            }
        } else {
            result
        };
        reply(match result {
            Ok(()) => FileReply::ok(),
            Err(error) => crate::reply::selected_error_posix(io_error_to_posix(
                &std::io::Error::from_raw_os_error(error.raw_os_error()),
            )),
        })
    }
    #[cfg(any(
        not(unix),
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "espidf",
        target_os = "horizon",
        target_os = "nto",
        target_os = "redox",
        target_os = "vita"
    ))]
    {
        let _ = file;
        reply(FileReply::error_named("enotsup"))
    }
}

// OTP unix_prim_file.c uses EOF-relative preallocation on Apple, followed by
// truncation to the requested end. It never shrinks an already covered range.
#[cfg(target_vendor = "apple")]
fn selected_apple_allocate(
    file: &File,
    offset: i64,
    length: i64,
    cancel: &dreamvm_resources::CancelToken,
) -> crate::trap::FileReply {
    use crate::trap::FileReply;
    use rustix::fs::{SeekFrom, seek};
    let Some(end) = offset.checked_add(length) else {
        return FileReply::error_named("einval");
    };
    let native_error = |error: rustix::io::Errno| {
        crate::reply::selected_error_posix(io_error_to_posix(&std::io::Error::from_raw_os_error(
            error.raw_os_error(),
        )))
    };
    let original = match seek(file, SeekFrom::Current(0)) {
        Ok(position) => position,
        Err(error) => return native_error(error),
    };
    let eof = match seek(file, SeekFrom::End(0)) {
        Ok(position) => position,
        Err(error) => return native_error(error),
    };
    if let Err(error) = seek(file, SeekFrom::Start(original)) {
        return native_error(error);
    }
    if end as u64 <= eof {
        return FileReply::ok();
    }
    if cancel.is_cancelled() {
        return FileReply::error_named("closed");
    }
    let mut store = nix::libc::fstore_t {
        fst_flags: nix::libc::F_ALLOCATECONTIG,
        fst_posmode: nix::libc::F_PEOFPOSMODE,
        fst_offset: 0,
        fst_length: end - eof as i64,
        fst_bytesalloc: 0,
    };
    if nix::fcntl::fcntl(file, nix::fcntl::FcntlArg::F_PREALLOCATE(&mut store)).is_err() {
        if cancel.is_cancelled() {
            return FileReply::error_named("closed");
        }
        store.fst_flags = nix::libc::F_ALLOCATEALL;
        if let Err(error) = nix::fcntl::fcntl(file, nix::fcntl::FcntlArg::F_PREALLOCATE(&mut store))
        {
            return native_error(rustix::io::Errno::from_raw_os_error(error as i32));
        }
    }
    // Finish a successful preallocation even if cancellation arrives now:
    // truncation completes the sole native operation rather than repeating it.
    match rustix::fs::ftruncate(file, end as u64) {
        Ok(()) => FileReply::ok(),
        Err(error) => native_error(error),
    }
}

#[cfg(test)]
mod selected_worker_tests {
    use super::*;
    use crate::trap::{FileReply, FileTrapTerminal};
    use std::io::{Seek, SeekFrom, Write};

    #[test]
    fn cancelled_truncate_preserves_file_and_cached_reads() {
        let mut file = tempfile::tempfile().expect("scratch descriptor");
        file.write_all(b"abcdef").expect("seed file");
        file.seek(SeekFrom::Start(4)).expect("seed position");
        let handle = PrimFileHandle::new(file, true, Some(RegionSetNumber::Small(2)), None)
            .expect("detached test handle");
        handle
            .read_state
            .lock()
            .unwrap()
            .buffer
            .contiguous()
            .unwrap()
            .extend_from_slice(b"cd");
        let guard = handle.file_ref().lock().unwrap();
        let token = dreamvm_resources::CancelToken::new();
        let cancellation = dreamvm_resources::CancelOnDrop::new(token.clone());
        let worker_handle = Arc::clone(&handle);
        let (ready, waiting) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            ready.send(()).unwrap();
            selected_handle_io(SelectedHandleRequest::Truncate(worker_handle), token)
        });
        waiting.recv().expect("worker started");
        drop(cancellation);
        drop(guard);
        let FileTrapTerminal::Return(FileReply::Tuple(fields)) = worker.join().unwrap() else {
            panic!("cancelled worker must return a closed reply");
        };
        assert!(
            matches!(&fields[..], [FileReply::Atom(error), FileReply::Atom(reason)]
            if error.as_str() == "error" && reason.as_str() == "closed")
        );
        let mut guard = handle.file_ref().lock().unwrap();
        let file = guard
            .as_mut()
            .expect("cancellation does not close a live owner");
        assert_eq!(file.metadata().unwrap().len(), 6);
        assert_eq!(file.stream_position().unwrap(), 4);
        assert_eq!(
            handle
                .read_state
                .lock()
                .unwrap()
                .buffer
                .contiguous()
                .unwrap()
                .as_slice(),
            b"cd"
        );
    }
}
