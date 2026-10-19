//! File handle resource for streaming `prim_file:open` / `write` / `close`.
//!
//! ## Design
//!
//! Raw descriptors use OTP's `{file_descriptor, prim_file, Data}` record.
//! `Data` is a map containing the exact host-file resource and controlling
//! PID. Readable descriptors also contain the canonical byte-buffer resource
//! and the original read-ahead term. Each call inspects its current Data map;
//! copying or replacing these fields does not consult hidden handle policy.
//! The host-file resource keeps the opening process's owner-death hook.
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

/// The original descriptor owns either a host file or immutable loader bytes.
pub(crate) enum PrimFileBacking {
    Host(File),
    Immutable(std::io::Cursor<Vec<u8>>),
}

impl PrimFileBacking {
    pub(crate) fn host(&self) -> std::io::Result<&File> {
        match self {
            Self::Host(file) => Ok(file),
            Self::Immutable(_) => Err(std::io::Error::from(std::io::ErrorKind::Unsupported)),
        }
    }

    fn set_len(&self, length: u64) -> std::io::Result<()> {
        match self {
            Self::Host(file) => file.set_len(length),
            Self::Immutable(_) => Err(std::io::Error::from(rustix::io::Errno::BADF)),
        }
    }

    fn sync_all(&self) -> std::io::Result<()> {
        match self {
            Self::Host(file) => file.sync_all(),
            Self::Immutable(_) => Ok(()),
        }
    }

    fn sync_data(&self) -> std::io::Result<()> {
        match self {
            Self::Host(file) => file.sync_data(),
            Self::Immutable(_) => Ok(()),
        }
    }

    #[cfg(unix)]
    pub(crate) fn read_at(&self, buffer: &mut [u8], offset: u64) -> std::io::Result<usize> {
        match self {
            Self::Host(file) => std::os::unix::fs::FileExt::read_at(file, buffer, offset),
            Self::Immutable(bytes) => {
                let start = usize::try_from(offset).unwrap_or(usize::MAX);
                let source = bytes.get_ref().get(start..).unwrap_or(&[]);
                let count = source.len().min(buffer.len());
                buffer[..count].copy_from_slice(&source[..count]);
                Ok(count)
            }
        }
    }

    #[cfg(test)]
    fn metadata(&self) -> std::io::Result<std::fs::Metadata> {
        self.host()?.metadata()
    }
}

impl std::io::Read for PrimFileBacking {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Host(file) => std::io::Read::read(file, bytes),
            Self::Immutable(file) => std::io::Read::read(file, bytes),
        }
    }
}

impl std::io::Seek for PrimFileBacking {
    fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
        match self {
            Self::Host(file) => std::io::Seek::seek(file, position),
            Self::Immutable(file) => std::io::Seek::seek(file, position),
        }
    }
}

impl std::io::Write for PrimFileBacking {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Host(file) => std::io::Write::write(file, bytes),
            Self::Immutable(_) => Err(std::io::Error::from(rustix::io::Errno::BADF)),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Host(file) => std::io::Write::flush(file),
            Self::Immutable(_) => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// PrimFileHandle
// ---------------------------------------------------------------------------

/// A DREAM-native descriptor owning its host file or immutable loader bytes.
///
/// Stored in the `handle` entry of the descriptor Data map of a DREAM
/// `#file_descriptor{module=prim_file}` tuple.
pub(crate) struct PrimFileHandle {
    state: Arc<PrimFileState>,
    /// Keeps the weak owner-down registration live as long as the descriptor.
    _owner_hook: Option<Resource<PrimFileOwnerHook>>,
}

impl PrimFileHandle {
    /// Create a handle and bind it to the opening BEAM process, when present.
    #[cfg(test)]
    fn new(file: File, owner: Option<ResourceOwner>) -> Option<Arc<Self>> {
        Self::new_backing(PrimFileBacking::Host(file), owner)
    }

    fn new_backing(file: PrimFileBacking, owner: Option<ResourceOwner>) -> Option<Arc<Self>> {
        let state = Arc::new(PrimFileState::new(file));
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
            _owner_hook: owner_hook,
        }))
    }

    /// Produce a `ResourceRef` from this `Arc<PrimFileHandle>`.
    pub(crate) fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<PrimFileHandle>())
    }

    /// Borrow the inner `Mutex<Option<PrimFileBacking>>`.
    ///
    /// Host-FD consumers qualify the backing before borrowing or duplicating it.
    pub(crate) fn file_ref(&self) -> &PendingCloseMutex {
        &self.state.file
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
        // Retire the original backing; host files close their OS descriptor.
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
    fn new(file: PrimFileBacking) -> Self {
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
    inner: Mutex<Option<PrimFileBacking>>,
    close_pending: AtomicBool,
}

impl PendingCloseMutex {
    fn new(file: PrimFileBacking) -> Self {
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
    guard: Option<MutexGuard<'a, Option<PrimFileBacking>>>,
}

impl Deref for PendingCloseGuard<'_> {
    type Target = Option<PrimFileBacking>;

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
/// Returns a typed resource refusal, or the host duplication error.
/// A closed source returns `EINVAL`, matching OTP's `prim_file` dyncall.
///
/// # Panics
///
/// Panics if the retained source file mutex is poisoned.
pub fn duplicate_selected_sendfile_resource(
    reference: &ResourceRef,
) -> Result<std::os::fd::OwnedFd, SelectedSendfileSourceFailure> {
    let handle = selected_handle_from_resource(reference)
        .map_err(|_| SelectedSendfileSourceFailure::InvalidResource)?;
    let file = handle
        .file_ref()
        .lock()
        .expect("sendfile source mutex poisoned");
    let Some(file) = file.as_ref() else {
        return Err(SelectedSendfileSourceFailure::Host(std::io::Error::from(
            rustix::io::Errno::INVAL,
        )));
    };
    file.host()
        .and_then(File::try_clone)
        .map(std::os::fd::OwnedFd::from)
        .map_err(SelectedSendfileSourceFailure::Host)
}

/// Recover one selected raw-file owner from its projected resource identity.
///
/// This validates only the projected resource type. Descriptor callers
/// qualify the current Data owner before extraction; private NIF callers
/// retain OTP's wrapper qualification.
pub(crate) fn selected_handle_from_resource(
    reference: &ResourceRef,
) -> Result<Arc<PrimFileHandle>, SelectedHandleFailure> {
    if reference.type_name() != std::any::type_name::<PrimFileHandle>() {
        return Err(SelectedHandleFailure::FunctionClause);
    }
    let handle = Arc::downcast::<PrimFileHandle>(reference.clone_any_arc())
        .map_err(|_| SelectedHandleFailure::FunctionClause)?;
    Ok(handle)
}

/// Flags translated from the rooted open-mode list.
pub(crate) struct SelectedOpenModes {
    pub(crate) read_ahead_source: dreamvm_term::OwnedTerm,
    pub(crate) displaced_ahead: Vec<dreamvm_term::OwnedTerm>,
    pub(crate) data_readable: bool,
    pub(crate) data_read_selected: bool,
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
            read_ahead_source: dreamvm_term::OwnedTerm::portable_small(0).expect("zero immediate"),
            displaced_ahead: Vec::new(),
            data_readable: true,
            data_read_selected: false,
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

/// Source-free facts decoded from this operation's current descriptor Data.
#[derive(Clone)]
pub(crate) struct SelectedFileDescriptor {
    pub(crate) handle: Arc<PrimFileHandle>,
    pub(crate) read_state: SelectedReadState,
}

#[derive(Clone)]
pub(crate) struct SelectedReadState {
    pub(crate) ahead: Option<RegionSetNumber>,
    pub(crate) buffer_present: bool,
    pub(crate) buffer: Option<Arc<dreamvm_resources::prim_buffer::PrimBufferResource>>,
}

pub(crate) enum SelectedCacheFailure {
    Badarg,
    Posix(PosixError),
}

impl SelectedCacheFailure {
    pub(crate) fn reply(self) -> crate::trap::FileReply {
        match self {
            Self::Badarg => crate::trap::FileReply::error_named("badarg"),
            Self::Posix(error) => crate::reply::selected_error_posix(error),
        }
    }
}

enum DescriptorBufferGuard<'a> {
    Absent(Vec<u8>),
    Present(dreamvm_resources::prim_buffer::PrimBufferContiguous<'a>),
}

impl std::ops::Deref for DescriptorBufferGuard<'_> {
    type Target = Vec<u8>;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Absent(bytes) => bytes,
            Self::Present(bytes) => bytes,
        }
    }
}
impl std::ops::DerefMut for DescriptorBufferGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Absent(bytes) => bytes,
            Self::Present(bytes) => bytes,
        }
    }
}
impl SelectedReadState {
    fn buffer_guard(&self) -> Result<DescriptorBufferGuard<'_>, SelectedCacheFailure> {
        match (&self.buffer, self.buffer_present) {
            (Some(buffer), _) => buffer
                .contiguous()
                .map(DescriptorBufferGuard::Present)
                .map_err(|_| SelectedCacheFailure::Posix(PosixError::Enomem)),
            (None, true) => Err(SelectedCacheFailure::Badarg),
            (None, false) => Ok(DescriptorBufferGuard::Absent(Vec::new())),
        }
    }
}
impl std::ops::Deref for SelectedFileDescriptor {
    type Target = PrimFileHandle;
    fn deref(&self) -> &Self::Target {
        &self.handle
    }
}
impl SelectedFileDescriptor {
    fn sequential_readable(&self) -> bool {
        self.read_state.buffer_present
    }
    pub(crate) fn wipe_positioned_read_buffer(&self) -> Result<(), SelectedCacheFailure> {
        match (&self.read_state.buffer, self.read_state.buffer_present) {
            (Some(buffer), _) => buffer
                .clear()
                .map_err(|_| SelectedCacheFailure::Posix(PosixError::Enomem)),
            (None, true) => Err(SelectedCacheFailure::Badarg),
            (None, false) => Ok(()),
        }
    }
}

/// Open on the dirty worker with the exact captured controlling process.
pub(crate) fn selected_open(
    path: &Path,
    modes: SelectedOpenModes,
    proper_modes: bool,
    owner: ResourceOwner,
    cancel: &dreamvm_resources::CancelToken,
    virtual_files: &dreamvm_process::SelectedLoaderFileSource,
) -> crate::trap::FileTrapTerminal {
    use crate::trap::{FileReply, FileTrapTerminal};
    let caller = owner.pid();
    let data_readable = modes.data_readable;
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
    let virtual_bytes = virtual_files.read_virtual_file(path);
    if virtual_bytes.is_some() && write {
        return FileTrapTerminal::Return(FileReply::error_named("eacces"));
    }
    let file = match virtual_bytes {
        Some(bytes) if modes.directory => {
            let _ = bytes;
            return FileTrapTerminal::Return(FileReply::error_named("enotdir"));
        }
        Some(bytes) => PrimFileBacking::Immutable(std::io::Cursor::new(bytes)),
        None => match options.open(path) {
            Ok(file) => PrimFileBacking::Host(file),
            Err(error) => {
                return FileTrapTerminal::Return(crate::reply::selected_error_posix(
                    io_error_to_posix(&error),
                ));
            }
        },
    };
    if cancel.is_cancelled() {
        return closed();
    }
    if !modes.skip_type_check
        && !modes.directory
        && !write
        && file
            .host()
            .and_then(File::metadata)
            .is_ok_and(|metadata| metadata.is_dir())
    {
        return FileTrapTerminal::Return(crate::reply::selected_error_posix(PosixError::Eisdir));
    }
    // The wrapper traverses the original list only after native open succeeds.
    if !proper_modes {
        return FileTrapTerminal::RaiseBuildFdDataFunctionClause;
    }
    let Some(handle) = PrimFileHandle::new_backing(file, Some(owner)) else {
        return FileTrapTerminal::Return(crate::reply::selected_error_posix(PosixError::Einval));
    };
    if cancel.is_cancelled() {
        return closed();
    }
    FileTrapTerminal::OpenDescriptor {
        handle: handle.into_resource_ref(),
        owner: caller,
        buffer: data_readable
            .then(|| dreamvm_resources::prim_buffer::PrimBufferResource::new().into_resource_ref()),
        read_ahead: if data_readable {
            modes.read_ahead_source
        } else {
            drop(modes.read_ahead_source);
            dreamvm_term::OwnedTerm::portable_small(0).expect("zero immediate")
        },
    }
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
        SelectedFileDescriptor,
        SelectedSeekMark,
        Option<RegionSetNumber>,
    ),
    Truncate(SelectedFileDescriptor),
    Sync(SelectedFileDescriptor, bool),
    Allocate(
        SelectedFileDescriptor,
        Option<RegionSetNumber>,
        Option<RegionSetNumber>,
    ),
    Advise(
        SelectedFileDescriptor,
        Option<RegionSetNumber>,
        Option<RegionSetNumber>,
        Option<erly_symbols::Atom>,
    ),
    Close(SelectedFileDescriptor),
    Write(SelectedFileDescriptor, Option<Vec<u8>>),
    Read(SelectedFileDescriptor, Option<RegionSetNumber>),
    ReadLine(SelectedFileDescriptor),
    GetHandle(SelectedFileDescriptor),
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
            let file = match file.host() {
                Ok(file) => file,
                Err(_) => return FileTrapTerminal::Return(FileReply::error_named("enotsup")),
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
            let state = &handle.read_state;
            if token.is_cancelled() {
                return FileTrapTerminal::Return(FileReply::error_named("closed"));
            }
            let mut buffer = match state.buffer_guard() {
                Ok(buffer) => buffer,
                Err(error) => return FileTrapTerminal::Return(error.reply()),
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
            } else if handle.state.force_close() {
                FileReply::ok()
            } else {
                crate::reply::selected_error_posix(PosixError::Einval)
            }
        }
        SelectedHandleRequest::Write(handle, bytes) => {
            let mut guard = handle.file_ref().lock().expect("file write lock poisoned");
            let state = &handle.read_state;
            if token.is_cancelled() {
                return FileTrapTerminal::Return(FileReply::error_named("closed"));
            }
            let mut buffer = match state.buffer_guard() {
                Ok(buffer) => buffer,
                Err(error) => return FileTrapTerminal::Return(error.reply()),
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
    handle: &SelectedFileDescriptor,
    request: Option<Option<RegionSetNumber>>,
    cancel: &dreamvm_resources::CancelToken,
) -> crate::trap::FileTrapTerminal {
    use crate::trap::{FileReply, FileTrapTerminal};
    use num_traits::ToPrimitive;
    let reply = |value| FileTrapTerminal::Return(value);
    let mut guard = handle.file_ref().lock().expect("file read lock poisoned");
    let state = &handle.read_state;
    if cancel.is_cancelled() {
        return reply(FileReply::error_named("closed"));
    }
    if !handle.sequential_readable() {
        return reply(FileReply::error_named("ebadf"));
    }
    let mut buffer = match state.buffer_guard() {
        Ok(buffer) => buffer,
        Err(error) => return FileTrapTerminal::Return(error.reply()),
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
    let read_block = |file: &mut PrimFileBacking, size: i64| -> Result<Vec<u8>, PosixError> {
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
        if bytes.is_empty() && count == data.len() {
            return reply(FileReply::ok_value(FileReply::binary(data)));
        }
        if bytes.try_reserve_exact(count).is_err() {
            return reply(FileReply::error_named("enomem"));
        }
        bytes.extend_from_slice(&data[..count]);
        *buffer = data;
        buffer.drain(..count);
        return reply(FileReply::ok_value(FileReply::binary(bytes)));
    }
    let mut searched = 0usize;
    loop {
        if let Some(rel) = buffer[searched..].iter().position(|byte| *byte == b'\n') {
            let lf = searched + rel;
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
        searched = buffer.len();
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
        if buffer.try_reserve(data.len()).is_err() {
            return reply(FileReply::error_named("enomem"));
        }
        buffer.extend(data);
    }
}

fn selected_seek(
    handle: &SelectedFileDescriptor,
    mark: SelectedSeekMark,
    offset: Option<RegionSetNumber>,
    cancel: &dreamvm_resources::CancelToken,
) -> crate::trap::FileTrapTerminal {
    use crate::trap::{FileReply, FileTrapTerminal};
    use num_traits::ToPrimitive;
    use std::io::{Seek, SeekFrom};
    let reply = |value| FileTrapTerminal::Return(value);
    let mut guard = handle.file_ref().lock().expect("file seek lock poisoned");
    let state = &handle.read_state;
    if cancel.is_cancelled() {
        return reply(FileReply::error_named("closed"));
    }
    let mut buffer = match state.buffer_guard() {
        Ok(buffer) => buffer,
        Err(error) => return FileTrapTerminal::Return(error.reply()),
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
        Ok(position) => reply(FileReply::ok_value(FileReply::unsigned_integer(position))),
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
        let file = match file.host() {
            Ok(file) => file,
            Err(_) => return reply(FileReply::error_named("enotsup")),
        };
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
    let file = match file.host() {
        Ok(file) => file,
        Err(_) => return reply(FileReply::error_named("ebadf")),
    };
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
        let handle = SelectedFileDescriptor {
            handle: PrimFileHandle::new(file, None).expect("detached test handle"),
            read_state: SelectedReadState {
                ahead: Some(RegionSetNumber::Small(2)),
                buffer_present: true,
                buffer: Some(dreamvm_resources::prim_buffer::PrimBufferResource::new()),
            },
        };
        handle
            .read_state
            .buffer
            .as_ref()
            .unwrap()
            .contiguous()
            .unwrap()
            .extend_from_slice(b"cd");
        let guard = handle.file_ref().lock().unwrap();
        let token = dreamvm_resources::CancelToken::new();
        let cancellation = dreamvm_resources::CancelOnDrop::new(token.clone());
        let worker_handle = handle.clone();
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
                .buffer
                .as_ref()
                .unwrap()
                .contiguous()
                .unwrap()
                .as_slice(),
            b"cd"
        );
    }
}

#[cfg(test)]
mod immutable_backing_tests {
    use super::{PrimFileBacking, PrimFileHandle};
    use std::io::{Read, Seek, SeekFrom, Write};

    #[test]
    fn immutable_descriptor_keeps_position_and_closes_original_source() {
        let handle = PrimFileHandle::new_backing(
            PrimFileBacking::Immutable(std::io::Cursor::new(b"abcdef".to_vec())),
            None,
        )
        .expect("original descriptor");
        {
            let mut guard = handle.file_ref().lock().expect("original source loan");
            let backing = guard.as_mut().expect("live source");
            let mut first = [0; 2];
            backing.read_exact(&mut first).expect("sequential bytes");
            assert_eq!(&first, b"ab");
            #[cfg(unix)]
            {
                let mut at = [0; 3];
                assert_eq!(backing.read_at(&mut at, 3).unwrap(), 3);
                assert_eq!(&at, b"def");
                assert_eq!(backing.stream_position().unwrap(), 2);
            }
            assert_eq!(
                backing.write(b"x").unwrap_err().raw_os_error(),
                Some(rustix::io::Errno::BADF.raw_os_error())
            );
            assert!(backing.host().is_err());
            backing.seek(SeekFrom::Start(0)).unwrap();
            let mut original = Vec::new();
            backing.read_to_end(&mut original).unwrap();
            assert_eq!(original, b"abcdef");
        }
        assert!(handle.state.force_close());
        assert!(!handle.state.force_close());
        assert!(handle.file_ref().lock().unwrap().is_none());
    }
}
