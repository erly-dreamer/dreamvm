#![forbid(unsafe_code)]

//! `dreamvm-core-bif` host for OTP `prim_file`, `erl_prim_loader`, and `file`
//! (`#![forbid(unsafe_code)]`).
//!
//! Bridges `crate::fs::fs_ops`, `std::fs`, and `rustix::fs` directly onto
//! [`BifCtx<'call>`], [`CoreBifEnv`], [`BifRet<'call>`], and [`SharedColdResourceTable`] with:
//! - Zero `TermDocument` or `OwnedTerm` intermediate staging,
//! - `<= 64 B` inline `HeapBin` and `> 64 B` zero-copy `RefcBin` via `alloc_binary_raw`,
//! - Two-word `HDR_COLD_HANDLE` file handles backed by [`SharedColdResourceTable`] with
//!   lock-free drop-outside-mutex resource reclamation and explicit per-instance byte/op counters,
//! - Zero `Handle::block_on` on scheduler threads: host reads, writes, and other calls that
//!   can wait on the filesystem run on the dirty I/O pool while the caller parks, as OTP's
//!   `prim_file` NIFs run on its dirty I/O schedulers,
//! - Explicit `TAG_OVERFLOW`, `HDR_BIG_INT`, and `MAX_*` `SystemLimit` guards before `Vec` allocs.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, RwLock, Weak};
use std::time::{Duration, UNIX_EPOCH};

#[cfg(unix)]
use std::os::fd::{AsFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
#[cfg(unix)]
use std::os::unix::fs::{FileExt, OpenOptionsExt};

use dreamvm_core_bif::yielding::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::{
    BIF_RAW, BifCtx, BifErr, BifRet, BifVal, CoreBifEntry, CoreBifEnv, CoreBifRegistration,
};
use dreamvm_core_heap::bigint::{from_i64, from_u64, to_i64_in_heap};
use dreamvm_core_heap::binary::{
    BinView, ON_HEAP_BIN_LIMIT, alloc_binary_raw, alloc_shared_refc_bin_raw,
    read_binary_any_offset_capped, read_binary_range_any_offset_in_heap,
    read_whole_byte_len_in_heap,
};
use dreamvm_core_heap::cold_resources::{
    ColdHandleId, ColdKind, ColdRef, SharedColdResourceTable, alloc_cold_handle_in_heap,
    read_cold_handle_in_heap,
};
use dreamvm_core_heap::region::{HeapMut, TrackedBinBox, TrackedBinVec};
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_OK, ATOM_TRUE, AtomTable, HDR_BIG_INT, HDR_FLOAT, HDR_SUBTAG_MASK, HDR_TUPLE,
    NIL_RAW, RawWord, SMALL_MAX, SMALL_MIN, TAG_BOXED, TAG_MASK, TAG_SMALL, TAG_TUPLE,
};
use dreamvm_nif::typed_bif::{TypedDirtySchedule, run_dirty_job};
use erly_inspect::file::{Access, FileInfo, FileTime, FileTimeFormat, FileType, PosixError};

use crate::fs::encoding::FilenameWarningMode;
use crate::fs::fs_ops;
use crate::fs::posix::io_error_to_posix;
#[cfg(unix)]
use crate::fs::posix::rustix_errno_to_posix;

/// Hard cap on decoded filename path byte length (`64 KiB`).
pub const MAX_FILE_PATH_BYTES: usize = 64 * 1024;
/// Hard cap on single read/write/iodata payload size (`256 MiB`).
pub const MAX_FILE_IO_BYTES: usize = 256 * 1024 * 1024;
/// Hard cap on list traversal elements for paths/iodata/modes (`4 M`).
pub const MAX_FILE_LIST_ELEMS: usize = 4 * 1024 * 1024;
/// Hard cap on nested iodata/list recursion depth.
pub const MAX_FILE_TERM_DEPTH: usize = 512;

thread_local! {
    static THREAD_FILE_REGISTRY: RefCell<Option<Arc<CoreFileRegistry>>> = const { RefCell::new(None) };
}

static GLOBAL_FILE_REGISTRY: LazyLock<Arc<CoreFileRegistry>> =
    LazyLock::new(|| Arc::new(CoreFileRegistry::new()));

/// Installs or clears the thread-local [`CoreFileRegistry`] on a scheduler worker thread.
pub fn set_thread_core_file_registry(registry: Option<Arc<CoreFileRegistry>>) {
    THREAD_FILE_REGISTRY.with(|cell| {
        *cell.borrow_mut() = registry;
    });
}

/// Temporarily binds `registry` on the current thread for the duration of `f`.
pub fn with_core_file_registry<R>(registry: Arc<CoreFileRegistry>, f: impl FnOnce() -> R) -> R {
    let prev = THREAD_FILE_REGISTRY.with(|cell| cell.borrow_mut().replace(registry));
    struct ResetGuard(Option<Arc<CoreFileRegistry>>);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            let prev = self.0.take();
            THREAD_FILE_REGISTRY.with(|cell| {
                *cell.borrow_mut() = prev;
            });
        }
    }
    let _guard = ResetGuard(prev);
    f()
}

/// Returns the active [`CoreFileRegistry`] for `ctx`, preferring an explicit per-VM
/// `BifCtx::file_subsystem` handle before falling back to scheduler-thread or default state.
#[inline]
#[must_use]
pub fn file_registry_from_ctx(ctx: &BifCtx<'_>) -> Arc<CoreFileRegistry> {
    if let Some(sub) = ctx.file_subsystem.as_ref()
        && let Ok(reg) = Arc::downcast::<CoreFileRegistry>(Arc::clone(sub))
    {
        return reg;
    }
    current_core_file_registry()
}

/// Returns the active [`CoreFileRegistry`] for `env`.
#[inline]
#[must_use]
pub fn file_registry_from_env(env: &CoreBifEnv<'_, '_, '_>) -> Arc<CoreFileRegistry> {
    file_registry_from_ctx(env.ctx)
}

/// Returns the active [`CoreFileRegistry`] for the current thread or fallback default.
#[must_use]
pub fn current_core_file_registry() -> Arc<CoreFileRegistry> {
    if let Some(tls) = THREAD_FILE_REGISTRY.with(|cell| cell.borrow().clone()) {
        return tls;
    }
    Arc::clone(&GLOBAL_FILE_REGISTRY)
}

/// Explicit per-handle I/O counters (Guardrail #11: never use `OriginAlloc::live_bytes()`).
#[derive(Debug, Default)]
pub struct CoreFileCounters {
    /// Completed read syscalls (`read`, `pread`, `ipread`).
    pub read_ops: AtomicU64,
    /// Completed write syscalls (`write`, `pwrite`, `truncate`, `allocate`).
    pub write_ops: AtomicU64,
    /// Total bytes read through this handle.
    pub bytes_read: AtomicU64,
    /// Total bytes written through this handle.
    pub bytes_written: AtomicU64,
}

/// Snapshot of [`CoreFileCounters`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoreFileCountersSnapshot {
    /// Completed read ops.
    pub read_ops: u64,
    /// Completed write ops.
    pub write_ops: u64,
    /// Total bytes read.
    pub bytes_read: u64,
    /// Total bytes written.
    pub bytes_written: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct CoreOpenModes {
    read: bool,
    write: bool,
    append: bool,
    exclusive: bool,
    sync: bool,
    directory: bool,
    binary: bool,
    skip_type_check: bool,
}

/// Audit callback invoked when a sandboxed VFS policy denies an operation (`(op, path)`).
pub type VfsAuditCallback = Arc<dyn Fn(&str, &Path) + Send + Sync>;

/// Stable file object handle inside a [`BoundedMemFs`].
///
/// Both namespace directory entries and open [`CoreFileBacking::MemFs`] handles
/// hold an `Arc<MemFsInode>`. When the last reference drops (after unlink and
/// closing all open handles), [`Drop`] reclaims the inode payload and releases
/// its byte accounting outside the namespace lock.
struct MemFsInode {
    fs: Weak<BoundedMemFs>,
    id: u64,
}

impl Drop for MemFsInode {
    fn drop(&mut self) {
        if let Some(fs) = self.fs.upgrade() {
            fs.reclaim_inode(self.id);
        }
    }
}

/// Thread-safe in-memory virtual filesystem bounded by `max_bytes` (`ISO-1`).
pub struct BoundedMemFs {
    max_bytes: usize,
    used_bytes: std::sync::atomic::AtomicUsize,
    self_weak: Weak<Self>,
    inner: RwLock<BoundedMemFsInner>,
}

struct BoundedMemFsInner {
    files: HashMap<PathBuf, Arc<MemFsInode>>,
    inodes: HashMap<u64, Arc<[u8]>>,
    next_inode: u64,
    dirs: std::collections::HashSet<PathBuf>,
    cwd: PathBuf,
}

impl core::fmt::Debug for BoundedMemFs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("BoundedMemFs")
            .field("max_bytes", &self.max_bytes)
            .field("used_bytes", &self.used_bytes())
            .finish()
    }
}

impl BoundedMemFs {
    /// Creates an empty in-memory filesystem rooted at `/` with capacity `max_bytes`.
    #[must_use]
    pub fn new(max_bytes: usize) -> Arc<Self> {
        let mut dirs = std::collections::HashSet::new();
        dirs.insert(PathBuf::from("/"));
        Arc::new_cyclic(|weak| Self {
            max_bytes,
            used_bytes: std::sync::atomic::AtomicUsize::new(0),
            self_weak: weak.clone(),
            inner: RwLock::new(BoundedMemFsInner {
                files: HashMap::new(),
                inodes: HashMap::new(),
                next_inode: 1,
                dirs,
                cwd: PathBuf::from("/"),
            }),
        })
    }

    /// Current live file payload bytes stored in this virtual filesystem
    /// (including unlinked files that still have open handles).
    #[must_use]
    pub fn used_bytes(&self) -> usize {
        self.used_bytes.load(Ordering::Relaxed)
    }

    /// Configured maximum byte capacity.
    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    fn normalize_against(cwd: &Path, raw: &Path) -> Result<PathBuf, PosixError> {
        if raw.as_os_str().is_empty() {
            return Err(PosixError::Enoent);
        }
        let base = if raw.is_absolute() {
            Path::new("/")
        } else {
            cwd
        };
        let mut parts: Vec<std::ffi::OsString> = base
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(s) => Some(s.to_os_string()),
                _ => None,
            })
            .collect();
        for comp in raw.components() {
            match comp {
                std::path::Component::RootDir | std::path::Component::CurDir => {}
                std::path::Component::Normal(s) => parts.push(s.to_os_string()),
                std::path::Component::ParentDir => {
                    if parts.pop().is_none() {
                        return Err(PosixError::Eacces);
                    }
                }
                std::path::Component::Prefix(_) => return Err(PosixError::Eacces),
            }
        }
        let mut out = PathBuf::from("/");
        for p in parts {
            out.push(p);
        }
        Ok(out)
    }

    fn alloc_inode(&self, guard: &mut BoundedMemFsInner, bytes: Arc<[u8]>) -> Arc<MemFsInode> {
        let id = guard.next_inode;
        guard.next_inode = guard.next_inode.wrapping_add(1).max(1);
        guard.inodes.insert(id, bytes);
        Arc::new(MemFsInode {
            fs: self.self_weak.clone(),
            id,
        })
    }

    fn reclaim_inode(&self, id: u64) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(old) = guard.inodes.remove(&id) {
            let cur_used = self.used_bytes.load(Ordering::Relaxed);
            self.used_bytes
                .store(cur_used.saturating_sub(old.len()), Ordering::Relaxed);
        }
    }

    /// Seeds or overwrites `path` with `bytes`, enforcing `max_bytes` (`PosixError::Enospc`).
    ///
    /// # Errors
    /// Returns [`PosixError`] if path normalization fails, `raw` names a directory, its parent
    /// directory does not exist, or writing `bytes` exceeds `max_bytes`.
    pub fn write_all(&self, raw: &Path, bytes: &[u8]) -> Result<(), PosixError> {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p = Self::normalize_against(&guard.cwd, raw)?;
        if guard.dirs.contains(&p) {
            return Err(PosixError::Eisdir);
        }
        if let Some(parent) = p.parent()
            && !guard.dirs.contains(parent)
        {
            return Err(PosixError::Enoent);
        }
        if let Some(existing_id) = guard.files.get(&p).map(|n| n.id) {
            let old_len = guard.inodes.get(&existing_id).map_or(0, |b| b.len());
            let cur_used = self.used_bytes.load(Ordering::Relaxed);
            let next_used = cur_used.saturating_sub(old_len).saturating_add(bytes.len());
            if next_used > self.max_bytes {
                return Err(PosixError::Enospc);
            }
            self.used_bytes.store(next_used, Ordering::Relaxed);
            guard.inodes.insert(existing_id, Arc::from(bytes));
        } else {
            let cur_used = self.used_bytes.load(Ordering::Relaxed);
            let next_used = cur_used.saturating_add(bytes.len());
            if next_used > self.max_bytes {
                return Err(PosixError::Enospc);
            }
            self.used_bytes.store(next_used, Ordering::Relaxed);
            let inode = self.alloc_inode(&mut guard, Arc::from(bytes));
            guard.files.insert(p, inode);
        }
        Ok(())
    }

    /// Reads the entire contents of `path`.
    ///
    /// # Errors
    /// Returns [`PosixError`] if path normalization fails, `raw` names a directory, or no file
    /// exists at `raw`.
    pub fn read_all(&self, raw: &Path) -> Result<Vec<u8>, PosixError> {
        self.read_all_bounded(raw, usize::MAX)
    }

    fn read_all_bounded(&self, raw: &Path, max_bytes: usize) -> Result<Vec<u8>, PosixError> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p = Self::normalize_against(&guard.cwd, raw)?;
        if guard.dirs.contains(&p) {
            return Err(PosixError::Eisdir);
        }
        let inode = guard.files.get(&p).ok_or(PosixError::Enoent)?;
        let bytes = guard.inodes.get(&inode.id).ok_or(PosixError::Enoent)?;
        if bytes.len() > max_bytes {
            return Err(PosixError::Enomem);
        }
        Ok(bytes.to_vec())
    }

    /// Atomically opens or creates a file object under the namespace write lock,
    /// ensuring `exclusive` creation cannot race with absence checks.
    fn open_handle(&self, raw: &Path, modes: CoreOpenModes) -> Result<Arc<MemFsInode>, PosixError> {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p = Self::normalize_against(&guard.cwd, raw)?;
        if guard.dirs.contains(&p) {
            return Err(PosixError::Eisdir);
        }
        if modes.write {
            if let Some(existing) = guard.files.get(&p).cloned() {
                if modes.exclusive {
                    return Err(PosixError::Eexist);
                }
                if !modes.read && !modes.append {
                    let old_len = guard.inodes.get(&existing.id).map_or(0, |b| b.len());
                    if old_len > 0 {
                        let cur_used = self.used_bytes.load(Ordering::Relaxed);
                        self.used_bytes
                            .store(cur_used.saturating_sub(old_len), Ordering::Relaxed);
                        guard.inodes.insert(existing.id, Arc::from(&[][..]));
                    }
                }
                Ok(existing)
            } else {
                if let Some(parent) = p.parent()
                    && !guard.dirs.contains(parent)
                {
                    return Err(PosixError::Enoent);
                }
                let inode = self.alloc_inode(&mut guard, Arc::from(&[][..]));
                guard.files.insert(p, Arc::clone(&inode));
                Ok(inode)
            }
        } else {
            guard.files.get(&p).cloned().ok_or(PosixError::Enoent)
        }
    }

    fn read_inode(&self, inode: &MemFsInode) -> Result<Arc<[u8]>, PosixError> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .inodes
            .get(&inode.id)
            .cloned()
            .ok_or(PosixError::Enoent)
    }

    fn mutate_inode_at(
        &self,
        inode: &MemFsInode,
        offset: u64,
        data: &[u8],
        append: bool,
    ) -> Result<u64, PosixError> {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let existing = guard
            .inodes
            .get(&inode.id)
            .cloned()
            .ok_or(PosixError::Enoent)?;
        let start = if append {
            existing.len()
        } else {
            usize::try_from(offset).map_err(|_| PosixError::Enospc)?
        };
        let end = start.checked_add(data.len()).ok_or(PosixError::Enospc)?;
        let new_len = existing.len().max(end);
        let cur_used = self.used_bytes.load(Ordering::Relaxed);
        let next_used = cur_used
            .saturating_sub(existing.len())
            .saturating_add(new_len);
        if next_used > self.max_bytes {
            return Err(PosixError::Enospc);
        }
        let mut buf = vec![0u8; new_len];
        buf[..existing.len()].copy_from_slice(&existing);
        buf[start..end].copy_from_slice(data);
        self.used_bytes.store(next_used, Ordering::Relaxed);
        guard.inodes.insert(inode.id, Arc::from(buf));
        Ok(end as u64)
    }

    fn truncate_inode(&self, inode: &MemFsInode, new_len_u64: u64) -> Result<(), PosixError> {
        let new_len = usize::try_from(new_len_u64).map_err(|_| PosixError::Enospc)?;
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let existing = guard
            .inodes
            .get(&inode.id)
            .cloned()
            .ok_or(PosixError::Enoent)?;
        let cur_used = self.used_bytes.load(Ordering::Relaxed);
        let next_used = cur_used
            .saturating_sub(existing.len())
            .saturating_add(new_len);
        if next_used > self.max_bytes {
            return Err(PosixError::Enospc);
        }
        let mut buf = vec![0u8; new_len];
        let copy = existing.len().min(new_len);
        buf[..copy].copy_from_slice(&existing[..copy]);
        self.used_bytes.store(next_used, Ordering::Relaxed);
        guard.inodes.insert(inode.id, Arc::from(buf));
        Ok(())
    }

    fn stat_inode(&self, inode: &MemFsInode) -> Result<FileInfo, PosixError> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bytes = guard.inodes.get(&inode.id).ok_or(PosixError::Enoent)?;
        let linked = guard.files.values().any(|entry| entry.id == inode.id);
        let mut info = virtual_file_info(bytes.len() as u64, false, 0o100644);
        info.access = Some(Access::ReadWrite);
        info.links = Some(u32::from(linked));
        Ok(info)
    }

    /// Creates a directory at `raw`.
    ///
    /// # Errors
    /// Returns [`PosixError`] if path normalization fails, `raw` already exists, or its parent
    /// directory is missing.
    pub fn make_dir(&self, raw: &Path) -> Result<(), PosixError> {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p = Self::normalize_against(&guard.cwd, raw)?;
        if guard.dirs.contains(&p) || guard.files.contains_key(&p) {
            return Err(PosixError::Eexist);
        }
        if let Some(parent) = p.parent()
            && !guard.dirs.contains(parent)
        {
            return Err(PosixError::Enoent);
        }
        guard.dirs.insert(p);
        Ok(())
    }

    /// Deletes an empty directory at `raw`.
    ///
    /// # Errors
    /// Returns [`PosixError`] if path normalization fails, `raw` is `"/"`, not a directory,
    /// missing, or non-empty.
    pub fn del_dir(&self, raw: &Path) -> Result<(), PosixError> {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p = Self::normalize_against(&guard.cwd, raw)?;
        if p == Path::new("/") {
            return Err(PosixError::Eacces);
        }
        if guard.files.contains_key(&p) {
            return Err(PosixError::Enotdir);
        }
        if !guard.dirs.contains(&p) {
            return Err(PosixError::Enoent);
        }
        let non_empty = guard.files.keys().any(|k| k.parent() == Some(p.as_path()))
            || guard
                .dirs
                .iter()
                .any(|d| d != &p && d.parent() == Some(p.as_path()));
        if non_empty {
            return Err(PosixError::Eexist);
        }
        guard.dirs.remove(&p);
        Ok(())
    }

    /// Deletes a file at `raw`.
    ///
    /// # Errors
    /// Returns [`PosixError`] if path normalization fails, `raw` names a directory, or no file
    /// exists at `raw`.
    pub fn delete(&self, raw: &Path) -> Result<(), PosixError> {
        let removed = {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let p = Self::normalize_against(&guard.cwd, raw)?;
            if guard.dirs.contains(&p) {
                return Err(PosixError::Eperm);
            }
            let Some(old) = guard.files.remove(&p) else {
                return Err(PosixError::Enoent);
            };
            old
        };
        // Drop outside `self.inner` so `MemFsInode::drop` can safely reclaim
        // the inode payload if this was the last reference.
        drop(removed);
        Ok(())
    }

    /// Renames `src` to `dst`.
    ///
    /// Resolves both operands against a single working-directory snapshot under
    /// the namespace write lock and refuses to publish a file over an existing
    /// directory (`PosixError::Eisdir`).
    ///
    /// # Errors
    /// Returns [`PosixError`] if path normalization fails, `src` is missing,
    /// `dst` is an existing directory, or `dst`'s parent directory does not
    /// exist.
    pub fn rename(&self, src_raw: &Path, dst_raw: &Path) -> Result<(), PosixError> {
        self.rename_attributed(src_raw, dst_raw)
            .map_err(|(err, _)| err)
    }

    /// [`Self::rename`], also naming the operand a failure belongs to.
    fn rename_attributed<'p>(
        &self,
        src_raw: &'p Path,
        dst_raw: &'p Path,
    ) -> Result<(), (PosixError, &'p Path)> {
        let replaced = {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let src = Self::normalize_against(&guard.cwd, src_raw).map_err(|e| (e, src_raw))?;
            let dst = Self::normalize_against(&guard.cwd, dst_raw).map_err(|e| (e, dst_raw))?;
            if !guard.files.contains_key(&src) {
                return Err((PosixError::Enoent, src_raw));
            }
            if guard.dirs.contains(&dst) {
                return Err((PosixError::Eisdir, dst_raw));
            }
            if let Some(parent) = dst.parent()
                && !guard.dirs.contains(parent)
            {
                return Err((PosixError::Enoent, dst_raw));
            }
            if src == dst {
                return Ok(());
            }
            let Some(inode) = guard.files.remove(&src) else {
                return Err((PosixError::Enoent, src_raw));
            };
            guard.files.insert(dst, inode)
        };
        // Drop any displaced inode outside `self.inner`.
        drop(replaced);
        Ok(())
    }

    fn stat(&self, raw: &Path) -> Result<FileInfo, PosixError> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p = Self::normalize_against(&guard.cwd, raw)?;
        if guard.dirs.contains(&p) {
            return Ok(virtual_file_info(0, true, 0o040755));
        }
        if let Some(inode) = guard.files.get(&p)
            && let Some(bytes) = guard.inodes.get(&inode.id)
        {
            let mut info = virtual_file_info(bytes.len() as u64, false, 0o100644);
            info.access = Some(Access::ReadWrite);
            return Ok(info);
        }
        Err(PosixError::Enoent)
    }

    fn list_dir(&self, raw: &Path) -> Result<Vec<Vec<u8>>, PosixError> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p = Self::normalize_against(&guard.cwd, raw)?;
        if guard.files.contains_key(&p) {
            return Err(PosixError::Enotdir);
        }
        if !guard.dirs.contains(&p) {
            return Err(PosixError::Enoent);
        }
        // One entry past the reply limit tells the caller the listing is too long.
        let mut names = Vec::new();
        for k in guard.files.keys().chain(guard.dirs.iter()) {
            if names.len() > MAX_FILE_LIST_ELEMS {
                break;
            }
            if k != &p
                && k.parent() == Some(p.as_path())
                && let Some(name) = k.file_name()
            {
                #[cfg(unix)]
                names.push(name.as_bytes().to_vec());
                #[cfg(not(unix))]
                names.push(name.to_string_lossy().into_owned().into_bytes());
            }
        }
        names.sort();
        names.dedup();
        Ok(names)
    }

    fn cwd(&self) -> PathBuf {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cwd
            .clone()
    }

    fn set_cwd(&self, raw: &Path) -> Result<(), PosixError> {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p = Self::normalize_against(&guard.cwd, raw)?;
        if guard.files.contains_key(&p) {
            return Err(PosixError::Enotdir);
        }
        if !guard.dirs.contains(&p) {
            return Err(PosixError::Enoent);
        }
        guard.cwd = p;
        Ok(())
    }
}

/// Capability policy governing filesystem operations on [`CoreFileRegistry`].
#[derive(Clone, Default)]
pub enum CoreVfsPolicy {
    /// Unrestricted host OS filesystem access (`VmProfile::TrustedNode` default).
    ///
    /// The working directory is the OS process's own: `file:set_cwd/1` changes
    /// it for every VM in the process that uses this policy.
    #[default]
    HostUnrestricted,
    /// Deny all filesystem operations (`eacces` + optional audit callback).
    DenyAll {
        /// Optional audit callback invoked on denied VFS operations.
        audit: Option<VfsAuditCallback>,
    },
    /// Read-only access strictly to embedded virtual bundle paths; all host paths and mutations fail with `eacces`.
    ReadOnlyBundle {
        /// Optional audit callback invoked on denied VFS operations.
        audit: Option<VfsAuditCallback>,
    },
    /// Bounded in-memory virtual filesystem (`max_bytes`, returning `enospc` when full) plus optional embedded bundle reads.
    BoundedMemFs {
        /// Shared bounded in-memory filesystem.
        fs: Arc<BoundedMemFs>,
        /// Whether read-only embedded OTP/app bundle paths remain visible.
        allow_bundle_reads: bool,
        /// Optional audit callback invoked on denied VFS operations.
        audit: Option<VfsAuditCallback>,
    },
    /// Host directory capability confining all paths strictly inside `canonical_root` (`..` and symlink escape rejected with `eacces`).
    PreopenDir {
        /// Canonicalized host directory root.
        canonical_root: PathBuf,
        /// When `true`, all mutating operations fail with `eacces`.
        read_only: bool,
        /// Optional audit callback invoked on denied VFS operations.
        audit: Option<VfsAuditCallback>,
    },
}

impl core::fmt::Debug for CoreVfsPolicy {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::HostUnrestricted => f.write_str("HostUnrestricted"),
            Self::DenyAll { .. } => f.write_str("DenyAll"),
            Self::ReadOnlyBundle { .. } => f.write_str("ReadOnlyBundle"),
            Self::BoundedMemFs {
                fs,
                allow_bundle_reads,
                ..
            } => f
                .debug_struct("BoundedMemFs")
                .field("fs", fs)
                .field("allow_bundle_reads", allow_bundle_reads)
                .finish(),
            Self::PreopenDir {
                canonical_root,
                read_only,
                ..
            } => f
                .debug_struct("PreopenDir")
                .field("canonical_root", canonical_root)
                .field("read_only", read_only)
                .finish(),
        }
    }
}

/// Underlying storage of an open [`CoreFileResource`].
enum CoreFileBacking {
    /// Host OS file descriptor.
    Host(File),
    /// Shared immutable bytes from an embedded runtime or application archive.
    Immutable(std::io::Cursor<Arc<[u8]>>),
    /// Open handle referencing a stable file object inside a [`BoundedMemFs`].
    MemFs {
        fs: Arc<BoundedMemFs>,
        inode: Arc<MemFsInode>,
        cursor: u64,
        append: bool,
    },
}

/// Safe open-file handle stored in [`SharedColdResourceTable`].
pub struct CoreFileResource {
    inner: Mutex<Option<CoreFileBacking>>,
    closed: AtomicBool,
    owner_pid: RawWord,
    open_count: Arc<AtomicU64>,
    owners: Arc<Mutex<HashMap<u64, Vec<ColdHandleId>>>>,
    handle_id: OnceLock<ColdHandleId>,
    read_access: bool,
    write_access: bool,
    /// True when the backing OS descriptor was verified to be a regular file
    /// (`S_ISREG`) at open time. Read-only regular files close inline without
    /// a dirty I/O pool round-trip; writable files, FIFOs, devices, and unknown
    /// fds continue closing on the dirty I/O pool.
    is_regular: bool,
    /// Set once the kernel refuses a transfer that must not wait (a
    /// filesystem or device without `RWF_NOWAIT`), so later transfers go
    /// straight to the dirty I/O pool.
    waits_always: AtomicBool,
    /// Per-instance I/O statistics.
    pub counters: CoreFileCounters,
}

impl CoreFileResource {
    fn new(
        backing: CoreFileBacking,
        owner_pid: RawWord,
        open_count: Arc<AtomicU64>,
        owners: Arc<Mutex<HashMap<u64, Vec<ColdHandleId>>>>,
        read_access: bool,
        write_access: bool,
        is_regular: bool,
    ) -> Self {
        Self {
            inner: Mutex::new(Some(backing)),
            closed: AtomicBool::new(false),
            owner_pid,
            open_count,
            owners,
            handle_id: OnceLock::new(),
            read_access,
            write_access,
            is_regular,
            waits_always: AtomicBool::new(false),
            counters: CoreFileCounters::default(),
        }
    }

    fn is_host_backing(&self) -> bool {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        matches!(guard.as_ref(), Some(CoreFileBacking::Host(_)))
    }

    /// Returns the owning process PID recorded when the file was opened.
    #[must_use]
    pub const fn owner_pid(&self) -> RawWord {
        self.owner_pid
    }

    /// Returns a consistent snapshot of this handle's counters.
    #[must_use]
    pub fn snapshot_counters(&self) -> CoreFileCountersSnapshot {
        CoreFileCountersSnapshot {
            read_ops: self.counters.read_ops.load(Ordering::Relaxed),
            write_ops: self.counters.write_ops.load(Ordering::Relaxed),
            bytes_read: self.counters.bytes_read.load(Ordering::Relaxed),
            bytes_written: self.counters.bytes_written.load(Ordering::Relaxed),
        }
    }

    fn decrement_open_once(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let _ = self
                .open_count
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_sub(1))
                });
        }
    }

    fn detach_from_owner_index(&self) {
        if self.owner_pid == RawWord::NIL {
            return;
        }
        let Some(&id) = self.handle_id.get() else {
            return;
        };
        let mut owners = self
            .owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(list) = owners.get_mut(&self.owner_pid.0) {
            list.retain(|&h| h != id);
            if list.is_empty() {
                owners.remove(&self.owner_pid.0);
            }
        }
    }

    /// Closes the underlying OS `File` outside the mutex guard (Guardrail #11).
    pub fn close_file(&self) -> bool {
        self.take_backing().is_some()
    }

    /// Closes the handle, handing its backing to the caller to release.
    fn take_backing(&self) -> Option<CoreFileBacking> {
        let taken = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.decrement_open_once();
        taken
    }
}

impl Drop for CoreFileResource {
    fn drop(&mut self) {
        self.detach_from_owner_index();
        self.decrement_open_once();
        let taken = self
            .inner
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        drop(taken);
    }
}

/// Callback deciding whether `path` lives inside an embedded virtual archive root.
pub type CoreVirtualFsOwnsFn = Arc<dyn Fn(&Path) -> bool + Send + Sync>;
/// Callback reading file bytes from an embedded, primary, or `.ez` virtual archive.
pub type CoreVirtualFsReadFn = Arc<dyn Fn(&Path) -> Option<Vec<u8>> + Send + Sync>;
/// Callback returning `(size, is_dir, mode)` for an embedded virtual entry.
pub type CoreVirtualFsStatFn = Arc<dyn Fn(&Path) -> Option<(u64, bool, u32)> + Send + Sync>;
/// Callback listing virtual directory entries.
pub type CoreVirtualFsListDirFn = Arc<dyn Fn(&Path) -> Option<Option<Vec<String>>> + Send + Sync>;
/// Callback providing virtual entries in a host directory.
pub type CoreVirtualFsSupplementalDirFn = Arc<dyn Fn(&Path) -> Vec<String> + Send + Sync>;
/// Callback materializing a virtual file to a read-only on-disk path for `open/2`.
pub type CoreVirtualFsMaterializeFn =
    Arc<dyn Fn(&Path) -> std::io::Result<Option<PathBuf>> + Send + Sync>;

/// Virtual archive filesystem hooks bound onto [`CoreFileRegistry`] so `prim_file` and
/// `erl_prim_loader` transparently read embedded OTP, Elixir, `.ez`, and application archives.
#[derive(Clone, Default)]
pub struct CoreVirtualFsHooks {
    /// Returns `true` when `path` lives inside an embedded virtual archive root.
    pub owns: Option<CoreVirtualFsOwnsFn>,
    /// Reads file bytes from an embedded, primary, or `.ez` virtual archive.
    pub read_file: Option<CoreVirtualFsReadFn>,
    /// Returns `(size, is_dir, mode)` for an embedded virtual entry.
    pub stat_file: Option<CoreVirtualFsStatFn>,
    /// Lists directory entries (`Some(Some(entries))` for virtual dir, `Some(None)` for missing virtual path, `None` for host path).
    pub list_dir: Option<CoreVirtualFsListDirFn>,
    /// Supplies embedded entries to include in a host directory listing.
    pub supplemental_dir_entries: Option<CoreVirtualFsSupplementalDirFn>,
    /// Materializes a virtual file to a read-only on-disk path for `open/2`.
    pub materialize_file: Option<CoreVirtualFsMaterializeFn>,
}

#[derive(Clone)]
struct VfsState {
    policy: CoreVfsPolicy,
    #[cfg(unix)]
    preopen_root: Option<Arc<OwnedFd>>,
}

struct PreopenRoot<'a> {
    #[cfg(unix)]
    fd: &'a OwnedFd,
    canonical_root: &'a Path,
}

impl VfsState {
    /// Runs a `PreopenDir` operation against the owned Unix root descriptor
    /// (or canonical path fallback on non-Unix), enforcing `read_only`,
    /// failing closed if no root descriptor is open, and invoking `audit` on
    /// any `Eacces` denial.
    fn run_preopen<T>(
        &self,
        op: &str,
        audit_path: &Path,
        requires_write: bool,
        f: impl FnOnce(PreopenRoot<'_>) -> Result<T, PosixError>,
    ) -> Result<T, PosixError> {
        self.run_preopen_attributed(op, audit_path, requires_write, |root| {
            f(root).map_err(|err| (err, audit_path))
        })
    }

    /// [`Self::run_preopen`] for an operation over several paths that names
    /// the one it refused; `audit_path` is audited for denials of the whole
    /// operation (a read-only root or no root descriptor).
    fn run_preopen_attributed<'p, T>(
        &self,
        op: &str,
        audit_path: &'p Path,
        requires_write: bool,
        f: impl FnOnce(PreopenRoot<'_>) -> Result<T, (PosixError, &'p Path)>,
    ) -> Result<T, PosixError> {
        let CoreVfsPolicy::PreopenDir {
            canonical_root,
            read_only,
            audit,
        } = &self.policy
        else {
            return Err(PosixError::Eacces);
        };
        let res = if requires_write && *read_only {
            Err((PosixError::Eacces, audit_path))
        } else {
            #[cfg(unix)]
            let res = match self.preopen_root.as_deref() {
                Some(fd) => f(PreopenRoot { fd, canonical_root }),
                None => Err((PosixError::Eacces, audit_path)),
            };
            #[cfg(not(unix))]
            let res = f(PreopenRoot { canonical_root });
            res
        };
        res.map_err(|(err, path)| {
            if err == PosixError::Eacces
                && let Some(cb) = audit
            {
                cb(op, path);
            }
            err
        })
    }
}

/// File handle registry backed by [`SharedColdResourceTable`].
pub struct CoreFileRegistry {
    table: SharedColdResourceTable,
    open_count: Arc<AtomicU64>,
    total_opened: AtomicU64,
    owners: Arc<Mutex<HashMap<u64, Vec<ColdHandleId>>>>,
    virtual_fs: RwLock<CoreVirtualFsHooks>,
    vfs_state: RwLock<VfsState>,
    /// What each `-configfd` descriptor held, by descriptor number.
    configfd_replays: OnceLock<HashMap<i32, Arc<[u8]>>>,
}

impl CoreFileRegistry {
    /// Creates an empty [`CoreFileRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            table: SharedColdResourceTable::new(),
            open_count: Arc::new(AtomicU64::new(0)),
            total_opened: AtomicU64::new(0),
            owners: Arc::new(Mutex::new(HashMap::new())),
            virtual_fs: RwLock::new(CoreVirtualFsHooks::default()),
            vfs_state: RwLock::new(VfsState {
                policy: CoreVfsPolicy::HostUnrestricted,
                #[cfg(unix)]
                preopen_root: None,
            }),
            configfd_replays: OnceLock::new(),
        }
    }

    /// Serves `prim_file:file_desc_to_ref/2` for each descriptor number from
    /// its bytes instead of the process's descriptor table.
    ///
    /// The launcher reads and closes a `-configfd` descriptor before OTP's
    /// `application_controller` asks for it, so the number may since name
    /// another file. Every open reads the bytes from their start.
    ///
    /// # Panics
    ///
    /// When called a second time.
    pub fn bind_configfd_replay(&self, replays: impl IntoIterator<Item = (i32, Arc<[u8]>)>) {
        self.configfd_replays
            .set(replays.into_iter().collect())
            .expect("-configfd contents are bound once per VM");
    }

    fn open_configfd_replay(&self, descriptor: i32) -> Option<CoreFileBacking> {
        let bytes = self.configfd_replays.get()?.get(&descriptor)?;
        Some(CoreFileBacking::Immutable(std::io::Cursor::new(
            Arc::clone(bytes),
        )))
    }

    /// Configures the [`CoreVfsPolicy`] enforced by this file registry.
    ///
    /// When installing [`CoreVfsPolicy::PreopenDir`] on Unix, opens and retains
    /// an owned directory descriptor for `canonical_root` so every subsequent
    /// confined operation executes against that capability root via `*at`
    /// syscalls rather than host pathnames.
    ///
    /// # Errors
    ///
    /// Returns the open error when a [`CoreVfsPolicy::PreopenDir`] root cannot
    /// be opened as a directory; the previous policy stays in force.
    pub fn set_vfs_policy(&self, policy: CoreVfsPolicy) -> std::io::Result<()> {
        #[cfg(unix)]
        let preopen_root = match &policy {
            CoreVfsPolicy::PreopenDir { canonical_root, .. } => Some(Arc::new(rustix::fs::open(
                canonical_root,
                rustix::fs::OFlags::RDONLY
                    | rustix::fs::OFlags::DIRECTORY
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )?)),
            _ => None,
        };
        *self
            .vfs_state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = VfsState {
            policy,
            #[cfg(unix)]
            preopen_root,
        };
        Ok(())
    }

    /// Returns a clone of this registry's [`CoreVfsPolicy`].
    #[must_use]
    pub fn vfs_policy(&self) -> CoreVfsPolicy {
        self.vfs_state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .policy
            .clone()
    }

    fn vfs_state(&self) -> VfsState {
        self.vfs_state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Installs virtual archive hooks for embedded OTP/Elixir/application archives.
    pub fn set_virtual_fs(&self, hooks: CoreVirtualFsHooks) {
        *self
            .virtual_fs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = hooks;
    }

    fn virtual_hooks(&self) -> CoreVirtualFsHooks {
        self.virtual_fs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the backing [`SharedColdResourceTable`].
    #[must_use]
    pub fn cold_table(&self) -> &SharedColdResourceTable {
        &self.table
    }

    /// Returns the number of currently registered open handles.
    #[must_use]
    pub fn open_handle_count(&self) -> u64 {
        self.open_count.load(Ordering::Relaxed)
    }

    /// Returns cumulative opened handles.
    #[must_use]
    pub fn total_opened_count(&self) -> u64 {
        self.total_opened.load(Ordering::Relaxed)
    }

    fn insert_file(
        &self,
        file: File,
        owner_pid: RawWord,
        read_access: bool,
        write_access: bool,
    ) -> ColdRef {
        self.insert_backing(
            CoreFileBacking::Host(file),
            owner_pid,
            read_access,
            write_access,
        )
    }

    fn insert_backing(
        &self,
        backing: CoreFileBacking,
        owner_pid: RawWord,
        read_access: bool,
        write_access: bool,
    ) -> ColdRef {
        self.insert_backing_with_kind(backing, owner_pid, read_access, write_access, false)
    }

    fn insert_backing_with_kind(
        &self,
        backing: CoreFileBacking,
        owner_pid: RawWord,
        read_access: bool,
        write_access: bool,
        is_regular: bool,
    ) -> ColdRef {
        self.open_count.fetch_add(1, Ordering::Relaxed);
        self.total_opened.fetch_add(1, Ordering::Relaxed);
        let cold = self
            .table
            .alloc_resource_immediate_drop(CoreFileResource::new(
                backing,
                owner_pid,
                Arc::clone(&self.open_count),
                Arc::clone(&self.owners),
                read_access,
                write_access,
                is_regular,
            ));
        if let Some(res) = self.get_file(cold.id()) {
            let _ = res.handle_id.set(cold.id());
        }
        if owner_pid != RawWord::NIL {
            let mut owners = self
                .owners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            owners.entry(owner_pid.0).or_default().push(cold.id());
        }
        cold
    }

    /// Duplicates the descriptor of the open host file `id` names, for a socket
    /// `sendfile`. Returns `None` for closed or non-host backings; prefer
    /// [`Self::duplicate_sendfile_source`] so immutable archive files transfer too.
    #[must_use]
    pub fn duplicate_descriptor(&self, id: ColdHandleId) -> Option<std::os::fd::OwnedFd> {
        let file = self.get_file(id)?;
        let guard = file
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.as_ref()? {
            CoreFileBacking::Host(f) => f.try_clone().ok().map(std::os::fd::OwnedFd::from),
            CoreFileBacking::Immutable(_) | CoreFileBacking::MemFs { .. } => None,
        }
    }

    /// Selects a [`dreamvm_resources::SendfileSource`] for the open file `id`
    /// names: either a duplicated OS file descriptor or cloned shared immutable
    /// archive bytes. Both survive closing the original file handle.
    #[must_use]
    pub fn duplicate_sendfile_source(
        &self,
        id: ColdHandleId,
    ) -> Option<dreamvm_resources::SendfileSource> {
        let file = self.get_file(id)?;
        let guard = file
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.as_ref()? {
            #[cfg(unix)]
            CoreFileBacking::Host(f) => f.try_clone().ok().map(|dup| {
                dreamvm_resources::SendfileSource::OsFd(std::os::fd::OwnedFd::from(dup))
            }),
            #[cfg(not(unix))]
            CoreFileBacking::Host(_) => None,
            CoreFileBacking::Immutable(cursor) => Some(
                dreamvm_resources::SendfileSource::ImmutableBytes(Arc::clone(cursor.get_ref())),
            ),
            CoreFileBacking::MemFs { fs, inode, .. } => fs
                .read_inode(inode)
                .ok()
                .map(dreamvm_resources::SendfileSource::ImmutableBytes),
        }
    }

    fn get_file(&self, id: ColdHandleId) -> Option<Arc<CoreFileResource>> {
        if id.kind != ColdKind::Resource {
            return None;
        }
        self.table
            .get_resource_arc::<CoreFileResource>(id.slot_idx, id.generation)
            .map(|r| Arc::clone(r.as_arc()))
    }

    fn retire_file(&self, id: ColdHandleId) {
        let mut owner_pid = RawWord::NIL;
        if let Some(arc) = self.get_file(id) {
            owner_pid = arc.owner_pid;
            arc.close_file();
        }
        if owner_pid != RawWord::NIL {
            let mut owners = self
                .owners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(list) = owners.get_mut(&owner_pid.0) {
                list.retain(|&h| h != id);
                if list.is_empty() {
                    owners.remove(&owner_pid.0);
                }
            }
        }
        self.table.retire_handle(id);
        self.table.drain_finalizers();
    }

    /// Closes and retires all open file handles owned by `dead_pid` on process exit.
    ///
    /// Releases `self.owners` before closing OS file descriptors (`Guardrail #11`).
    pub fn on_process_exit(&self, dead_pid: RawWord) -> usize {
        if dead_pid == RawWord::NIL {
            return 0;
        }
        let ids = {
            let mut owners = self
                .owners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            owners.remove(&dead_pid.0).unwrap_or_default()
        };
        if ids.is_empty() {
            return 0;
        }
        let mut closed_count = 0usize;
        for id in ids {
            if let Some(arc) = self.get_file(id) {
                arc.close_file();
            }
            if self.table.retire_handle(id) {
                closed_count += 1;
            }
        }
        self.table.drain_finalizers();
        closed_count
    }
}

impl Default for CoreFileRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Immediate & term helpers
// ---------------------------------------------------------------------------

#[inline(always)]
fn is_immediate_word(w: RawWord) -> bool {
    (w.0 & TAG_MASK) == TAG_SMALL || (w.0 & 0b110) == 0
}

fn atom_eq(atoms: &AtomTable, w: RawWord, expected: &str) -> bool {
    let Some(idx) = (if is_immediate_word(w) {
        w.as_atom()
    } else {
        None
    }) else {
        return false;
    };
    atoms.with_read_slice(|slice| {
        slice
            .get(idx as usize)
            .is_some_and(|a| a.as_str() == expected)
    })
}

fn atom_name_owned(atoms: &AtomTable, w: RawWord) -> Option<String> {
    let idx = if is_immediate_word(w) {
        w.as_atom()?
    } else {
        return None;
    };
    atoms.with_read_slice(|slice| slice.get(idx as usize).map(|a| a.as_str().to_owned()))
}

/// A size or offset as an OTP file NIF reads it: badarg for a term that is not a
/// number, and `{error, einval}` for one `enif_get_int64` refuses (a float or a
/// bignum) or a negative one (`read_nif_impl`, `pread_nif_impl`).
fn nif_nonneg_int64<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    w: RawWord,
) -> Result<u64, BifRet<'call>> {
    if let Some(v) = read_int_i64(&ctx.heap, w) {
        return u64::try_from(v).map_err(|_| alloc_error_atom(ctx, atoms, "einval"));
    }
    let is_number = ctx
        .heap
        .object_tail(w, TAG_BOXED)
        .and_then(|t| t.first())
        .is_some_and(|h| matches!(h.0 & HDR_SUBTAG_MASK, HDR_FLOAT | HDR_BIG_INT));
    Err(if is_number {
        alloc_error_atom(ctx, atoms, "einval")
    } else {
        BifRet::err(BifErr::BadArg)
    })
}

/// The `Offset, Length` pair of `allocate_nif` and `advise_nif`: a non-number
/// in either place raises badarg before any `{error, einval}` for a float, an
/// out-of-range integer, or a negative value, as `allocate_nif_impl` and
/// `advise_nif_impl` check.
fn nif_offset_and_length<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    off_w: RawWord,
    len_w: RawWord,
) -> Result<(u64, u64), BifRet<'call>> {
    let off = nif_nonneg_int64(ctx, atoms, off_w);
    let len = nif_nonneg_int64(ctx, atoms, len_w);
    match (off, len) {
        (Ok(off), Ok(len)) => Ok((off, len)),
        (Err(badarg), _) if badarg.is_err() => Err(badarg),
        (_, Err(badarg)) if badarg.is_err() => Err(badarg),
        (Err(einval), _) | (_, Err(einval)) => Err(einval),
    }
}

/// Preallocate `len` bytes at `off` as OTP's Unix `efile_allocate` does:
/// `fallocate`, then `posix_fallocate` if that fails (the C library can
/// emulate it where the filesystem cannot), each retried on `EINTR`.
#[cfg(target_os = "linux")]
fn allocate_host_file(file: &File, off: u64, len: u64) -> Result<(), rustix::io::Errno> {
    let fallocate = loop {
        match rustix::fs::fallocate(file, rustix::fs::FallocateFlags::empty(), off, len) {
            Err(rustix::io::Errno::INTR) => {}
            done => break done,
        }
    };
    fallocate.or_else(|_| {
        let (Ok(off), Ok(len)) = (libc::off_t::try_from(off), libc::off_t::try_from(len)) else {
            return Err(rustix::io::Errno::FBIG);
        };
        loop {
            match nix::fcntl::posix_fallocate(file, off, len) {
                Err(nix::errno::Errno::EINTR) => {}
                done => {
                    break done.map_err(|e| rustix::io::Errno::from_raw_os_error(e as i32));
                }
            }
        }
    })
}

fn read_int_i64(heap: &HeapMut<'_>, w: RawWord) -> Option<i64> {
    if is_immediate_word(w) {
        return w.as_small();
    }
    to_i64_in_heap(heap, w)
}

fn read_tuple<'a>(heap: &'a HeapMut<'a>, w: RawWord) -> Option<&'a [RawWord]> {
    if w.0 == RawWord::EMPTY_TUPLE.0 {
        return Some(&[]);
    }
    let tail = heap.object_tail(w, TAG_TUPLE)?;
    let hdr = tail.first()?;
    if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return None;
    }
    let arity = RawWord::header_payload(hdr.0);
    tail.get(1..1 + arity)
}

fn alloc_list_words(ctx: &mut BifCtx<'_>, elems: &[RawWord]) -> RawWord {
    let mut list = RawWord::NIL;
    for &item in elems.iter().rev() {
        let head_b = ctx.brand_raw(item);
        let tail_b = ctx.brand_raw(list);
        list = ctx.cons(head_b, tail_b).raw(BIF_RAW);
    }
    list
}

fn alloc_charlist(ctx: &mut BifCtx<'_>, bytes: &[u8]) -> Result<RawWord, BifErr> {
    if bytes.len() > MAX_FILE_LIST_ELEMS {
        return Err(BifErr::SystemLimit);
    }
    let mut list = RawWord::NIL;
    for &b in bytes.iter().rev() {
        let ch = ctx.brand_raw(RawWord::small(i64::from(b)));
        let tail = ctx.brand_raw(list);
        list = ctx.cons(ch, tail).raw(BIF_RAW);
    }
    Ok(list)
}

fn alloc_utf8_charlist(ctx: &mut BifCtx<'_>, s: &str) -> Result<RawWord, BifErr> {
    // Count at most one past the limit, so an oversized name is refused before any
    // of it is staged or consed.
    if s.chars().take(MAX_FILE_LIST_ELEMS + 1).count() > MAX_FILE_LIST_ELEMS {
        return Err(BifErr::SystemLimit);
    }
    let mut list = RawWord::NIL;
    for ch in s.chars().rev() {
        let cw = ctx.brand_raw(RawWord::small(i64::from(u32::from(ch))));
        let tail = ctx.brand_raw(list);
        list = ctx.cons(cw, tail).raw(BIF_RAW);
    }
    Ok(list)
}

fn alloc_codepoint_list(ctx: &mut BifCtx<'_>, chars: &[u32]) -> Result<RawWord, BifErr> {
    if chars.len() > MAX_FILE_LIST_ELEMS {
        return Err(BifErr::SystemLimit);
    }
    let mut list = RawWord::NIL;
    for &ch in chars.iter().rev() {
        let cw = ctx.brand_raw(RawWord::small(i64::from(ch)));
        let tail = ctx.brand_raw(list);
        list = ctx.cons(cw, tail).raw(BIF_RAW);
    }
    Ok(list)
}

/// Decodes native filename bytes as `prim_file:internal_native2name/1` does:
/// a charlist, or, when names are UTF-8 and `bytes` is not, the tuple
/// `{error, warning | ignore | error}` naming the configured `+fnu` warning
/// mode. OTP's `prim_file` wrappers pass that tuple through unchanged.
fn native_name_term(
    ctx: &mut BifCtx<'_>,
    atoms: &AtomTable,
    bytes: &[u8],
) -> Result<RawWord, BifErr> {
    match crate::fs::encoding::resolve_native_name_encoding() {
        crate::fs::NativeNameEncoding::Latin1 => alloc_charlist(ctx, bytes),
        crate::fs::NativeNameEncoding::Utf8 => match core::str::from_utf8(bytes) {
            Ok(s) => alloc_utf8_charlist(ctx, s),
            Err(_) => {
                let mode = match crate::fs::encoding::resolve_filename_warning_mode() {
                    FilenameWarningMode::Warning => "warning",
                    FilenameWarningMode::Ignore => "ignore",
                    FilenameWarningMode::Error => "error",
                };
                let err = RawWord::atom(atoms.intern("error"));
                Ok(alloc_tuple2_raw(
                    ctx,
                    err,
                    RawWord::atom(atoms.intern(mode)),
                ))
            }
        },
    }
}

fn alloc_i64_word(heap: &mut HeapMut<'_>, v: i64) -> RawWord {
    if (SMALL_MIN..=SMALL_MAX).contains(&v) {
        RawWord::small(v)
    } else {
        from_i64(heap, v)
    }
}

fn alloc_u64_word(heap: &mut HeapMut<'_>, v: u64) -> RawWord {
    if v <= SMALL_MAX as u64 {
        RawWord::small(v as i64)
    } else {
        from_u64(heap, v)
    }
}

fn alloc_tuple2_raw(ctx: &mut BifCtx<'_>, a: RawWord, b: RawWord) -> RawWord {
    let ab = ctx.brand_raw(a);
    let bb = ctx.brand_raw(b);
    ctx.tuple2(ab, bb).raw(BIF_RAW)
}

fn alloc_tuple3_raw(ctx: &mut BifCtx<'_>, a: RawWord, b: RawWord, c: RawWord) -> RawWord {
    let vals = [ctx.brand_raw(a), ctx.brand_raw(b), ctx.brand_raw(c)];
    ctx.tuple(&vals).raw(BIF_RAW)
}

fn alloc_ok_tuple<'call>(ctx: &mut BifCtx<'call>, val: RawWord) -> BifRet<'call> {
    let ok = RawWord::atom(ATOM_OK);
    let w = alloc_tuple2_raw(ctx, ok, val);
    BifRet::ok(ctx.brand_raw(w))
}

fn alloc_error_atom<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    reason: &str,
) -> BifRet<'call> {
    let err = RawWord::atom(atoms.intern("error"));
    let r = RawWord::atom(atoms.intern(reason));
    let w = alloc_tuple2_raw(ctx, err, r);
    BifRet::ok(ctx.brand_raw(w))
}

fn alloc_posix_error<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    err: PosixError,
) -> BifRet<'call> {
    alloc_error_atom(ctx, atoms, err.to_atom_str())
}

fn alloc_binary_term<'call>(ctx: &mut BifCtx<'call>, bytes: &[u8]) -> BifRet<'call> {
    let bin = alloc_binary_raw(&mut ctx.heap, bytes);
    BifRet::ok(ctx.brand_raw(bin))
}

/// Copies a whole-byte binary, including one that starts at a bit offset
/// inside its backing binary, as OTP's `erts_get_aligned_binary_bytes` does.
fn read_bin_bytes(heap: &HeapMut<'_>, w: RawWord) -> Option<Vec<u8>> {
    let read = heap.as_turn_read();
    read_binary_any_offset_capped(&read, read.brand(w), MAX_FILE_IO_BYTES)
        .ok()?
        .map(BinView::into_vec)
}

trait HeapAsTurnRead {
    fn as_turn_read(&self) -> dreamvm_core_heap::region::TurnRead<'_, '_>;
}

impl HeapAsTurnRead for HeapMut<'_> {
    fn as_turn_read(&self) -> dreamvm_core_heap::region::TurnRead<'_, '_> {
        let ovf: &[RawWord] = self.overflow.as_ref().map_or(&[], |o| o.words.as_slice());
        dreamvm_core_heap::region::TurnRead::new([self.young, self.old, self.lit, ovf], self.bins)
    }
}

/// Decodes iodata (`binary | iolist`) up to `max_bytes` into a flat `Vec<u8>`.
fn read_iodata(ctx: &BifCtx<'_>, root: RawWord, max_bytes: usize) -> Result<Vec<u8>, BifErr> {
    read_iodata_limited(ctx, root, max_bytes, MAX_FILE_LIST_ELEMS)
}

/// [`read_iodata`] with an explicit list-cell budget.
///
/// `max_elems` bounds the list cells visited, wherever they sit, and
/// [`MAX_FILE_TERM_DEPTH`] bounds how deeply an element nests inside another
/// list. A list's own continuation is not nesting: only descending into an
/// element is, so a flat iolist of any length within `max_elems` is accepted.
fn read_iodata_limited(
    ctx: &BifCtx<'_>,
    root: RawWord,
    max_bytes: usize,
    max_elems: usize,
) -> Result<Vec<u8>, BifErr> {
    let read = ctx.heap.as_turn_read();
    if root.0 == NIL_RAW {
        return Ok(Vec::new());
    }
    if let Some(view) = read_binary_any_offset_capped(&read, read.brand(root), max_bytes)
        .map_err(BifErr::from_heap_err)?
    {
        return Ok(view.into_vec());
    }
    if ctx.as_cons(ctx.brand_raw(root)).is_none() {
        return Err(BifErr::BadArg);
    }

    let mut out = Vec::new();
    // `(word, nesting, is_tail)`: improper list tails may be `[]`, cons, or binary, NEVER an integer!
    let mut stack: Vec<(RawWord, usize, bool)> = Vec::with_capacity(16);
    stack.push((root, 0, true));
    let mut visited_cells = 0usize;

    while let Some((w, nesting, is_tail)) = stack.pop() {
        if w.0 == NIL_RAW {
            continue;
        }
        if is_immediate_word(w) {
            if !is_tail
                && let Some(n) = w.as_small()
                && (0..=255).contains(&n)
            {
                if out.len() >= max_bytes {
                    return Err(BifErr::SystemLimit);
                }
                out.push(n as u8);
                continue;
            }
            return Err(BifErr::BadArg);
        }
        if let Some((hd, tl)) = ctx.as_cons(ctx.brand_raw(w)) {
            if nesting > MAX_FILE_TERM_DEPTH || visited_cells >= max_elems {
                return Err(BifErr::SystemLimit);
            }
            visited_cells += 1;
            stack.push((tl.raw(BIF_RAW), nesting, true));
            stack.push((hd.raw(BIF_RAW), nesting + 1, false));
            continue;
        }
        let room = max_bytes.saturating_sub(out.len());
        if let Some(view) = read_binary_any_offset_capped(&read, read.brand(w), room)
            .map_err(BifErr::from_heap_err)?
        {
            out.extend_from_slice(view.as_slice());
            continue;
        }
        return Err(BifErr::BadArg);
    }
    Ok(out)
}

/// Decodes an Erlang `file:name_all()` (`native binary | charlist | deep charlist`) into OS path bytes.
///
/// Mirrors OTP 29 `prim_file:encode_path/1` (`internal_name2native/1`): bare atoms, integers,
/// tuples, interior NUL bytes, and untranslatable codepoints surface `DecodedPath::BadPath`
/// (which public `prim_file:*` wrappers translate to `{error, badarg}`).
#[derive(Debug)]
enum DecodedPath {
    Path(PathBuf),
    BadPath,
}

fn decode_codepoint_list(
    ctx: &BifCtx<'_>,
    root: RawWord,
) -> Result<(Vec<u32>, Option<Vec<u8>>), BifErr> {
    {
        let read = ctx.heap.as_turn_read();
        if let Some(view) =
            read_binary_any_offset_capped(&read, read.brand(root), MAX_FILE_PATH_BYTES)
                .map_err(BifErr::from_heap_err)?
        {
            return Ok((Vec::new(), Some(view.into_vec())));
        }
    }
    if root.0 == NIL_RAW {
        return Ok((Vec::new(), None));
    }
    if ctx.as_cons(ctx.brand_raw(root)).is_none() {
        return Err(BifErr::BadArg);
    }
    let mut cps = Vec::new();
    // `(word, nesting, is_tail)`: a list's own continuation is not nesting, only
    // descending into an element is.
    let mut stack = Vec::with_capacity(16);
    stack.push((root, 0usize, true));
    // Every cons cell visited, counting the empty and shared sublists a name's
    // characters do not: a small term that shares sublists can otherwise take
    // exponentially many visits.
    let mut visited_cells = 0usize;
    while let Some((w, nesting, is_tail)) = stack.pop() {
        if w.0 == NIL_RAW {
            continue;
        }
        if is_immediate_word(w) {
            if !is_tail
                && let Some(n) = w.as_small()
                && (0..=0x10_FFFF).contains(&n)
                && !(0xD800..=0xDFFF).contains(&n)
            {
                if cps.len() >= MAX_FILE_PATH_BYTES {
                    return Err(BifErr::SystemLimit);
                }
                cps.push(n as u32);
                continue;
            }
            return Err(BifErr::BadArg);
        }
        if let Some((hd, tl)) = ctx.as_cons(ctx.brand_raw(w)) {
            if nesting > MAX_FILE_TERM_DEPTH {
                return Err(BifErr::BadArg);
            }
            if visited_cells >= MAX_FILE_LIST_ELEMS {
                return Err(BifErr::SystemLimit);
            }
            visited_cells += 1;
            stack.push((tl.raw(BIF_RAW), nesting, true));
            stack.push((hd.raw(BIF_RAW), nesting + 1, false));
            continue;
        }
        // `erts_native_filename_need`: a name list holds only characters and sublists.
        return Err(BifErr::BadArg);
    }
    Ok((cps, None))
}

/// Encodes a name's codepoints as native name bytes: `BadArg` for a NUL or a codepoint
/// the encoding cannot hold, `SystemLimit` past [`MAX_FILE_PATH_BYTES`] encoded bytes
/// (UTF-8 makes up to four times the character count).
fn codepoints_to_native_bytes(
    cps: &[u32],
    enc: crate::fs::NativeNameEncoding,
) -> Result<Vec<u8>, BifErr> {
    let mut out = Vec::with_capacity(cps.len());
    for &cp in cps {
        if cp == 0 {
            return Err(BifErr::BadArg);
        }
        let ch = char::from_u32(cp).ok_or(BifErr::BadArg)?;
        match enc {
            crate::fs::NativeNameEncoding::Utf8 => {
                let mut buf = [0u8; 4];
                let s = ch.encode_utf8(&mut buf);
                out.extend_from_slice(s.as_bytes());
            }
            crate::fs::NativeNameEncoding::Latin1 => {
                if cp > 0xFF {
                    return Err(BifErr::BadArg);
                }
                out.push(cp as u8);
            }
        }
        if out.len() > MAX_FILE_PATH_BYTES {
            return Err(BifErr::SystemLimit);
        }
    }
    Ok(out)
}

fn bytes_to_pathbuf(bytes: Vec<u8>) -> Option<PathBuf> {
    if bytes.contains(&0) {
        return None;
    }
    #[cfg(unix)]
    {
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(bytes).ok().map(PathBuf::from)
    }
}

fn decode_path_arg(
    ctx: &BifCtx<'_>,
    _atoms: &AtomTable,
    w: RawWord,
) -> Result<DecodedPath, BifErr> {
    if w.0 == NIL_RAW {
        return Ok(DecodedPath::Path(PathBuf::new()));
    }
    if is_immediate_word(w) {
        return Ok(DecodedPath::BadPath);
    }
    let (cps, raw_bin) = match decode_codepoint_list(ctx, w) {
        Ok(pair) => pair,
        Err(BifErr::BadArg) => return Ok(DecodedPath::BadPath),
        Err(e) => return Err(e),
    };
    if let Some(bin) = raw_bin {
        return match bytes_to_pathbuf(bin) {
            Some(p) => Ok(DecodedPath::Path(p)),
            None => Ok(DecodedPath::BadPath),
        };
    }
    let enc = crate::fs::encoding::resolve_native_name_encoding();
    let bytes = match codepoints_to_native_bytes(&cps, enc) {
        Ok(bytes) => bytes,
        Err(BifErr::BadArg) => return Ok(DecodedPath::BadPath),
        Err(e) => return Err(e),
    };
    match bytes_to_pathbuf(bytes) {
        Some(p) => Ok(DecodedPath::Path(p)),
        None => Ok(DecodedPath::BadPath),
    }
}

/// The path a native name binary holds, or the reply that refuses it. A name past
/// [`MAX_FILE_PATH_BYTES`] answers `{error, enametoolong}`, as the host would, before
/// any of it is copied. An unterminated name, or one with a NUL before its terminator,
/// is `{error, einval}`; OTP's check also lets `<<"a", 0, "b">>` through as `"a"`, and
/// DREAM rejects it rather than act on a truncated name.
fn decode_native_binary_path<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    w: RawWord,
) -> Result<PathBuf, BifRet<'call>> {
    let capped = {
        let read = env.ctx.heap.as_turn_read();
        read_binary_any_offset_capped(&read, read.brand(w), MAX_FILE_PATH_BYTES + 1)
            .map(|view| view.map(BinView::into_vec))
    };
    let mut bytes = match capped {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Err(alloc_error_atom(env.ctx, env.meta.atoms, "einval")),
        Err(_) => return Err(alloc_error_atom(env.ctx, env.meta.atoms, "enametoolong")),
    };
    // `efile_marshal_path` requires a NUL terminator (`prim_file:internal_name2native/1`
    // appends one, sometimes doubly) and accepts any run of trailing NULs, so a binary
    // without one is `{error, einval}`.
    if bytes.last() != Some(&0) {
        return Err(alloc_error_atom(env.ctx, env.meta.atoms, "einval"));
    }
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    if bytes.len() > MAX_FILE_PATH_BYTES {
        return Err(alloc_error_atom(env.ctx, env.meta.atoms, "enametoolong"));
    }
    // A term that is not a binary and an interior NUL are both `{error, einval}`
    // from `efile_marshal_path`, after the NIF has checked its other arguments.
    bytes_to_pathbuf(bytes).ok_or_else(|| alloc_error_atom(env.ctx, env.meta.atoms, "einval"))
}

/// The open file `w` names. A term that is not a file handle is badarg; a handle
/// whose file was closed answers `{error, einval}`, as OTP's `file_handle_wrapper`
/// does for a closed file.
fn resolve_file_resource<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    w: RawWord,
) -> Result<(ColdHandleId, Arc<CoreFileResource>), BifRet<'call>> {
    let id = read_cold_handle_in_heap(&ctx.heap, w).ok_or_else(|| BifRet::err(BifErr::BadArg))?;
    match file_registry_from_ctx(ctx).get_file(id) {
        Some(res) => Ok((id, res)),
        None => Err(alloc_error_atom(ctx, atoms, "einval")),
    }
}

fn parse_open_modes(
    ctx: &BifCtx<'_>,
    atoms: &AtomTable,
    modes_w: RawWord,
) -> Result<CoreOpenModes, BifErr> {
    let mut modes = CoreOpenModes::default();
    let mut cur = modes_w;
    let mut count = 0usize;
    while cur.0 != NIL_RAW {
        if count >= MAX_FILE_LIST_ELEMS {
            return Err(BifErr::SystemLimit);
        }
        count += 1;
        let (hd, tl) = ctx.as_cons(ctx.brand_raw(cur)).ok_or(BifErr::BadArg)?;
        let item = hd.raw(BIF_RAW);
        if let Some(name) = atom_name_owned(atoms, item) {
            match name.as_str() {
                "read" => modes.read = true,
                "write" => modes.write = true,
                "append" => {
                    modes.append = true;
                    modes.write = true;
                }
                "exclusive" => {
                    modes.exclusive = true;
                    modes.write = true;
                }
                "sync" => modes.sync = true,
                "directory" => modes.directory = true,
                "binary" => modes.binary = true,
                "skip_type_check" => modes.skip_type_check = true,
                // OTP `efile_translate_modelist` ignores unknown items inside a proper mode list.
                _ => {}
            }
        }
        cur = tl.raw(BIF_RAW);
    }
    if !modes.read && !modes.write {
        modes.read = true;
    }
    Ok(modes)
}

/// An embedded archive entry has no timestamps (bundles are immutable and carry none), so
/// every time field is `undefined` whatever time format was asked for.
fn virtual_file_info(size: u64, is_dir: bool, mode: u32) -> FileInfo {
    FileInfo {
        size: Some(size),
        file_type: Some(if is_dir {
            FileType::Directory
        } else {
            FileType::Regular
        }),
        access: Some(Access::Read),
        atime: None,
        mtime: None,
        ctime: None,
        mode: Some(mode),
        links: Some(1),
        major_device: Some(0),
        minor_device: Some(0),
        inode: Some(0),
        uid: Some(0),
        gid: Some(0),
    }
}

#[cfg(unix)]
enum PreopenTarget {
    /// The resolved path refers to an opened directory FD inside the preopen
    /// capability root (e.g. `"/"`, `"."`, or `"sub/.."`).
    Dir(OwnedFd),
    /// The resolved path refers to a single normal component `leaf` inside the
    /// opened directory FD `parent`.
    Entry {
        parent: OwnedFd,
        leaf: std::ffi::OsString,
    },
}

#[cfg(unix)]
enum PreopenStep {
    Normal(std::ffi::OsString),
    Parent,
}

#[cfg(unix)]
fn dup_dir_fd(fd: std::os::fd::BorrowedFd<'_>) -> Result<OwnedFd, PosixError> {
    rustix::io::fcntl_dupfd_cloexec(fd, 0).map_err(rustix_errno_to_posix)
}

#[cfg(unix)]
fn push_path_steps_front(
    pending: &mut std::collections::VecDeque<PreopenStep>,
    path: &Path,
) -> Result<(), PosixError> {
    let mut local = Vec::new();
    for comp in path.components() {
        match comp {
            std::path::Component::RootDir | std::path::Component::CurDir => {}
            std::path::Component::Normal(s) => local.push(PreopenStep::Normal(s.to_os_string())),
            std::path::Component::ParentDir => local.push(PreopenStep::Parent),
            std::path::Component::Prefix(_) => return Err(PosixError::Eacces),
        }
    }
    for step in local.into_iter().rev() {
        pending.push_front(step);
    }
    Ok(())
}

/// Resolves `raw` strictly within the owned directory capability `root_fd`
/// using `*at` syscalls (`openat` with `OFlags::DIRECTORY | OFlags::NOFOLLOW`
/// and `readlinkat`). Never delegates to host pathnames outside `root_fd`.
#[cfg(unix)]
fn resolve_preopen_at(
    root_fd: &OwnedFd,
    canonical_root: &Path,
    raw: &Path,
    follow_leaf: bool,
) -> Result<PreopenTarget, PosixError> {
    use rustix::fs::{Mode, OFlags, openat, readlinkat};
    use std::collections::VecDeque;

    const MAX_SYMLINK_HOPS: usize = 40;

    if raw.as_os_str().is_empty() {
        return Err(PosixError::Enoent);
    }
    let mut pending = VecDeque::new();
    push_path_steps_front(&mut pending, raw)?;

    let mut dir_stack: Vec<OwnedFd> = Vec::new();
    let mut symlink_hops = 0usize;

    while let Some(step) = pending.pop_front() {
        match step {
            PreopenStep::Parent => {
                if dir_stack.pop().is_none() {
                    return Err(PosixError::Eacces);
                }
            }
            PreopenStep::Normal(name) => {
                let is_last = pending.is_empty();
                let cur_dir = dir_stack.last().map_or(root_fd.as_fd(), |f| f.as_fd());
                if !is_last {
                    match openat(
                        cur_dir,
                        &name,
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    ) {
                        Ok(child_fd) => {
                            dir_stack.push(child_fd);
                        }
                        Err(err)
                            if matches!(
                                err,
                                rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR
                            ) =>
                        {
                            if let Ok(target_cstr) = readlinkat(cur_dir, &name, Vec::new()) {
                                symlink_hops += 1;
                                if symlink_hops > MAX_SYMLINK_HOPS {
                                    return Err(PosixError::Eloop);
                                }
                                let target_os =
                                    std::ffi::OsString::from_vec(target_cstr.into_bytes());
                                let target_path = Path::new(&target_os);
                                if target_path.is_absolute() {
                                    let Ok(rel) = target_path.strip_prefix(canonical_root) else {
                                        return Err(PosixError::Eacces);
                                    };
                                    dir_stack.clear();
                                    push_path_steps_front(&mut pending, rel)?;
                                } else {
                                    push_path_steps_front(&mut pending, target_path)?;
                                }
                            } else {
                                return Err(rustix_errno_to_posix(err));
                            }
                        }
                        Err(err) => return Err(rustix_errno_to_posix(err)),
                    }
                } else if follow_leaf {
                    match readlinkat(cur_dir, &name, Vec::new()) {
                        Ok(target_cstr) => {
                            symlink_hops += 1;
                            if symlink_hops > MAX_SYMLINK_HOPS {
                                return Err(PosixError::Eloop);
                            }
                            let target_os = std::ffi::OsString::from_vec(target_cstr.into_bytes());
                            let target_path = Path::new(&target_os);
                            if target_path.is_absolute() {
                                let Ok(rel) = target_path.strip_prefix(canonical_root) else {
                                    return Err(PosixError::Eacces);
                                };
                                dir_stack.clear();
                                push_path_steps_front(&mut pending, rel)?;
                            } else {
                                push_path_steps_front(&mut pending, target_path)?;
                            }
                        }
                        Err(rustix::io::Errno::INVAL | rustix::io::Errno::NOENT) => {
                            let parent = dup_dir_fd(cur_dir)?;
                            return Ok(PreopenTarget::Entry { parent, leaf: name });
                        }
                        Err(err) => return Err(rustix_errno_to_posix(err)),
                    }
                } else {
                    let parent = dup_dir_fd(cur_dir)?;
                    return Ok(PreopenTarget::Entry { parent, leaf: name });
                }
            }
        }
    }

    let dir = match dir_stack.pop() {
        Some(fd) => fd,
        None => dup_dir_fd(root_fd.as_fd())?,
    };
    Ok(PreopenTarget::Dir(dir))
}

#[cfg(unix)]
fn preopen_open_file(
    root_fd: &OwnedFd,
    canonical_root: &Path,
    path: &Path,
    modes: CoreOpenModes,
) -> Result<File, PosixError> {
    use rustix::fs::{Mode, OFlags, openat};

    // `O_DIRECTORY` with a writable access fails as `EINVAL` on the host route, so a
    // writable directory open never reaches the read-only open below.
    if modes.directory && modes.write {
        return Err(PosixError::Einval);
    }
    let target = resolve_preopen_at(root_fd, canonical_root, path, true)?;
    if modes.directory {
        let dir_fd = match target {
            PreopenTarget::Dir(fd) => fd,
            PreopenTarget::Entry { parent, leaf } => openat(
                &parent,
                &leaf,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(rustix_errno_to_posix)?,
        };
        return Ok(File::from(dir_fd));
    }
    let PreopenTarget::Entry { parent, leaf } = target else {
        return Err(PosixError::Eisdir);
    };
    let mut oflags = OFlags::CLOEXEC | OFlags::NOFOLLOW;
    if modes.write {
        oflags |= if modes.read {
            OFlags::RDWR
        } else {
            OFlags::WRONLY
        };
        if modes.append {
            oflags |= OFlags::APPEND;
        } else if !modes.read {
            oflags |= OFlags::TRUNC;
        }
        if modes.exclusive {
            oflags |= OFlags::CREATE | OFlags::EXCL;
        } else {
            oflags |= OFlags::CREATE;
        }
    } else {
        oflags |= OFlags::RDONLY;
    }
    if modes.sync {
        oflags |= OFlags::SYNC;
    }
    let fd = openat(&parent, &leaf, oflags, Mode::from_bits_truncate(0o666)).map_err(|e| {
        if e == rustix::io::Errno::LOOP {
            PosixError::Eacces
        } else {
            rustix_errno_to_posix(e)
        }
    })?;
    let file = File::from(fd);
    if !modes.skip_type_check
        && let Ok(meta) = file.metadata()
        && meta.is_dir()
    {
        drop(file);
        return Err(PosixError::Eisdir);
    }
    Ok(file)
}

impl PreopenRoot<'_> {
    fn open_file(&self, path: &Path, modes: CoreOpenModes) -> Result<File, PosixError> {
        #[cfg(unix)]
        {
            preopen_open_file(self.fd, self.canonical_root, path, modes)
        }
        #[cfg(not(unix))]
        {
            let resolved = resolve_preopen_path(self.canonical_root, path, true)?;
            open_os_file_direct(&resolved, modes)
        }
    }

    fn read_file(&self, path: &Path, max_bytes: usize) -> Result<Vec<u8>, PosixError> {
        #[cfg(unix)]
        {
            let modes = CoreOpenModes {
                read: true,
                ..CoreOpenModes::default()
            };
            let file = preopen_open_file(self.fd, self.canonical_root, path, modes)?;
            fs_ops::read_file_handle_bounded(file, max_bytes)
        }
        #[cfg(not(unix))]
        {
            let resolved = resolve_preopen_path(self.canonical_root, path, true)?;
            fs_ops::read_file_bounded(&resolved, max_bytes)
        }
    }

    fn read_info(
        &self,
        path: &Path,
        fmt: FileTimeFormat,
        follow: bool,
    ) -> Result<FileInfo, PosixError> {
        #[cfg(unix)]
        {
            use rustix::fs::{AtFlags, FileType as OsFileType, fstat, statat};

            match resolve_preopen_at(self.fd, self.canonical_root, path, follow)? {
                PreopenTarget::Dir(dir_fd) => {
                    let st = fstat(&dir_fd).map_err(rustix_errno_to_posix)?;
                    Ok(fs_ops::unix_stat_to_file_info(&st, fmt))
                }
                PreopenTarget::Entry { parent, leaf } => {
                    // Use `SYMLINK_NOFOLLOW` on both branches so a concurrent
                    // leaf swap cannot escape `root_fd`, and derive `access`
                    // from stat metadata consistently across `Dir` and `Entry`.
                    let st = statat(&parent, &leaf, AtFlags::SYMLINK_NOFOLLOW)
                        .map_err(rustix_errno_to_posix)?;
                    let mut info = fs_ops::unix_stat_to_file_info(&st, fmt);
                    if !follow && OsFileType::from_raw_mode(st.st_mode) == OsFileType::Symlink {
                        info.access = Some(
                            match resolve_preopen_at(self.fd, self.canonical_root, path, true) {
                                Ok(PreopenTarget::Dir(dir_fd)) => {
                                    fstat(&dir_fd).map_or(Access::None, |tst| {
                                        fs_ops::unix_mode_access(
                                            tst.st_mode,
                                            tst.st_uid,
                                            tst.st_gid,
                                        )
                                    })
                                }
                                Ok(PreopenTarget::Entry {
                                    parent: tp,
                                    leaf: tl,
                                }) => statat(&tp, &tl, AtFlags::SYMLINK_NOFOLLOW).map_or(
                                    Access::None,
                                    |tst| {
                                        if OsFileType::from_raw_mode(tst.st_mode)
                                            == OsFileType::Symlink
                                        {
                                            Access::None
                                        } else {
                                            fs_ops::unix_mode_access(
                                                tst.st_mode,
                                                tst.st_uid,
                                                tst.st_gid,
                                            )
                                        }
                                    },
                                ),
                                Err(_) => Access::None,
                            },
                        );
                    }
                    Ok(info)
                }
            }
        }
        #[cfg(not(unix))]
        {
            let resolved = resolve_preopen_path(self.canonical_root, path, follow)?;
            if follow {
                fs_ops::read_file_info(&resolved, fmt)
            } else {
                fs_ops::read_link_info(&resolved, fmt)
            }
        }
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<Vec<u8>>, PosixError> {
        #[cfg(unix)]
        {
            use rustix::fs::{Dir, Mode, OFlags, openat};

            let dir_fd = match resolve_preopen_at(self.fd, self.canonical_root, path, true)? {
                PreopenTarget::Dir(fd) => fd,
                PreopenTarget::Entry { parent, leaf } => openat(
                    &parent,
                    &leaf,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(rustix_errno_to_posix)?,
            };
            let dir = Dir::read_from(&dir_fd).map_err(rustix_errno_to_posix)?;
            let mut names = Vec::new();
            for entry in dir {
                let entry = entry.map_err(rustix_errno_to_posix)?;
                let bytes = entry.file_name().to_bytes();
                if bytes != b"." && bytes != b".." {
                    names.push(bytes.to_vec());
                    // One past the limit is enough for the caller to refuse the listing.
                    if names.len() > MAX_FILE_LIST_ELEMS {
                        break;
                    }
                }
            }
            Ok(names)
        }
        #[cfg(not(unix))]
        {
            let resolved = resolve_preopen_path(self.canonical_root, path, true)?;
            fs_ops::list_dir(&resolved, MAX_FILE_LIST_ELEMS)
        }
    }

    fn read_link(&self, path: &Path) -> Result<Vec<u8>, PosixError> {
        #[cfg(unix)]
        {
            let PreopenTarget::Entry { parent, leaf } =
                resolve_preopen_at(self.fd, self.canonical_root, path, false)?
            else {
                return Err(PosixError::Einval);
            };
            // Refuse to disclose host targets escaping outside `root_fd`.
            if let Err(PosixError::Eacces) =
                resolve_preopen_at(self.fd, self.canonical_root, path, true)
            {
                return Err(PosixError::Eacces);
            }
            rustix::fs::readlinkat(&parent, &leaf, Vec::new())
                .map(|c| c.into_bytes())
                .map_err(rustix_errno_to_posix)
        }
        #[cfg(not(unix))]
        {
            let resolved = resolve_preopen_path(self.canonical_root, path, false)?;
            if let Ok(canon) = std::fs::canonicalize(&resolved)
                && !canon.starts_with(self.canonical_root)
            {
                return Err(PosixError::Eacces);
            }
            fs_ops::read_link(&resolved)
        }
    }

    fn make_dir(&self, path: &Path) -> Result<(), PosixError> {
        #[cfg(unix)]
        {
            match resolve_preopen_at(self.fd, self.canonical_root, path, false)? {
                PreopenTarget::Dir(_) => Err(PosixError::Eexist),
                PreopenTarget::Entry { parent, leaf } => {
                    rustix::fs::mkdirat(&parent, &leaf, rustix::fs::Mode::from_bits_truncate(0o777))
                        .map_err(rustix_errno_to_posix)
                }
            }
        }
        #[cfg(not(unix))]
        {
            let resolved = resolve_preopen_path(self.canonical_root, path, true)?;
            fs_ops::make_dir(&resolved)
        }
    }

    fn del_dir(&self, path: &Path) -> Result<(), PosixError> {
        #[cfg(unix)]
        {
            match resolve_preopen_at(self.fd, self.canonical_root, path, false)? {
                PreopenTarget::Dir(_) => Err(PosixError::Eacces),
                PreopenTarget::Entry { parent, leaf } => {
                    match rustix::fs::unlinkat(&parent, &leaf, rustix::fs::AtFlags::REMOVEDIR) {
                        Ok(()) => Ok(()),
                        Err(err) => {
                            let mut posix = rustix_errno_to_posix(err);
                            if posix.to_atom_str() == "enotempty" {
                                posix = PosixError::Eexist;
                            }
                            Err(posix)
                        }
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            let resolved = resolve_preopen_path(self.canonical_root, path, false)?;
            if resolved == self.canonical_root {
                return Err(PosixError::Eacces);
            }
            fs_ops::del_dir(&resolved)
        }
    }

    fn delete(&self, path: &Path) -> Result<(), PosixError> {
        #[cfg(unix)]
        {
            match resolve_preopen_at(self.fd, self.canonical_root, path, false)? {
                PreopenTarget::Dir(_) => Err(PosixError::Eperm),
                PreopenTarget::Entry { parent, leaf } => {
                    match rustix::fs::unlinkat(&parent, &leaf, rustix::fs::AtFlags::empty()) {
                        Ok(()) => Ok(()),
                        Err(err) => {
                            let posix = rustix_errno_to_posix(err);
                            if posix == PosixError::Eisdir {
                                Err(PosixError::Eperm)
                            } else {
                                Err(posix)
                            }
                        }
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            let resolved = resolve_preopen_path(self.canonical_root, path, false)?;
            fs_ops::delete(&resolved)
        }
    }

    /// Renames `src` to `dst`, naming the operand a failure belongs to.
    fn rename<'p>(&self, src: &'p Path, dst: &'p Path) -> Result<(), (PosixError, &'p Path)> {
        #[cfg(unix)]
        {
            match (
                resolve_preopen_at(self.fd, self.canonical_root, src, false)
                    .map_err(|e| (e, src))?,
                resolve_preopen_at(self.fd, self.canonical_root, dst, false)
                    .map_err(|e| (e, dst))?,
            ) {
                (
                    PreopenTarget::Entry {
                        parent: pa,
                        leaf: la,
                    },
                    PreopenTarget::Entry {
                        parent: pb,
                        leaf: lb,
                    },
                ) => match rustix::fs::renameat(&pa, &la, &pb, &lb) {
                    Ok(()) => Ok(()),
                    Err(err) => {
                        let mut posix = rustix_errno_to_posix(err);
                        if posix.to_atom_str() == "enotempty" {
                            posix = PosixError::Eexist;
                        }
                        Err((posix, dst))
                    }
                },
                (PreopenTarget::Dir(_), _) => Err((PosixError::Eacces, src)),
                (_, PreopenTarget::Dir(_)) => Err((PosixError::Eacces, dst)),
            }
        }
        #[cfg(not(unix))]
        {
            let ra = resolve_preopen_path(self.canonical_root, src, false).map_err(|e| (e, src))?;
            let rb = resolve_preopen_path(self.canonical_root, dst, false).map_err(|e| (e, dst))?;
            fs_ops::rename(&ra, &rb).map_err(|e| (e, dst))
        }
    }
}

/// Resolves a candidate path under `canonical_root`, rejecting `..` traversal above `canonical_root`
/// and any symlink (in an ancestor or leaf when `follow_leaf` is true) escaping outside `canonical_root`.
#[cfg(not(unix))]
fn resolve_preopen_path(
    canonical_root: &Path,
    raw: &Path,
    follow_leaf: bool,
) -> Result<PathBuf, PosixError> {
    if raw.as_os_str().is_empty() {
        return Err(PosixError::Enoent);
    }
    let mut parts: Vec<std::ffi::OsString> = Vec::new();
    for comp in raw.components() {
        match comp {
            std::path::Component::RootDir | std::path::Component::CurDir => {}
            std::path::Component::Normal(s) => parts.push(s.to_os_string()),
            std::path::Component::ParentDir => {
                if parts.pop().is_none() {
                    return Err(PosixError::Eacces);
                }
            }
            std::path::Component::Prefix(_) => return Err(PosixError::Eacces),
        }
    }
    let mut cur = canonical_root.to_path_buf();
    let total = parts.len();
    for (idx, part) in parts.into_iter().enumerate() {
        cur.push(&part);
        let is_last = idx + 1 == total;
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                if !is_last || follow_leaf {
                    let canon = std::fs::canonicalize(&cur).map_err(|e| io_error_to_posix(&e))?;
                    if !canon.starts_with(canonical_root) {
                        return Err(PosixError::Eacces);
                    }
                    cur = canon;
                }
            } else if !is_last && !meta.is_dir() {
                return Err(PosixError::Enotdir);
            }
        }
    }
    if !cur.starts_with(canonical_root) {
        return Err(PosixError::Eacces);
    }
    Ok(cur)
}

/// Serves a whole-file read that does not read the host path: from the
/// bundle hooks or a policy that answers without the host. `None` when the
/// path is a host path for the caller to read.
fn read_file_without_host(
    reg: &CoreFileRegistry,
    path: &Path,
) -> Option<Result<Vec<u8>, PosixError>> {
    let state = reg.vfs_state();
    let hooks = reg.virtual_hooks();
    let bundle_allowed = !matches!(state.policy, CoreVfsPolicy::DenyAll { .. })
        && !matches!(
            state.policy,
            CoreVfsPolicy::BoundedMemFs {
                allow_bundle_reads: false,
                ..
            }
        );
    if bundle_allowed {
        if let Some(rf) = &hooks.read_file
            && let Some(bytes) = rf(path)
        {
            if bytes.len() > MAX_FILE_IO_BYTES {
                return Some(Err(PosixError::Enomem));
            }
            return Some(Ok(bytes));
        }
        if hooks.owns.as_ref().is_some_and(|owns| owns(path)) {
            if hooks
                .stat_file
                .as_ref()
                .and_then(|sf| sf(path))
                .is_some_and(|(_, is_dir, _)| is_dir)
            {
                return Some(Err(PosixError::Eisdir));
            }
            return Some(Err(PosixError::Enoent));
        }
    }
    Some(match &state.policy {
        CoreVfsPolicy::HostUnrestricted => return None,
        CoreVfsPolicy::DenyAll { audit } | CoreVfsPolicy::ReadOnlyBundle { audit } => {
            if let Some(cb) = audit {
                cb("read_file", path);
            }
            Err(PosixError::Eacces)
        }
        CoreVfsPolicy::BoundedMemFs { fs, audit, .. } => fs
            .read_all_bounded(path, MAX_FILE_IO_BYTES)
            .inspect_err(|e| {
                if *e == PosixError::Eacces
                    && let Some(cb) = audit
                {
                    cb("read_file", path);
                }
            }),
        CoreVfsPolicy::PreopenDir { .. } => state.run_preopen("read_file", path, false, |root| {
            root.read_file(path, MAX_FILE_IO_BYTES)
        }),
    })
}

/// The caller's access to a host file as OTP's `efile_read_info` (`unix_prim_file.c`) reports
/// it: `access(2)` with `R_OK` and `W_OK`, not the owner bits of the mode.
#[cfg(unix)]
fn host_access(path: &Path) -> Access {
    use rustix::fs::{Access as Mode, access};
    match (
        access(path, Mode::READ_OK).is_ok(),
        access(path, Mode::WRITE_OK).is_ok(),
    ) {
        (true, true) => Access::ReadWrite,
        (true, false) => Access::Read,
        (false, true) => Access::Write,
        (false, false) => Access::None,
    }
}

/// Serves a file-info read that does not stat the host path: from the bundle
/// hooks or a policy that answers without the host. `None` when the path is a
/// host path for the caller to stat with [`read_info_host`].
fn read_info_without_host(
    reg: &CoreFileRegistry,
    path: &Path,
    fmt: FileTimeFormat,
    follow: bool,
) -> Option<Result<FileInfo, PosixError>> {
    let state = reg.vfs_state();
    let hooks = reg.virtual_hooks();
    let bundle_allowed = !matches!(state.policy, CoreVfsPolicy::DenyAll { .. })
        && !matches!(
            state.policy,
            CoreVfsPolicy::BoundedMemFs {
                allow_bundle_reads: false,
                ..
            }
        );
    if bundle_allowed {
        if let Some(sf) = &hooks.stat_file
            && let Some((size, is_dir, mode)) = sf(path)
        {
            return Some(Ok(virtual_file_info(size, is_dir, mode)));
        }
        if let Some(rf) = &hooks.read_file
            && let Some(bytes) = rf(path)
        {
            return Some(Ok(virtual_file_info(bytes.len() as u64, false, 0o100444)));
        }
        if let Some(ld) = &hooks.list_dir
            && let Some(Some(_)) = ld(path)
        {
            return Some(Ok(virtual_file_info(0, true, 0o040555)));
        }
        if hooks.owns.as_ref().is_some_and(|owns| owns(path)) {
            return Some(Err(PosixError::Enoent));
        }
    }
    Some(match &state.policy {
        CoreVfsPolicy::HostUnrestricted => return None,
        CoreVfsPolicy::DenyAll { audit } | CoreVfsPolicy::ReadOnlyBundle { audit } => {
            if let Some(cb) = audit {
                cb("read_info", path);
            }
            Err(PosixError::Eacces)
        }
        CoreVfsPolicy::BoundedMemFs { fs, audit, .. } => fs.stat(path).inspect_err(|e| {
            if *e == PosixError::Eacces
                && let Some(cb) = audit
            {
                cb("read_info", path);
            }
        }),
        CoreVfsPolicy::PreopenDir { .. } => state.run_preopen("read_info", path, false, |root| {
            root.read_info(path, fmt, follow)
        }),
    })
}

/// Stats a host path, following a final symlink when `follow` is set.
fn read_info_host(path: &Path, fmt: FileTimeFormat, follow: bool) -> Result<FileInfo, PosixError> {
    let mut info = if follow {
        fs_ops::read_file_info(path, fmt)?
    } else {
        fs_ops::read_link_info(path, fmt)?
    };
    #[cfg(unix)]
    {
        info.access = Some(host_access(path));
    }
    Ok(info)
}

/// Serves a directory listing that does not read the host directory: from
/// the bundle hooks or a policy that answers without the host. `None` when the
/// path is a host directory for the caller to list with [`fs_ops::list_dir`].
fn list_dir_without_host(
    reg: &CoreFileRegistry,
    path: &Path,
) -> Option<Result<Vec<Vec<u8>>, PosixError>> {
    let state = reg.vfs_state();
    let hooks = reg.virtual_hooks();
    let bundle_allowed = !matches!(state.policy, CoreVfsPolicy::DenyAll { .. })
        && !matches!(
            state.policy,
            CoreVfsPolicy::BoundedMemFs {
                allow_bundle_reads: false,
                ..
            }
        );
    if bundle_allowed {
        if let Some(ld) = &hooks.list_dir
            && let Some(res) = ld(path)
        {
            return Some(match res {
                Some(names) => Ok(names.into_iter().map(String::into_bytes).collect()),
                None => {
                    if hooks
                        .stat_file
                        .as_ref()
                        .and_then(|sf| sf(path))
                        .is_some_and(|(_, is_dir, _)| !is_dir)
                    {
                        Err(PosixError::Enotdir)
                    } else {
                        Err(PosixError::Enoent)
                    }
                }
            });
        }
        if hooks.owns.as_ref().is_some_and(|owns| owns(path)) {
            return Some(Err(PosixError::Enoent));
        }
    }
    Some(match &state.policy {
        CoreVfsPolicy::HostUnrestricted => return None,
        CoreVfsPolicy::DenyAll { audit } | CoreVfsPolicy::ReadOnlyBundle { audit } => {
            if let Some(cb) = audit {
                cb("list_dir", path);
            }
            Err(PosixError::Eacces)
        }
        CoreVfsPolicy::BoundedMemFs { fs, audit, .. } => fs.list_dir(path).inspect_err(|e| {
            if *e == PosixError::Eacces
                && let Some(cb) = audit
            {
                cb("list_dir", path);
            }
        }),
        CoreVfsPolicy::PreopenDir { .. } => {
            state.run_preopen("list_dir", path, false, |root| root.list_dir(path))
        }
    })
}

fn list_host_dir(
    reg: &CoreFileRegistry,
    path: &Path,
) -> impl FnOnce() -> Result<Vec<Vec<u8>>, PosixError> + use<> {
    let supplemental = reg.virtual_hooks().supplemental_dir_entries;
    let path = path.to_path_buf();
    move || {
        let mut names = fs_ops::list_dir(&path, MAX_FILE_LIST_ELEMS)?;
        if let Some(supplemental) = supplemental {
            for name in supplemental(&path).into_iter().map(String::into_bytes) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        Ok(names)
    }
}

/// Opens a file that is not a host path: from the bundle hooks or a policy
/// that answers without the host. `None` when the path is a host path for the
/// caller to open with [`open_os_file_direct`], then [`bundle_fallback`].
fn open_file_without_host(
    reg: &CoreFileRegistry,
    path: &Path,
    modes: CoreOpenModes,
) -> Option<Result<CoreFileBacking, PosixError>> {
    if path.as_os_str().is_empty() {
        return Some(Err(PosixError::Enoent));
    }
    let state = reg.vfs_state();
    let hooks = reg.virtual_hooks();
    let bundle_allowed = !matches!(state.policy, CoreVfsPolicy::DenyAll { .. })
        && !matches!(
            state.policy,
            CoreVfsPolicy::BoundedMemFs {
                allow_bundle_reads: false,
                ..
            }
        );
    if bundle_allowed && hooks.owns.as_ref().is_some_and(|owns| owns(path)) {
        if modes.write || modes.append || modes.exclusive {
            if let CoreVfsPolicy::ReadOnlyBundle { audit: Some(cb) }
            | CoreVfsPolicy::BoundedMemFs {
                audit: Some(cb), ..
            } = &state.policy
            {
                cb("open_write", path);
            }
            return Some(Err(PosixError::Eacces));
        }
        let Some((_size, is_dir, _mode)) = hooks.stat_file.as_ref().and_then(|sf| sf(path)) else {
            return Some(Err(PosixError::Enoent));
        };
        if is_dir {
            if !modes.directory && !modes.skip_type_check {
                return Some(Err(PosixError::Eisdir));
            }
            return Some(Err(PosixError::Enotsup));
        }
        if modes.directory {
            return Some(Err(PosixError::Enotdir));
        }
        let Some(bytes) = hooks.read_file.as_ref().and_then(|rf| rf(path)) else {
            return Some(Err(PosixError::Enoent));
        };
        return Some(Ok(CoreFileBacking::Immutable(std::io::Cursor::new(
            Arc::from(bytes),
        ))));
    }
    match &state.policy {
        CoreVfsPolicy::HostUnrestricted => {}
        CoreVfsPolicy::DenyAll { audit } | CoreVfsPolicy::ReadOnlyBundle { audit } => {
            if !modes.write
                && !modes.append
                && !modes.exclusive
                && !modes.directory
                && bundle_allowed
                && let Some(rf) = &hooks.read_file
                && let Some(bytes) = rf(path)
            {
                return Some(Ok(CoreFileBacking::Immutable(std::io::Cursor::new(
                    Arc::from(bytes),
                ))));
            }
            if let Some(cb) = audit {
                cb(if modes.write { "open_write" } else { "open" }, path);
            }
            return Some(Err(PosixError::Eacces));
        }
        CoreVfsPolicy::BoundedMemFs { fs, audit, .. } => {
            if modes.directory {
                return Some(Err(PosixError::Enotsup));
            }
            let inode = fs.open_handle(path, modes).inspect_err(|e| {
                if *e == PosixError::Eacces
                    && let Some(cb) = audit
                {
                    cb("open", path);
                }
            });
            return Some(inode.map(|inode| CoreFileBacking::MemFs {
                fs: Arc::clone(fs),
                inode,
                cursor: 0,
                append: modes.append,
            }));
        }
        CoreVfsPolicy::PreopenDir { .. } => {
            let is_write = modes.write || modes.append || modes.exclusive;
            let op = if is_write { "open_write" } else { "open" };
            return Some(
                state
                    .run_preopen(op, path, is_write, |root| root.open_file(path, modes))
                    .map(CoreFileBacking::Host),
            );
        }
    }
    None
}

/// A host open's backing: the opened file, or when the host open failed, a
/// read-only open of bundle bytes for the same path, as an unrestricted
/// policy still serves them.
fn bundle_fallback(
    reg: &CoreFileRegistry,
    path: &Path,
    modes: CoreOpenModes,
    opened: Result<File, PosixError>,
) -> Result<CoreFileBacking, PosixError> {
    let host_err = match opened {
        Ok(file) => return Ok(CoreFileBacking::Host(file)),
        Err(e) => e,
    };
    if !modes.write
        && !modes.append
        && !modes.exclusive
        && !modes.directory
        && let Some(rf) = &reg.virtual_hooks().read_file
        && let Some(bytes) = rf(path)
    {
        return Ok(CoreFileBacking::Immutable(std::io::Cursor::new(Arc::from(
            bytes,
        ))));
    }
    Err(host_err)
}

#[cfg(not(unix))]
fn open_os_file_direct(path: &Path, modes: CoreOpenModes) -> Result<File, PosixError> {
    open_os_file_direct_with_kind(path, modes).map(|(file, _)| file)
}

fn open_os_file_direct_with_kind(
    path: &Path,
    modes: CoreOpenModes,
) -> Result<(File, bool), PosixError> {
    if path.as_os_str().is_empty() {
        return Err(PosixError::Enoent);
    }
    let mut opts = OpenOptions::new();
    opts.read(modes.read);
    // `get_flags` in OTP's `unix_prim_file.c`: writing creates the file, and only a
    // write-only, non-append open truncates it.
    if modes.write {
        opts.write(true);
        if modes.append {
            opts.append(true);
        } else if !modes.read {
            opts.truncate(true);
        }
        if modes.exclusive {
            opts.create_new(true);
        } else {
            opts.create(true);
        }
    }
    // `custom_flags` replaces rather than accumulates, so `sync` and `directory`
    // are combined first. Directory mode adds `O_DIRECTORY` to whatever access the
    // modes selected, as `efile_open` does, so a writable directory open fails the
    // way the host fails it.
    #[cfg(unix)]
    {
        let mut flags = rustix::fs::OFlags::empty();
        flags.set(rustix::fs::OFlags::SYNC, modes.sync);
        flags.set(rustix::fs::OFlags::DIRECTORY, modes.directory);
        opts.custom_flags(flags.bits() as i32);
    }
    let file = opts.open(path).map_err(|e| io_error_to_posix(&e))?;
    let mut is_regular = false;
    if !modes.directory
        && !modes.skip_type_check
        && let Ok(meta) = file.metadata()
    {
        if meta.is_dir() {
            drop(file);
            return Err(PosixError::Eisdir);
        }
        is_regular = meta.is_file();
    }
    Ok((file, is_regular))
}

// ---------------------------------------------------------------------------
// FileInfo record builder (14-tuple #file_info{})
// ---------------------------------------------------------------------------

fn encode_file_time(
    ctx: &mut BifCtx<'_>,
    atoms: &AtomTable,
    time_opt: Option<&FileTime>,
) -> RawWord {
    let Some(t) = time_opt else {
        return RawWord::atom(atoms.intern("undefined"));
    };
    match t {
        FileTime::Calendar {
            year,
            month,
            day,
            hour,
            minute,
            second,
        } => {
            let date = alloc_tuple3_raw(
                ctx,
                RawWord::small(i64::from(*year)),
                RawWord::small(i64::from(*month)),
                RawWord::small(i64::from(*day)),
            );
            let time = alloc_tuple3_raw(
                ctx,
                RawWord::small(i64::from(*hour)),
                RawWord::small(i64::from(*minute)),
                RawWord::small(i64::from(*second)),
            );
            alloc_tuple2_raw(ctx, date, time)
        }
        FileTime::Posix { seconds } => alloc_i64_word(&mut ctx.heap, *seconds),
    }
}

fn alloc_file_info_record(ctx: &mut BifCtx<'_>, atoms: &AtomTable, info: &FileInfo) -> RawWord {
    let undef = RawWord::atom(atoms.intern("undefined"));
    let rec_tag = RawWord::atom(atoms.intern("file_info"));
    let size = info
        .size
        .map_or(undef, |v| alloc_u64_word(&mut ctx.heap, v));
    let ftype = match &info.file_type {
        None => undef,
        Some(FileType::Regular) => RawWord::atom(atoms.intern("regular")),
        Some(FileType::Directory) => RawWord::atom(atoms.intern("directory")),
        Some(FileType::Symlink) => RawWord::atom(atoms.intern("symlink")),
        Some(FileType::Device) => RawWord::atom(atoms.intern("device")),
        Some(FileType::Other) => RawWord::atom(atoms.intern("other")),
        Some(FileType::Unknown(s)) => RawWord::atom(atoms.intern(s)),
    };
    let access = match info.access {
        None => undef,
        Some(Access::Read) => RawWord::atom(atoms.intern("read")),
        Some(Access::Write) => RawWord::atom(atoms.intern("write")),
        Some(Access::ReadWrite) => RawWord::atom(atoms.intern("read_write")),
        Some(Access::None) => RawWord::atom(atoms.intern("none")),
    };
    let atime = encode_file_time(ctx, atoms, info.atime.as_ref());
    let mtime = encode_file_time(ctx, atoms, info.mtime.as_ref());
    let ctime = encode_file_time(ctx, atoms, info.ctime.as_ref());
    let mode = info.mode.map_or(undef, |v| RawWord::small(i64::from(v)));
    let links = info
        .links
        .map_or(undef, |v| alloc_u64_word(&mut ctx.heap, u64::from(v)));
    let major = info
        .major_device
        .map_or(undef, |v| alloc_u64_word(&mut ctx.heap, v));
    let minor = info
        .minor_device
        .map_or(undef, |v| alloc_u64_word(&mut ctx.heap, v));
    let inode = info
        .inode
        .map_or(undef, |v| alloc_u64_word(&mut ctx.heap, v));
    let uid = info
        .uid
        .map_or(undef, |v| alloc_u64_word(&mut ctx.heap, u64::from(v)));
    let gid = info
        .gid
        .map_or(undef, |v| alloc_u64_word(&mut ctx.heap, u64::from(v)));

    let elems = [
        ctx.brand_raw(rec_tag),
        ctx.brand_raw(size),
        ctx.brand_raw(ftype),
        ctx.brand_raw(access),
        ctx.brand_raw(atime),
        ctx.brand_raw(mtime),
        ctx.brand_raw(ctime),
        ctx.brand_raw(mode),
        ctx.brand_raw(links),
        ctx.brand_raw(major),
        ctx.brand_raw(minor),
        ctx.brand_raw(inode),
        ctx.brand_raw(uid),
        ctx.brand_raw(gid),
    ];
    ctx.tuple(&elems).raw(BIF_RAW)
}

/// The time format `proplist_get_value(time, Opts, local)` selects from `prim_file.erl`.
/// The scan stops at the first `{time, Format}` or bare `time`, whatever follows it, and
/// an improper tail reached without a match raises `error:function_clause`, as
/// `proplist_get_value/3` does.
/// `Ok(None)` is a selection that is not a format (a bare `time` selects `true`, or
/// `{time, Other}`); `adjust_times/2` refuses it as `badarg` once the file is found.
fn parse_time_format_opts<'call>(
    ctx: &BifCtx<'_>,
    atoms: &AtomTable,
    opts_w: RawWord,
) -> Result<Option<FileTimeFormat>, BifRet<'call>> {
    let mut cur = opts_w;
    let mut count = 0usize;
    while cur.0 != NIL_RAW {
        if count >= MAX_FILE_LIST_ELEMS {
            return Err(BifRet::err(BifErr::SystemLimit));
        }
        count += 1;
        let Some((hd, tl)) = ctx.as_cons(ctx.brand_raw(cur)) else {
            let reason = RawWord::atom(atoms.intern("function_clause"));
            return Err(raise_cold_raw(ExcClass::Error, reason));
        };
        let item = hd.raw(BIF_RAW);
        if atom_eq(atoms, item, "time") {
            return Ok(None);
        }
        if let Some([k, v]) = read_tuple(&ctx.heap, item)
            && atom_eq(atoms, *k, "time")
        {
            return Ok(if atom_eq(atoms, *v, "local") {
                Some(FileTimeFormat::Local)
            } else if atom_eq(atoms, *v, "universal") {
                Some(FileTimeFormat::Universal)
            } else if atom_eq(atoms, *v, "posix") {
                Some(FileTimeFormat::Posix)
            } else {
                None
            });
        }
        cur = tl.raw(BIF_RAW);
    }
    Ok(Some(FileTimeFormat::Local))
}

// ---------------------------------------------------------------------------
// Handle operations implementation
// ---------------------------------------------------------------------------

/// A host transfer tried on the scheduler without waiting on the disk.
enum Cached<T, Back = T> {
    /// Finished (or failed) from what the kernel had at hand.
    Done(Result<T, PosixError>),
    /// The rest would wait; this job moves it over a duplicate descriptor.
    Wait(Box<dyn FnOnce() -> Result<T, PosixError> + Send>),
    /// Caller cannot park (`!can_park` JIT fast probe); decline to synchronized retry.
    Decline,
    /// Not a host file; in-memory backings never wait. Hands the
    /// transfer's input back.
    NotHost(Back),
}

/// Moves what a host transfer can without waiting on the disk, in `step`s
/// that answer `Ok(true)` once the transfer is complete, then hands what is
/// left to `rest`, run by a dirty job over a duplicate of the descriptor.
///
/// Each `step` asks for `RWF_NOWAIT`, under which the kernel answers `EAGAIN`
/// rather than wait on the disk, or `EOPNOTSUPP` where the filesystem or
/// device cannot tell, which then sends every later transfer on the handle
/// straight to `rest`. Without a duplicate, `rest` runs here.
fn transfer_cached<T: Send + 'static>(
    res: &CoreFileResource,
    mut acc: T,
    can_park: bool,
    mut step: impl FnMut(&File, &mut T) -> std::io::Result<bool>,
    rest: impl FnOnce(&File, T) -> Result<T, PosixError> + Send + 'static,
) -> Cached<T> {
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(CoreFileBacking::Host(file)) = guard.as_ref() else {
        return Cached::NotHost(acc);
    };
    if !res.waits_always.load(Ordering::Relaxed) {
        loop {
            match step(file, &mut acc) {
                Ok(true) => return Cached::Done(Ok(acc)),
                Ok(false) => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.raw_os_error() == Some(libc::EOPNOTSUPP) => {
                    res.waits_always.store(true, Ordering::Relaxed);
                    break;
                }
                Err(e) => return Cached::Done(Err(io_error_to_posix(&e))),
            }
        }
    }
    if !can_park {
        return Cached::Decline;
    }
    match file.try_clone() {
        Ok(dup) => Cached::Wait(Box::new(move || rest(&dup, acc))),
        Err(_) => Cached::Done(rest(file, acc)),
    }
}

/// The offset `preadv2` and `pwritev2` read as "at the file position".
#[cfg(target_os = "linux")]
const AT_POSITION: u64 = u64::MAX;

/// One step of a read of `size` bytes into `buf` from `offset` (the file
/// position when `None`) that must not wait on the disk.
fn read_step(
    file: &File,
    offset: Option<u64>,
    size: usize,
    buf: &mut Vec<u8>,
) -> std::io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        let got = buf.len();
        let want = (size - got).min(got.max(64 * 1024));
        buf.resize(got + want, 0);
        let at = offset.map_or(AT_POSITION, |off| off.saturating_add(got as u64));
        let read = rustix::io::preadv2(
            file,
            &mut [std::io::IoSliceMut::new(&mut buf[got..])],
            at,
            rustix::io::ReadWriteFlags::NOWAIT,
        );
        let n = read.unwrap_or(0);
        buf.truncate(got + n);
        read?;
        Ok(n == 0 || buf.len() == size)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (file, offset, size, buf);
        Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP))
    }
}

/// One step of a write of `data` at `offset` (the file position when
/// `None`) that must not wait on the disk; `written` counts what moved.
fn write_step(
    file: &File,
    offset: Option<u64>,
    data: &[u8],
    written: &mut usize,
) -> std::io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        if *written == data.len() {
            return Ok(true);
        }
        let at = offset.map_or(AT_POSITION, |off| off.saturating_add(*written as u64));
        let n = rustix::io::pwritev2(
            file,
            &[std::io::IoSlice::new(&data[*written..])],
            at,
            rustix::io::ReadWriteFlags::NOWAIT,
        )?;
        if n == 0 {
            return Err(std::io::Error::from_raw_os_error(libc::EIO));
        }
        *written += n;
        Ok(*written == data.len())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (file, offset, data, written);
        Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP))
    }
}

/// A read of `size` bytes from `offset` (the file position when `None`),
/// tried without waiting on the disk first.
///
/// When `can_park` is `false` (JIT fast-BIF probe) and a relative-position read
/// hits `EAGAIN` after reading partial bytes, the file position is rewound so
/// declining to synchronized dispatch loses no data.
fn read_cached(
    res: &CoreFileResource,
    offset: Option<u64>,
    size: usize,
    can_park: bool,
) -> Cached<Vec<u8>> {
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(CoreFileBacking::Host(file)) = guard.as_ref() else {
        return Cached::NotHost(Vec::new());
    };
    let mut buf = Vec::with_capacity(size.min(64 * 1024));
    if !res.waits_always.load(Ordering::Relaxed) {
        loop {
            match read_step(file, offset, size, &mut buf) {
                Ok(true) => return Cached::Done(Ok(buf)),
                Ok(false) => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.raw_os_error() == Some(libc::EOPNOTSUPP) => {
                    res.waits_always.store(true, Ordering::Relaxed);
                    break;
                }
                Err(e) => return Cached::Done(Err(io_error_to_posix(&e))),
            }
        }
    }
    if !can_park {
        if offset.is_none() && !buf.is_empty() {
            let mut file_ref = file;
            let _ = file_ref.seek(SeekFrom::Current(-(buf.len() as i64)));
        }
        return Cached::Decline;
    }
    match file.try_clone() {
        Ok(dup) => Cached::Wait(Box::new(move || {
            let left = size - buf.len();
            let rest = match offset {
                None => read_host(&dup, left)?,
                Some(off) => pread_host(&dup, off.saturating_add(buf.len() as u64), left)?,
            };
            buf.extend_from_slice(&rest);
            Ok(buf)
        })),
        Err(_) => {
            let left = size - buf.len();
            let res = match offset {
                None => read_host(file, left),
                Some(off) => pread_host(file, off.saturating_add(buf.len() as u64), left),
            };
            Cached::Done(res.map(|rest| {
                buf.extend_from_slice(&rest);
                buf
            }))
        }
    }
}

/// A write of `data` at `offset` (the file position when `None`), tried
/// without waiting on the disk first; the result counts the bytes written.
fn write_cached(
    res: &CoreFileResource,
    offset: Option<u64>,
    data: Vec<u8>,
) -> Cached<usize, Vec<u8>> {
    let attempt = transfer_cached(
        res,
        (data, 0usize),
        true,
        move |file, (data, written)| write_step(file, offset, data, written),
        move |file, (data, written)| {
            let left = &data[written..];
            let moved = match offset {
                None => write_host(file, left)?,
                Some(off) => pwrite_host(file, off.saturating_add(written as u64), left)?,
            };
            Ok((data, written + moved))
        },
    );
    match attempt {
        Cached::Done(result) => Cached::Done(result.map(|(_, written)| written)),
        Cached::Wait(job) => Cached::Wait(Box::new(move || job().map(|(_, written)| written))),
        Cached::Decline => Cached::Decline,
        Cached::NotHost((data, _)) => Cached::NotHost(data),
    }
}

/// Counts one completed read of `n` bytes.
fn count_read(res: &CoreFileResource, n: usize) {
    res.counters.read_ops.fetch_add(1, Ordering::Relaxed);
    if n > 0 {
        res.counters
            .bytes_read
            .fetch_add(n as u64, Ordering::Relaxed);
    }
}

/// Counts one completed write of `n` bytes.
fn count_write(res: &CoreFileResource, n: usize) {
    res.counters.write_ops.fetch_add(1, Ordering::Relaxed);
    res.counters
        .bytes_written
        .fetch_add(n as u64, Ordering::Relaxed);
}

/// Reads up to `size` bytes from the file position, stopping early at end of
/// file.
fn read_host(mut file: &File, size: usize) -> Result<Vec<u8>, PosixError> {
    let mut buf = Vec::with_capacity(size.min(64 * 1024));
    let mut chunk = [0u8; 8192];
    while buf.len() < size {
        let want = (size - buf.len()).min(chunk.len());
        match file.read(&mut chunk[..want]) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_error_to_posix(&e)),
        }
    }
    Ok(buf)
}

/// Writes all of `data` at the file position.
fn write_host(mut file: &File, data: &[u8]) -> Result<usize, PosixError> {
    let mut written = 0usize;
    while written < data.len() {
        match file.write(&data[written..]) {
            Ok(0) => return Err(PosixError::Eio),
            Ok(n) => written += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_error_to_posix(&e)),
        }
    }
    Ok(written)
}

/// Reads up to `size` bytes at `offset`, stopping early at end of file.
fn pread_host(file: &File, offset: u64, size: usize) -> Result<Vec<u8>, PosixError> {
    let mut buf = vec![0u8; size];
    let mut total = 0usize;
    while total < size {
        #[cfg(unix)]
        let r = file.read_at(&mut buf[total..], offset.saturating_add(total as u64));
        #[cfg(not(unix))]
        let r = Err(std::io::Error::from(std::io::ErrorKind::Unsupported));
        match r {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_error_to_posix(&e)),
        }
    }
    buf.truncate(total);
    Ok(buf)
}

/// Writes all of `data` at `offset`.
fn pwrite_host(file: &File, offset: u64, data: &[u8]) -> Result<usize, PosixError> {
    let mut written = 0usize;
    while written < data.len() {
        #[cfg(unix)]
        let r = file.write_at(&data[written..], offset.saturating_add(written as u64));
        #[cfg(not(unix))]
        let r = Err(std::io::Error::from(std::io::ErrorKind::Unsupported));
        match r {
            Ok(0) => return Err(PosixError::Eio),
            Ok(n) => written += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_error_to_posix(&e)),
        }
    }
    Ok(written)
}

/// A read's reply bytes: `None` (answered `eof`) when no byte was read.
fn nonempty(bytes: Vec<u8>) -> Option<Vec<u8>> {
    (!bytes.is_empty()).then_some(bytes)
}

fn do_read_handle(res: &CoreFileResource, size: usize) -> Result<Option<Vec<u8>>, PosixError> {
    if !res.read_access {
        return Err(PosixError::Ebadf);
    }
    let mut guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(backing) = guard.as_mut() else {
        return Err(PosixError::Einval);
    };
    // `read_nif_impl` and `pread_nif_impl` answer `eof` when no byte was read,
    // whatever the size; `prim_file.erl` serves a zero-size read itself.
    if size == 0 {
        count_read(res, 0);
        return Ok(None);
    }
    let buf = match backing {
        CoreFileBacking::Host(file) => read_host(file, size)?,
        CoreFileBacking::Immutable(cursor) => {
            let mut buf = Vec::with_capacity(size.min(64 * 1024));
            (&mut *cursor)
                .take(size as u64)
                .read_to_end(&mut buf)
                .map_err(|e| io_error_to_posix(&e))?;
            buf
        }
        CoreFileBacking::MemFs {
            fs, inode, cursor, ..
        } => {
            let bytes = fs.read_inode(inode)?;
            let start = usize::try_from(*cursor).unwrap_or(bytes.len());
            let avail = bytes.get(start..).unwrap_or(&[]);
            let n = avail.len().min(size);
            *cursor = cursor.saturating_add(n as u64);
            avail[..n].to_vec()
        }
    };
    count_read(res, buf.len());
    Ok(nonempty(buf))
}

fn do_write_handle(res: &CoreFileResource, data: &[u8]) -> Result<(), PosixError> {
    let mut guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(backing) = guard.as_mut() else {
        return Err(PosixError::Einval);
    };
    let written = match backing {
        CoreFileBacking::MemFs {
            fs,
            inode,
            cursor,
            append,
        } => {
            if !res.write_access {
                return Err(PosixError::Ebadf);
            }
            *cursor = fs.mutate_inode_at(inode, *cursor, data, *append)?;
            data.len()
        }
        CoreFileBacking::Host(file) => write_host(file, data)?,
        CoreFileBacking::Immutable(_) => return Err(PosixError::Ebadf),
    };
    count_write(res, written);
    Ok(())
}

fn do_pread_handle(
    res: &CoreFileResource,
    offset: u64,
    size: usize,
) -> Result<Option<Vec<u8>>, PosixError> {
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(backing) = guard.as_ref() else {
        return Err(PosixError::Einval);
    };
    // `read_nif_impl` and `pread_nif_impl` answer `eof` when no byte was read,
    // whatever the size; `prim_file.erl` serves a zero-size read itself.
    if size == 0 {
        count_read(res, 0);
        return Ok(None);
    }
    let in_memory = |bytes: &[u8]| {
        let start = usize::try_from(offset).ok()?;
        let avail = bytes.get(start..)?;
        Some(avail[..avail.len().min(size)].to_vec())
    };
    let buf = match backing {
        CoreFileBacking::Host(file) => pread_host(file, offset, size)?,
        CoreFileBacking::Immutable(cursor) => in_memory(cursor.get_ref()).unwrap_or_default(),
        CoreFileBacking::MemFs { fs, inode, .. } => {
            in_memory(&fs.read_inode(inode)?).unwrap_or_default()
        }
    };
    count_read(res, buf.len());
    Ok(nonempty(buf))
}

fn do_pwrite_handle(res: &CoreFileResource, offset: u64, data: &[u8]) -> Result<(), PosixError> {
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(backing) = guard.as_ref() else {
        return Err(PosixError::Einval);
    };
    let written = match backing {
        CoreFileBacking::MemFs { fs, inode, .. } => {
            if !res.write_access {
                return Err(PosixError::Ebadf);
            }
            fs.mutate_inode_at(inode, offset, data, false)?;
            data.len()
        }
        CoreFileBacking::Host(file) => pwrite_host(file, offset, data)?,
        CoreFileBacking::Immutable(_) => return Err(PosixError::Ebadf),
    };
    count_write(res, written);
    Ok(())
}

/// The handle a finishing dirty job reports to, unless it was closed meanwhile.
fn finished_handle(
    env: &CoreBifEnv<'_, '_, '_>,
    fd_v: BifVal<'_>,
) -> Option<Arc<CoreFileResource>> {
    let id = read_cold_handle_in_heap(&env.ctx.heap, fd_v.raw(BIF_RAW))?;
    file_registry_from_env(env).get_file(id)
}

/// `{ok, Data}`, `eof`, or `{error, Reason}` for a read.
fn reply_read<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    result: Result<Option<Vec<u8>>, PosixError>,
) -> BifRet<'call> {
    match result {
        Ok(Some(bytes)) => {
            let bin = alloc_binary_raw(&mut env.ctx.heap, &bytes);
            alloc_ok_tuple(env.ctx, bin)
        }
        Ok(None) => BifRet::ok(
            env.ctx
                .brand_raw(RawWord::atom(env.meta.atoms.intern("eof"))),
        ),
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `ok` or `{error, Reason}` for a write.
fn reply_write<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    result: Result<(), PosixError>,
) -> BifRet<'call> {
    match result {
        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// Finishes a dirty host read (`read_nif`, `pread_nif`): counts it on the
/// handle and replies.
fn finish_host_read<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    result: Result<Vec<u8>, PosixError>,
) -> BifRet<'call> {
    match finished_handle(env, args[0]) {
        Some(res) => reply_host_read(env, &res, result),
        None => reply_read(env, result.map(nonempty)),
    }
}

/// Counts a host read on its handle and replies.
fn reply_host_read<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    res: &CoreFileResource,
    result: Result<Vec<u8>, PosixError>,
) -> BifRet<'call> {
    if let Ok(bytes) = &result {
        count_read(res, bytes.len());
    }
    reply_read(env, result.map(nonempty))
}

/// Finishes a dirty host write (`write_nif`, `pwrite_nif`): counts it on the
/// handle and replies.
fn finish_host_write<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    result: Result<usize, PosixError>,
) -> BifRet<'call> {
    match finished_handle(env, args[0]) {
        Some(res) => reply_host_write(env, &res, result),
        None => reply_write(env, result.map(drop)),
    }
}

/// Counts a host write on its handle and replies.
fn reply_host_write<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    res: &CoreFileResource,
    result: Result<usize, PosixError>,
) -> BifRet<'call> {
    if let Ok(written) = &result {
        count_write(res, *written);
    }
    reply_write(env, result.map(drop))
}

// ---------------------------------------------------------------------------
// CoreBifFn entrypoints
// ---------------------------------------------------------------------------

/// `prim_file:open_nif/2`
pub fn cbif_prim_file_open_nif_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [path_v, modes_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // As in OTP, a bad argument raises before the name's own errors are reported.
    let modes = match parse_open_modes(env.ctx, env.meta.atoms, modes_v.raw(BIF_RAW)) {
        Ok(m) => m,
        Err(e) => return BifRet::err(e),
    };
    let path = match decode_native_binary_path(env, path_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(refused) => return refused,
    };
    let reg = file_registry_from_env(env);
    match open_file_without_host(&reg, &path, modes) {
        Some(opened) => reply_open(env, modes, opened, false),
        None => {
            #[cfg(target_os = "linux")]
            if modes.read
                && !modes.write
                && !modes.append
                && !modes.exclusive
                && !modes.directory
                && !modes.sync
                && !modes.skip_type_check
            {
                match fs_ops::try_open_regular_nonblocking(&path) {
                    fs_ops::NonBlockingOpen::Regular { file, .. } => {
                        return reply_open(env, modes, Ok(CoreFileBacking::Host(file)), true);
                    }
                    fs_ops::NonBlockingOpen::Err(posix) => {
                        let opened = bundle_fallback(&reg, &path, modes, Err(posix));
                        return reply_open(env, modes, opened, false);
                    }
                    fs_ops::NonBlockingOpen::Punt => {}
                }
            }
            run_dirty_job(
                env,
                args,
                TypedDirtySchedule::Io,
                move || {
                    let opened = open_os_file_direct_with_kind(&path, modes);
                    (path, modes, opened)
                },
                finish_host_open,
            )
        }
    }
}

/// Finishes a dirty host open: falls back to bundle bytes when the host open
/// failed, then registers the handle to the caller.
fn finish_host_open<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    (path, modes, opened): (PathBuf, CoreOpenModes, Result<(File, bool), PosixError>),
) -> BifRet<'call> {
    let reg = file_registry_from_env(env);
    let is_regular = opened.as_ref().is_ok_and(|(_, is_reg)| *is_reg);
    let opened = bundle_fallback(&reg, &path, modes, opened.map(|(file, _)| file));
    reply_open(env, modes, opened, is_regular)
}

/// `{ok, Handle}`, registering the opened backing to the caller, or
/// `{error, Reason}`.
fn reply_open<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    modes: CoreOpenModes,
    opened: Result<CoreFileBacking, PosixError>,
    is_regular: bool,
) -> BifRet<'call> {
    match opened {
        Ok(backing) => {
            let reg = file_registry_from_env(env);
            let cold = reg.insert_backing_with_kind(
                backing,
                env.meta.self_pid,
                modes.read,
                modes.write,
                is_regular,
            );
            let handle_w = alloc_cold_handle_in_heap(&mut env.ctx.heap, &cold);
            alloc_ok_tuple(env.ctx, handle_w)
        }
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// Closes a host file as `efile_close` does: one `close(2)`, never retried on
/// `EINTR` (the descriptor is gone either way), answering the errno it sets.
fn close_host(file: File) -> Result<(), PosixError> {
    #[cfg(test)]
    if let Some(errno) = tests::INJECTED_CLOSE_ERROR.with(std::cell::Cell::take) {
        // The file still closes through its owner; only the reported result differs.
        drop(file);
        return Err(errno);
    }
    #[cfg(unix)]
    {
        nix::unistd::close(file).map_err(|errno| crate::fs::posix::raw_errno_to_posix(errno as i32))
    }
    #[cfg(not(unix))]
    {
        drop(file);
        Ok(())
    }
}

/// `ok` or `{error, Posix}`, the reply of a host `close_nif`.
fn reply_close<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    closed: Result<(), PosixError>,
) -> BifRet<'call> {
    match closed {
        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:close_nif/1`
pub fn cbif_prim_file_close_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(id) = read_cold_handle_in_heap(&env.ctx.heap, fd_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let reg = file_registry_from_env(env);
    // `close_nif` answers `{error, einval}` for a file that is already closed.
    let Some(res) = reg.get_file(id) else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    let inline_close = !res.write_access && res.is_regular;
    if !inline_close && res.is_host_backing() && !env.can_park() {
        return dreamvm_core_bif::yielding::decline_call();
    }
    // Taking the backing is the single transition from open to closed: a close that
    // raced this one and took it first leaves nothing here to close.
    let Some(backing) = res.take_backing() else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    drop(res);
    reg.retire_file(id);
    match backing {
        CoreFileBacking::Host(file) if inline_close => reply_close(env, args, close_host(file)),
        // Closing a writable handle, FIFO, device, or unknown descriptor can
        // wait on the filesystem (a flush to a network filesystem, say).
        CoreFileBacking::Host(file) => run_dirty_job(
            env,
            args,
            TypedDirtySchedule::Io,
            move || close_host(file),
            reply_close,
        ),
        CoreFileBacking::MemFs { .. } | CoreFileBacking::Immutable(_) => {
            BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
        }
    }
}

/// `prim_file:delayed_close_nif/1`
pub fn cbif_prim_file_delayed_close_nif_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_prim_file_close_1(env, args)
}

/// `prim_file:read_nif/2`
pub fn cbif_prim_file_read_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_v, size_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_, res) = match resolve_file_resource(env.ctx, env.meta.atoms, fd_v.raw(BIF_RAW)) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    let size = match nif_nonneg_int64(env.ctx, env.meta.atoms, size_v.raw(BIF_RAW)) {
        Ok(s) if s > MAX_FILE_IO_BYTES as u64 => {
            return alloc_error_atom(env.ctx, env.meta.atoms, "enomem");
        }
        Ok(s) => s as usize,
        Err(ret) => return ret,
    };
    let can_park = env.can_park();
    if !can_park
        && (!res.is_regular || res.waits_always.load(Ordering::Relaxed))
        && res.is_host_backing()
    {
        return dreamvm_core_bif::yielding::decline_call();
    }
    match (size > 0 && res.read_access).then(|| read_cached(&res, None, size, can_park)) {
        Some(Cached::Done(result)) => reply_host_read(env, &res, result),
        Some(Cached::Wait(job)) => {
            run_dirty_job(env, args, TypedDirtySchedule::Io, job, finish_host_read)
        }
        Some(Cached::Decline) => dreamvm_core_bif::yielding::decline_call(),
        Some(Cached::NotHost(_)) | None => {
            let result = do_read_handle(&res, size);
            reply_read(env, result)
        }
    }
}

/// `prim_file:write_nif/2`
pub fn cbif_prim_file_write_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_v, data_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_, res) = match resolve_file_resource(env.ctx, env.meta.atoms, fd_v.raw(BIF_RAW)) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    let data = match read_iodata(env.ctx, data_v.raw(BIF_RAW), MAX_FILE_IO_BYTES) {
        Ok(d) => d,
        Err(e) => return BifRet::err(e),
    };
    match write_cached(&res, None, data) {
        Cached::Done(result) => reply_host_write(env, &res, result),
        Cached::Wait(job) => {
            run_dirty_job(env, args, TypedDirtySchedule::Io, job, finish_host_write)
        }
        Cached::Decline => dreamvm_core_bif::yielding::decline_call(),
        Cached::NotHost(data) => {
            let result = do_write_handle(&res, &data);
            reply_write(env, result)
        }
    }
}

/// `prim_file:pread_nif/3`
pub fn cbif_prim_file_pread_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_v, off_v, size_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_, res) = match resolve_file_resource(env.ctx, env.meta.atoms, fd_v.raw(BIF_RAW)) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    let (off, size) = match (
        nif_nonneg_int64(env.ctx, env.meta.atoms, off_v.raw(BIF_RAW)),
        nif_nonneg_int64(env.ctx, env.meta.atoms, size_v.raw(BIF_RAW)),
    ) {
        (Ok(_), Ok(size)) if size > MAX_FILE_IO_BYTES as u64 => {
            return alloc_error_atom(env.ctx, env.meta.atoms, "enomem");
        }
        (Ok(off), Ok(size)) => (off, size as usize),
        // `pread_nif_impl` checks that both are numbers before either's range.
        (Err(a), Err(b)) => return if b.is_err() { b } else { a },
        (Err(ret), _) | (_, Err(ret)) => return ret,
    };
    let can_park = env.can_park();
    if !can_park
        && (!res.is_regular || res.waits_always.load(Ordering::Relaxed))
        && res.is_host_backing()
    {
        return dreamvm_core_bif::yielding::decline_call();
    }
    match (size > 0).then(|| read_cached(&res, Some(off), size, can_park)) {
        Some(Cached::Done(result)) => reply_host_read(env, &res, result),
        Some(Cached::Wait(job)) => {
            run_dirty_job(env, args, TypedDirtySchedule::Io, job, finish_host_read)
        }
        Some(Cached::Decline) => dreamvm_core_bif::yielding::decline_call(),
        Some(Cached::NotHost(_)) | None => {
            let result = do_pread_handle(&res, off, size);
            reply_read(env, result)
        }
    }
}

/// `prim_file:pwrite_nif/3`
pub fn cbif_prim_file_pwrite_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_v, off_v, data_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_, res) = match resolve_file_resource(env.ctx, env.meta.atoms, fd_v.raw(BIF_RAW)) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    // `pwrite_nif_impl` rejects a non-number offset or bad iodata before it
    // range-checks the offset.
    let off = match nif_nonneg_int64(env.ctx, env.meta.atoms, off_v.raw(BIF_RAW)) {
        Err(ret) if ret.is_err() => return ret,
        off => off,
    };
    let data = match read_iodata(env.ctx, data_v.raw(BIF_RAW), MAX_FILE_IO_BYTES) {
        Ok(d) => d,
        Err(e) => return BifRet::err(e),
    };
    let off = match off {
        Ok(off) => off,
        Err(ret) => return ret,
    };
    match write_cached(&res, Some(off), data) {
        Cached::Done(result) => reply_host_write(env, &res, result),
        Cached::Wait(job) => {
            run_dirty_job(env, args, TypedDirtySchedule::Io, job, finish_host_write)
        }
        Cached::Decline => dreamvm_core_bif::yielding::decline_call(),
        Cached::NotHost(data) => {
            let result = do_pwrite_handle(&res, off, &data);
            reply_write(env, result)
        }
    }
}

fn do_seek(res: &CoreFileResource, mark: SeekFrom) -> Result<u64, PosixError> {
    let mut guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(backing) = guard.as_mut() else {
        return Err(PosixError::Einval);
    };
    let r = match backing {
        CoreFileBacking::Host(file) => file.seek(mark),
        CoreFileBacking::Immutable(cursor) => cursor.seek(mark),
        CoreFileBacking::MemFs {
            fs, inode, cursor, ..
        } => {
            let base = match mark {
                SeekFrom::Start(pos) => {
                    *cursor = pos;
                    return Ok(pos);
                }
                SeekFrom::Current(delta) => i64::try_from(*cursor)
                    .ok()
                    .and_then(|c| c.checked_add(delta))
                    .ok_or(PosixError::Einval)?,
                SeekFrom::End(delta) => i64::try_from(fs.read_inode(inode)?.len())
                    .ok()
                    .and_then(|len| len.checked_add(delta))
                    .ok_or(PosixError::Einval)?,
            };
            let pos = u64::try_from(base).map_err(|_| PosixError::Einval)?;
            *cursor = pos;
            return Ok(pos);
        }
    };
    r.map_err(|e| io_error_to_posix(&e))
}

/// `prim_file:seek_nif/3`
pub fn cbif_prim_file_seek_nif_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_v, mark_v, off_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_file_resource(env.ctx, env.meta.atoms, fd_v.raw(BIF_RAW)) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    let Some(off) = read_int_i64(&env.ctx.heap, off_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(mark_name) = atom_name_owned(env.meta.atoms, mark_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let seek = match mark_name.as_str() {
        "bof" => {
            if off < 0 {
                return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
            }
            SeekFrom::Start(off as u64)
        }
        "cur" => SeekFrom::Current(off),
        "eof" => SeekFrom::End(off),
        _ => return BifRet::err(BifErr::BadArg),
    };
    match do_seek(&res, seek) {
        Ok(pos) => {
            let pos_w = alloc_u64_word(&mut env.ctx.heap, pos);
            alloc_ok_tuple(env.ctx, pos_w)
        }
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:sync_nif/2` (`DataOnly = 0 | 1`)
pub fn cbif_prim_file_sync_nif_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_v, data_only_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_file_resource(env.ctx, env.meta.atoms, fd_v.raw(BIF_RAW)) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    let Some(data_only) = read_int_i64(&env.ctx.heap, data_only_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let sync = move |file: &File| {
        let synced = if data_only == 0 {
            file.sync_all()
        } else {
            file.sync_data()
        };
        synced.map_err(|e| io_error_to_posix(&e))
    };
    let dup = {
        let guard = res
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.as_ref() {
            None => return alloc_error_atom(env.ctx, env.meta.atoms, "einval"),
            // In-memory backings have nothing to flush.
            Some(CoreFileBacking::Immutable(_) | CoreFileBacking::MemFs { .. }) => {
                return BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)));
            }
            Some(CoreFileBacking::Host(file)) => {
                if !env.can_park() {
                    return dreamvm_core_bif::yielding::decline_call();
                }
                match file.try_clone() {
                    Ok(dup) => dup,
                    // Without a duplicate the sync runs here, waiting if it must.
                    Err(_) => {
                        let synced = sync(file);
                        drop(guard);
                        return reply_write(env, synced);
                    }
                }
            }
        }
    };
    run_dirty_job(
        env,
        args,
        TypedDirtySchedule::Io,
        move || sync(&dup),
        finish_host_call,
    )
}

/// Finishes a dirty host call that answers `ok` or `{error, Reason}`.
fn finish_host_call<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    result: Result<(), PosixError>,
) -> BifRet<'call> {
    reply_write(env, result)
}

/// `prim_file:truncate_nif/1`
pub fn cbif_prim_file_truncate_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_file_resource(env.ctx, env.meta.atoms, fd_v.raw(BIF_RAW)) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    let mut guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(backing) = guard.as_mut() else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    if let CoreFileBacking::MemFs {
        fs, inode, cursor, ..
    } = backing
    {
        if !res.write_access {
            return alloc_error_atom(env.ctx, env.meta.atoms, "eacces");
        }
        return match fs.truncate_inode(inode, *cursor) {
            Ok(()) => {
                res.counters.write_ops.fetch_add(1, Ordering::Relaxed);
                BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
            }
            Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
        };
    }
    let CoreFileBacking::Host(file) = backing else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "ebadf");
    };
    if !res.write_access {
        return alloc_error_atom(env.ctx, env.meta.atoms, "eacces");
    }
    if !env.can_park() {
        return dreamvm_core_bif::yielding::decline_call();
    }
    let Ok(file) = file.try_clone() else {
        let result = truncate_host(file);
        drop(guard);
        return finish_host_truncate(env, args, result);
    };
    drop(guard);
    run_dirty_job(
        env,
        args,
        TypedDirtySchedule::Io,
        move || truncate_host(&file),
        finish_host_truncate,
    )
}

/// Truncates a host file at its position.
fn truncate_host(mut file: &File) -> Result<(), PosixError> {
    let pos = file.stream_position().map_err(|e| io_error_to_posix(&e))?;
    file.set_len(pos).map_err(|e| io_error_to_posix(&e))
}

/// Finishes a host truncate: counts it as a write on the handle and replies.
fn finish_host_truncate<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    result: Result<(), PosixError>,
) -> BifRet<'call> {
    if let (Ok(()), Some(res)) = (&result, finished_handle(env, args[0])) {
        res.counters.write_ops.fetch_add(1, Ordering::Relaxed);
    }
    reply_write(env, result)
}

/// `prim_file:allocate_nif/3`
pub fn cbif_prim_file_allocate_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_v, off_v, len_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_file_resource(env.ctx, env.meta.atoms, fd_v.raw(BIF_RAW)) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    let (off, len) = match nif_offset_and_length(
        env.ctx,
        env.meta.atoms,
        off_v.raw(BIF_RAW),
        len_v.raw(BIF_RAW),
    ) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(backing) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    let CoreFileBacking::Host(file) = backing else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "enotsup");
    };
    #[cfg(target_os = "linux")]
    {
        match allocate_host_file(file, off, len) {
            Ok(()) => {
                res.counters.write_ops.fetch_add(1, Ordering::Relaxed);
                BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
            }
            Err(errno) => {
                let reason = crate::fs::errno::errno_to_atom(errno);
                alloc_error_atom(env.ctx, env.meta.atoms, reason.as_str())
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (file, off, len);
        alloc_error_atom(env.ctx, env.meta.atoms, "enotsup")
    }
}

/// `prim_file:advise_nif/4`
pub fn cbif_prim_file_advise_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_v, off_v, len_v, adv_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_file_resource(env.ctx, env.meta.atoms, fd_v.raw(BIF_RAW)) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    let (off, len) = match nif_offset_and_length(
        env.ctx,
        env.meta.atoms,
        off_v.raw(BIF_RAW),
        len_v.raw(BIF_RAW),
    ) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    // OTP answers einval for any advice that is not one of these atoms.
    let Some(adv_name) = atom_name_owned(env.meta.atoms, adv_v.raw(BIF_RAW)) else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    if !matches!(
        adv_name.as_str(),
        "normal" | "random" | "sequential" | "will_need" | "dont_need" | "no_reuse"
    ) {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    }
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(backing) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    let CoreFileBacking::Host(file) = backing else {
        return BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)));
    };
    #[cfg(target_os = "linux")]
    {
        let advice = match adv_name.as_str() {
            "normal" => rustix::fs::Advice::Normal,
            "random" => rustix::fs::Advice::Random,
            "sequential" => rustix::fs::Advice::Sequential,
            "will_need" => rustix::fs::Advice::WillNeed,
            "dont_need" => rustix::fs::Advice::DontNeed,
            "no_reuse" => rustix::fs::Advice::NoReuse,
            _ => unreachable!("advice validated above"),
        };
        match rustix::fs::fadvise(file, off, std::num::NonZeroU64::new(len), advice) {
            Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
            Err(errno) => {
                let reason = crate::fs::errno::errno_to_atom(errno);
                alloc_error_atom(env.ctx, env.meta.atoms, reason.as_str())
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (file, off, len, adv_name);
        BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
    }
}

/// `prim_file:read_handle_info_nif/1` -> `#file_info{}` (POSIX times) | `{error, Reason}`
pub fn cbif_prim_file_read_handle_info_nif_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_id, res) = match resolve_file_resource(env.ctx, env.meta.atoms, fd_v.raw(BIF_RAW)) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(backing) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    if let CoreFileBacking::MemFs { fs, inode, .. } = backing {
        return match fs.stat_inode(inode) {
            Ok(info) => {
                let w = alloc_file_info_record(env.ctx, env.meta.atoms, &info);
                BifRet::ok(env.ctx.brand_raw(w))
            }
            Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
        };
    }
    let CoreFileBacking::Host(file) = backing else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "enotsup");
    };
    match fs_ops::read_handle_info(file, FileTimeFormat::Posix) {
        Ok(info) => {
            let w = alloc_file_info_record(env.ctx, env.meta.atoms, &info);
            BifRet::ok(env.ctx.brand_raw(w))
        }
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:get_handle_nif/1`
pub fn cbif_prim_file_get_handle_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (id, res) = match resolve_file_resource(env.ctx, env.meta.atoms, fd_v.raw(BIF_RAW)) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(backing) = guard.as_ref() else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "einval");
    };
    match backing {
        CoreFileBacking::Host(file) => {
            #[cfg(unix)]
            {
                use std::os::unix::io::AsRawFd;
                // `efile_get_handle` answers the descriptor's bytes, unwrapped.
                let fd_num = file.as_raw_fd();
                let bytes = fd_num.to_ne_bytes();
                let bin = alloc_binary_raw(&mut env.ctx.heap, &bytes);
                BifRet::ok(env.ctx.brand_raw(bin))
            }
            #[cfg(not(unix))]
            {
                let _ = file;
                alloc_error_atom(env.ctx, env.meta.atoms, "enotsup")
            }
        }
        CoreFileBacking::Immutable(_) | CoreFileBacking::MemFs { .. } => {
            let bytes = dreamvm_resources::encode_immutable_sendfile_handle(id);
            let bin = alloc_binary_raw(&mut env.ctx.heap, &bytes);
            BifRet::ok(env.ctx.brand_raw(bin))
        }
    }
}

/// `prim_file:file_desc_to_ref_nif/1`
pub fn cbif_prim_file_file_desc_to_ref_nif_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_int_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let reg = file_registry_from_env(env);
    if !matches!(reg.vfs_policy(), CoreVfsPolicy::HostUnrestricted) {
        return alloc_error_atom(env.ctx, env.meta.atoms, "eacces");
    }
    // `file_desc_to_ref_nif`: a number that fits a C `int`, else `badarg`.
    let Some(fd_num) = fd_int_v
        .raw(BIF_RAW)
        .as_small()
        .and_then(|n| i32::try_from(n).ok())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    if let Some(replay) = reg.open_configfd_replay(fd_num) {
        let cold = reg.insert_backing(replay, env.meta.self_pid, true, false);
        let handle_w = alloc_cold_handle_in_heap(&mut env.ctx.heap, &cold);
        return alloc_ok_tuple(env.ctx, handle_w);
    }
    #[cfg(unix)]
    match crate::fs::adopt_fd::adopt_descriptor(fd_num) {
        // The handle's modes live on the Erlang side; the kernel answers a read
        // or write the descriptor does not allow.
        Ok(file) => {
            let cold = reg.insert_file(file, env.meta.self_pid, true, true);
            let handle_w = alloc_cold_handle_in_heap(&mut env.ctx.heap, &cold);
            alloc_ok_tuple(env.ctx, handle_w)
        }
        Err(errno) => {
            let reason = crate::fs::errno::errno_to_atom(errno);
            alloc_error_atom(env.ctx, env.meta.atoms, reason.as_str())
        }
    }
    #[cfg(not(unix))]
    {
        let _ = fd_num;
        alloc_error_atom(env.ctx, env.meta.atoms, "enotsup")
    }
}

/// `prim_file:ipread_s32bu_p32bu_nif/3`
pub fn cbif_prim_file_ipread_s32bu_p32bu_nif_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [fd_v, off_v, max_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (_, res) = match resolve_file_resource(env.ctx, env.meta.atoms, fd_v.raw(BIF_RAW)) {
        Ok(pair) => pair,
        Err(ret) => return ret,
    };
    // `ipread_s32bu_p32bu_nif_impl`: both numbers, then an offset that is a
    // non-negative int64 and a maximum below 2^31; a negative maximum admits no
    // payload, so it reads as `eof`.
    let (off, max_sz) = match (
        nif_nonneg_int64(env.ctx, env.meta.atoms, off_v.raw(BIF_RAW)),
        nif_nonneg_int64(env.ctx, env.meta.atoms, max_v.raw(BIF_RAW)),
    ) {
        (Ok(off), Ok(max)) if max < (1 << 31) => (off as i64, max as i64),
        (Ok(_), Ok(_)) => return alloc_error_atom(env.ctx, env.meta.atoms, "einval"),
        (Err(a), Err(b)) => return if b.is_err() { b } else { a },
        (Err(ret), Ok(_)) => return ret,
        (Ok(off), Err(ret)) => match read_int_i64(&env.ctx.heap, max_v.raw(BIF_RAW)) {
            Some(max) if max < 0 => (off as i64, max),
            _ => return ret,
        },
    };
    // Both reads are positional, so a record that would wait is read again
    // whole on the dirty I/O pool.
    let can_park = env.can_park();
    let attempt = transfer_cached(
        &res,
        (Vec::new(), None),
        can_park,
        move |file, (reads, out): &mut IpreadDone| {
            reads.clear();
            let mut waits = None;
            let result = ipread(off, max_sz, |offset, size| {
                let mut buf = Vec::with_capacity(size.min(64 * 1024));
                loop {
                    match read_step(file, Some(offset), size, &mut buf) {
                        Ok(true) => break,
                        Ok(false) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                || e.raw_os_error() == Some(libc::EOPNOTSUPP) =>
                        {
                            waits = Some(e);
                            return Err(PosixError::Eagain);
                        }
                        Err(e) => return Err(io_error_to_posix(&e)),
                    }
                }
                reads.push(buf.len());
                Ok(nonempty(buf))
            });
            match waits {
                Some(e) => Err(e),
                None => {
                    *out = Some(result);
                    Ok(true)
                }
            }
        },
        move |file, _| {
            let mut reads = Vec::with_capacity(2);
            let result = ipread(off, max_sz, |offset, size| {
                let bytes = pread_host(file, offset, size)?;
                reads.push(bytes.len());
                Ok(nonempty(bytes))
            });
            Ok((reads, Some(result)))
        },
    );
    match attempt {
        Cached::Done(done) => reply_host_ipread(env, &res, done),
        Cached::Wait(job) => {
            run_dirty_job(env, args, TypedDirtySchedule::Io, job, finish_host_ipread)
        }
        Cached::Decline => dreamvm_core_bif::yielding::decline_call(),
        Cached::NotHost(_) => {
            let result = ipread(off, max_sz, |offset, size| {
                do_pread_handle(&res, offset, size)
            });
            reply_ipread(env, result)
        }
    }
}

/// The reads an `ipread_s32bu_p32bu` made (bytes each) and its result, once
/// it has one.
type IpreadDone = (Vec<usize>, Option<Result<Option<IpreadRecord>, PosixError>>);

/// An `ipread_s32bu_p32bu` record: the payload size and position read from
/// the big-endian header at the offset, and the payload (`None` when no
/// payload byte was read).
type IpreadRecord = (u32, u32, Option<Vec<u8>>);

/// Reads the header at `off` and then its payload with `pread`. `None` is
/// `eof`: a short header or a payload larger than `max_sz`.
fn ipread(
    off: i64,
    max_sz: i64,
    mut pread: impl FnMut(u64, usize) -> Result<Option<Vec<u8>>, PosixError>,
) -> Result<Option<IpreadRecord>, PosixError> {
    let Some(header) = pread(off as u64, 8)? else {
        return Ok(None);
    };
    let [b0, b1, b2, b3, b4, b5, b6, b7] = *header.as_slice() else {
        return Ok(None);
    };
    let size = u32::from_be_bytes([b0, b1, b2, b3]);
    let ptr = u32::from_be_bytes([b4, b5, b6, b7]);
    if i64::from(size) > max_sz {
        return Ok(None);
    }
    // `max_sz` admits up to 2 GiB; a read answers `enomem` past the same extent a
    // plain `pread` does, before the payload buffer is sized from the file's header.
    if size as usize > MAX_FILE_IO_BYTES {
        return Err(PosixError::Enomem);
    }
    let payload = pread(u64::from(ptr), size as usize)?;
    Ok(Some((size, ptr, payload)))
}

/// `{ok, {Size, Pointer, Data | eof}}`, `eof`, or `{error, Reason}`.
fn reply_ipread<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    result: Result<Option<IpreadRecord>, PosixError>,
) -> BifRet<'call> {
    let eof_w = RawWord::atom(env.meta.atoms.intern("eof"));
    let (size, ptr, payload) = match result {
        Ok(Some(record)) => record,
        Ok(None) => return BifRet::ok(env.ctx.brand_raw(eof_w)),
        Err(posix) => return alloc_posix_error(env.ctx, env.meta.atoms, posix),
    };
    // No payload byte read, even for an empty payload, is `eof` in the result.
    let data_w = match payload {
        Some(payload) => alloc_binary_raw(&mut env.ctx.heap, &payload),
        None => eof_w,
    };
    let sz_w = alloc_u64_word(&mut env.ctx.heap, u64::from(size));
    let ptr_w = alloc_u64_word(&mut env.ctx.heap, u64::from(ptr));
    let tup = alloc_tuple3_raw(env.ctx, sz_w, ptr_w, data_w);
    alloc_ok_tuple(env.ctx, tup)
}

/// Finishes a dirty `ipread_s32bu_p32bu`: counts each read on the handle and
/// replies.
fn finish_host_ipread<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    done: Result<IpreadDone, PosixError>,
) -> BifRet<'call> {
    match finished_handle(env, args[0]) {
        Some(res) => reply_host_ipread(env, &res, done),
        None => reply_ipread(env, done.and_then(|(_, result)| result.unwrap_or(Ok(None)))),
    }
}

/// Counts a host `ipread_s32bu_p32bu`'s reads on its handle and replies.
fn reply_host_ipread<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    res: &CoreFileResource,
    done: Result<IpreadDone, PosixError>,
) -> BifRet<'call> {
    let result = done.and_then(|(reads, result)| {
        for n in reads {
            count_read(res, n);
        }
        result.unwrap_or(Ok(None))
    });
    reply_ipread(env, result)
}

// ---------------------------------------------------------------------------
// Path-based NIFs & wrappers
// ---------------------------------------------------------------------------

/// `prim_file:read_info_nif/2` (`(NativeName, FollowLinks :: integer()) -> #file_info{} | {error, Posix}`)
pub fn cbif_prim_file_read_info_nif_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [path_v, follow_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // As in OTP, a bad argument raises before the name's own errors are reported.
    // `enif_get_int`: a C `int`, so a boolean, a float or a wider integer is badarg.
    let Some(follow) = read_int_i64(&env.ctx.heap, follow_v.raw(BIF_RAW))
        .and_then(|n| i32::try_from(n).ok())
        .map(|n| n != 0)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let path = match decode_native_binary_path(env, path_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(refused) => return refused,
    };
    let reg = file_registry_from_env(env);
    match read_info_without_host(&reg, &path, FileTimeFormat::Posix, follow) {
        Some(info) => reply_info_nif(env, args, info),
        None => run_dirty_job(
            env,
            args,
            TypedDirtySchedule::Io,
            move || read_info_host(&path, FileTimeFormat::Posix, follow),
            reply_info_nif,
        ),
    }
}

/// `#file_info{}` or `{error, Reason}` for `read_info_nif`.
fn reply_info_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    info: Result<FileInfo, PosixError>,
) -> BifRet<'call> {
    match info {
        Ok(info) => {
            let w = alloc_file_info_record(env.ctx, env.meta.atoms, &info);
            BifRet::ok(env.ctx.brand_raw(w))
        }
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

fn cbif_read_file_info_common<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    path_w: RawWord,
    opts_w: RawWord,
    follow: bool,
) -> BifRet<'call> {
    // `proplist_get_value/3` runs first in `prim_file.erl`, stopping at the first `time`
    // property; an unusable selection is refused after `stat`/`lstat` (`adjust_times/2`),
    // so missing paths still return `{error, enoent}`.
    let fmt = match parse_time_format_opts(env.ctx, env.meta.atoms, opts_w) {
        Ok(fmt) => fmt,
        Err(ret) => return ret,
    };
    let path = match decode_path_arg(env.ctx, env.meta.atoms, path_w) {
        Ok(DecodedPath::Path(p)) => p,
        Ok(DecodedPath::BadPath) => return alloc_error_atom(env.ctx, env.meta.atoms, "badarg"),
        Err(e) => return BifRet::err(e),
    };
    let probe_fmt = fmt.unwrap_or(FileTimeFormat::Posix);
    let bad_time = fmt.is_none();
    let reg = file_registry_from_env(env);
    match read_info_without_host(&reg, &path, probe_fmt, follow) {
        Some(info) => reply_file_info(env, args, (bad_time, info)),
        None => run_dirty_job(
            env,
            args,
            TypedDirtySchedule::Io,
            move || (bad_time, read_info_host(&path, probe_fmt, follow)),
            reply_file_info,
        ),
    }
}

/// `{ok, #file_info{}}` or `{error, Reason}` for `read_file_info` and
/// `read_link_info`; an unknown time option answers `{error, badarg}` once
/// the path is found.
fn reply_file_info<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    (bad_time, info): (bool, Result<FileInfo, PosixError>),
) -> BifRet<'call> {
    match info {
        Ok(_) if bad_time => alloc_error_atom(env.ctx, env.meta.atoms, "badarg"),
        Ok(info) => {
            let rec = alloc_file_info_record(env.ctx, env.meta.atoms, &info);
            alloc_ok_tuple(env.ctx, rec)
        }
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:read_file_info/1`
pub fn cbif_prim_file_read_file_info_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [p] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    cbif_read_file_info_common(env, args, p.raw(BIF_RAW), RawWord::NIL, true)
}

/// `prim_file:read_file_info/2`
pub fn cbif_prim_file_read_file_info_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [p, o] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    cbif_read_file_info_common(env, args, p.raw(BIF_RAW), o.raw(BIF_RAW), true)
}

/// `prim_file:read_link_info/1`
pub fn cbif_prim_file_read_link_info_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [p] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    cbif_read_file_info_common(env, args, p.raw(BIF_RAW), RawWord::NIL, false)
}

/// `prim_file:read_link_info/2`
pub fn cbif_prim_file_read_link_info_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [p, o] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    cbif_read_file_info_common(env, args, p.raw(BIF_RAW), o.raw(BIF_RAW), false)
}

#[cfg(unix)]
enum AttrWriteTarget {
    HostPath(PathBuf),
    Preopen(PreopenTarget),
}

#[cfg(unix)]
fn check_host_attr_write_target(
    reg: &CoreFileRegistry,
    op: &str,
    path: &Path,
) -> Result<AttrWriteTarget, PosixError> {
    let state = reg.vfs_state();
    match &state.policy {
        CoreVfsPolicy::HostUnrestricted => Ok(AttrWriteTarget::HostPath(path.to_path_buf())),
        CoreVfsPolicy::DenyAll { audit }
        | CoreVfsPolicy::ReadOnlyBundle { audit }
        | CoreVfsPolicy::BoundedMemFs { audit, .. } => {
            if let Some(cb) = audit {
                cb(op, path);
            }
            Err(PosixError::Eacces)
        }
        CoreVfsPolicy::PreopenDir { .. } => state
            .run_preopen(op, path, true, |root| {
                resolve_preopen_at(root.fd, root.canonical_root, path, true)
            })
            .map(AttrWriteTarget::Preopen),
    }
}

/// `prim_file:set_permissions_nif/2`
pub fn cbif_prim_file_set_permissions_nif_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [path_v, perm_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(mode_i) = read_int_i64(&env.ctx.heap, perm_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(mode) = u32::try_from(mode_i) else {
        return BifRet::err(BifErr::BadArg);
    };
    let path = match decode_native_binary_path(env, path_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(refused) => return refused,
    };
    #[cfg(unix)]
    {
        let reg = file_registry_from_env(env);
        let target = match check_host_attr_write_target(&reg, "set_permissions", &path) {
            Ok(t) => t,
            Err(posix) => return alloc_posix_error(env.ctx, env.meta.atoms, posix),
        };
        use rustix::fs::{AtFlags, CWD, Mode, OFlags, chmodat, fchmod, openat};

        #[allow(clippy::cast_possible_truncation, clippy::unnecessary_cast)]
        fn mode_from_u32(bits: u32) -> Mode {
            Mode::from_bits_truncate(bits as _)
        }
        let masked = mode & 0o6777;
        let res = match target {
            AttrWriteTarget::HostPath(p) => {
                chmodat(CWD, &p, mode_from_u32(masked), AtFlags::empty()).or_else(|_| {
                    chmodat(CWD, &p, mode_from_u32(masked & !0o6000), AtFlags::empty())
                })
            }
            AttrWriteTarget::Preopen(PreopenTarget::Dir(dir_fd)) => {
                fchmod(&dir_fd, mode_from_u32(masked))
                    .or_else(|_| fchmod(&dir_fd, mode_from_u32(masked & !0o6000)))
            }
            // Open with `O_NOFOLLOW` before `fchmod` so a concurrent symlink
            // swap at `leaf` cannot escape the preopen capability root.
            AttrWriteTarget::Preopen(PreopenTarget::Entry { parent, leaf }) => openat(
                &parent,
                &leaf,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|e| {
                if e == rustix::io::Errno::LOOP {
                    rustix::io::Errno::ACCESS
                } else {
                    e
                }
            })
            .and_then(|fd| {
                fchmod(&fd, mode_from_u32(masked))
                    .or_else(|_| fchmod(&fd, mode_from_u32(masked & !0o6000)))
            }),
        };
        match res {
            Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
            Err(errno) => {
                let reason = crate::fs::errno::errno_to_atom(errno);
                alloc_error_atom(env.ctx, env.meta.atoms, reason.as_str())
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        alloc_error_atom(env.ctx, env.meta.atoms, "enotsup")
    }
}

/// `prim_file:set_owner_nif/3`
pub fn cbif_prim_file_set_owner_nif_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [path_v, uid_v, gid_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(uid_i) = read_int_i64(&env.ctx.heap, uid_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(gid_i) = read_int_i64(&env.ctx.heap, gid_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (Ok(uid), Ok(gid)) = (i32::try_from(uid_i), i32::try_from(gid_i)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let path = match decode_native_binary_path(env, path_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(refused) => return refused,
    };
    #[cfg(unix)]
    {
        let reg = file_registry_from_env(env);
        let target = match check_host_attr_write_target(&reg, "set_owner", &path) {
            Ok(t) => t,
            Err(posix) => return alloc_posix_error(env.ctx, env.meta.atoms, posix),
        };
        use rustix::fs::{AtFlags, CWD, Gid, Uid, chownat, fchown};
        let u = (uid != -1).then(|| Uid::from_raw(uid as u32));
        let g = (gid != -1).then(|| Gid::from_raw(gid as u32));
        let res = match target {
            AttrWriteTarget::HostPath(p) => chownat(CWD, &p, u, g, AtFlags::empty()),
            AttrWriteTarget::Preopen(PreopenTarget::Dir(dir_fd)) => fchown(&dir_fd, u, g),
            AttrWriteTarget::Preopen(PreopenTarget::Entry { parent, leaf }) => {
                chownat(&parent, &leaf, u, g, AtFlags::SYMLINK_NOFOLLOW)
            }
        };
        match res {
            Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
            Err(errno) => {
                let reason = crate::fs::errno::errno_to_atom(errno);
                alloc_error_atom(env.ctx, env.meta.atoms, reason.as_str())
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, uid, gid);
        alloc_error_atom(env.ctx, env.meta.atoms, "enotsup")
    }
}

/// `prim_file:set_time_nif/4` (`(Path, AtimeSec, MtimeSec, CtimeSec)`)
pub fn cbif_prim_file_set_time_nif_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [path_v, atime_v, mtime_v, ctime_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // As in OTP, a bad argument raises before the name's own errors are reported.
    let Some(atime) = read_int_i64(&env.ctx.heap, atime_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(mtime) = read_int_i64(&env.ctx.heap, mtime_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(_ctime) = read_int_i64(&env.ctx.heap, ctime_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let path = match decode_native_binary_path(env, path_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(refused) => return refused,
    };
    let _ = Duration::from_secs(0);
    let _ = UNIX_EPOCH;
    #[cfg(unix)]
    {
        let reg = file_registry_from_env(env);
        let target = match check_host_attr_write_target(&reg, "set_time", &path) {
            Ok(t) => t,
            Err(posix) => return alloc_posix_error(env.ctx, env.meta.atoms, posix),
        };
        use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, futimens, utimensat};
        let ts = Timestamps {
            last_access: Timespec {
                tv_sec: atime,
                tv_nsec: 0,
            },
            last_modification: Timespec {
                tv_sec: mtime,
                tv_nsec: 0,
            },
        };
        let res = match target {
            AttrWriteTarget::HostPath(p) => utimensat(CWD, &p, &ts, AtFlags::empty()),
            AttrWriteTarget::Preopen(PreopenTarget::Dir(dir_fd)) => futimens(&dir_fd, &ts),
            AttrWriteTarget::Preopen(PreopenTarget::Entry { parent, leaf }) => {
                utimensat(&parent, &leaf, &ts, AtFlags::SYMLINK_NOFOLLOW)
            }
        };
        match res {
            Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
            Err(errno) => {
                let reason = crate::fs::errno::errno_to_atom(errno);
                alloc_error_atom(env.ctx, env.meta.atoms, reason.as_str())
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, atime, mtime);
        alloc_error_atom(env.ctx, env.meta.atoms, "enotsup")
    }
}

/// `prim_file:list_dir_nif/1` -> `{ok, [NativeEntryBinary]} | {error, Posix}`
pub fn cbif_prim_file_list_dir_nif_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [path_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let path = match decode_native_binary_path(env, path_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(refused) => return refused,
    };
    let reg = file_registry_from_env(env);
    match list_dir_without_host(&reg, &path) {
        Some(entries) => reply_list_dir_nif(env, args, entries),
        None => run_dirty_job(
            env,
            args,
            TypedDirtySchedule::Io,
            list_host_dir(&reg, &path),
            reply_list_dir_nif,
        ),
    }
}

/// `{ok, [Name]}` with binary names, or `{error, Reason}`, for `list_dir_nif`.
fn reply_list_dir_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    entries: Result<Vec<Vec<u8>>, PosixError>,
) -> BifRet<'call> {
    match entries {
        Ok(entries) => {
            if entries.len() > MAX_FILE_LIST_ELEMS {
                return BifRet::err(BifErr::SystemLimit);
            }
            let mut list = RawWord::NIL;
            for name in entries.into_iter().rev() {
                let bin_raw = alloc_binary_raw(&mut env.ctx.heap, &name);
                let bin = env.ctx.brand_raw(bin_raw);
                let tail = env.ctx.brand_raw(list);
                list = env.ctx.cons(bin, tail).raw(BIF_RAW);
            }
            alloc_ok_tuple(env.ctx, list)
        }
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

fn cbif_list_dir_common<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    path_w: RawWord,
    skip_invalid: bool,
) -> BifRet<'call> {
    let path = match decode_path_arg(env.ctx, env.meta.atoms, path_w) {
        Ok(DecodedPath::Path(p)) => p,
        Ok(DecodedPath::BadPath) => return alloc_error_atom(env.ctx, env.meta.atoms, "badarg"),
        Err(e) => return BifRet::err(e),
    };
    let reg = file_registry_from_env(env);
    match list_dir_without_host(&reg, &path) {
        Some(entries) => reply_list_dir(env, args, (skip_invalid, entries)),
        None => {
            let list = list_host_dir(&reg, &path);
            run_dirty_job(
                env,
                args,
                TypedDirtySchedule::Io,
                move || (skip_invalid, list()),
                reply_list_dir,
            )
        }
    }
}

/// `{ok, [Name]}` with names as the native name encoding gives them, or
/// `{error, Reason}`, for `list_dir` and `list_dir_all`. A name that is not valid
/// UTF-8 under a UTF-8 encoding is kept as a binary by `list_dir_all`; `list_dir`
/// (`skip_invalid`) follows the `+fnu` warning mode as `list_dir_convert/3` does,
/// skipping it for `warning` and `ignore` and answering
/// `{error, {no_translation, RawName}}` for `error`.
fn reply_list_dir<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    (skip_invalid, entries): (bool, Result<Vec<Vec<u8>>, PosixError>),
) -> BifRet<'call> {
    let entries = match entries {
        Ok(entries) if entries.len() > MAX_FILE_LIST_ELEMS => {
            return BifRet::err(BifErr::SystemLimit);
        }
        Ok(entries) => entries,
        Err(posix) => return alloc_posix_error(env.ctx, env.meta.atoms, posix),
    };
    let utf8 =
        crate::fs::encoding::resolve_native_name_encoding() == crate::fs::NativeNameEncoding::Utf8;
    let mut words = Vec::with_capacity(entries.len());
    for raw in entries {
        let name = if !utf8 {
            alloc_charlist(env.ctx, &raw)
        } else {
            match core::str::from_utf8(&raw) {
                Ok(s) => alloc_utf8_charlist(env.ctx, s),
                Err(_) if !skip_invalid => Ok(alloc_binary_raw(&mut env.ctx.heap, &raw)),
                Err(_) => match crate::fs::encoding::resolve_filename_warning_mode() {
                    FilenameWarningMode::Warning | FilenameWarningMode::Ignore => continue,
                    FilenameWarningMode::Error => {
                        let raw_name = alloc_binary_raw(&mut env.ctx.heap, &raw);
                        let tag = RawWord::atom(env.meta.atoms.intern("no_translation"));
                        let reason = alloc_tuple2_raw(env.ctx, tag, raw_name);
                        let err = RawWord::atom(env.meta.atoms.intern("error"));
                        let reply = alloc_tuple2_raw(env.ctx, err, reason);
                        return BifRet::ok(env.ctx.brand_raw(reply));
                    }
                },
            }
        };
        match name {
            Ok(word) => words.push(word),
            Err(e) => return BifRet::err(e),
        }
    }
    let list = alloc_list_words(env.ctx, &words);
    alloc_ok_tuple(env.ctx, list)
}

/// `prim_file:list_dir/1`
pub fn cbif_prim_file_list_dir_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [p] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    cbif_list_dir_common(env, args, p.raw(BIF_RAW), true)
}

/// `prim_file:list_dir_all/1`
pub fn cbif_prim_file_list_dir_all_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [p] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    cbif_list_dir_common(env, args, p.raw(BIF_RAW), false)
}

fn vfs_read_link(reg: &CoreFileRegistry, path: &Path) -> Result<Vec<u8>, PosixError> {
    let state = reg.vfs_state();
    match &state.policy {
        CoreVfsPolicy::HostUnrestricted => fs_ops::read_link(path),
        CoreVfsPolicy::DenyAll { audit } | CoreVfsPolicy::ReadOnlyBundle { audit } => {
            if let Some(cb) = audit {
                cb("read_link", path);
            }
            Err(PosixError::Eacces)
        }
        CoreVfsPolicy::BoundedMemFs { .. } => Err(PosixError::Einval),
        CoreVfsPolicy::PreopenDir { .. } => {
            state.run_preopen("read_link", path, false, |root| root.read_link(path))
        }
    }
}

fn vfs_make_dir(reg: &CoreFileRegistry, path: &Path) -> Result<(), PosixError> {
    let state = reg.vfs_state();
    match &state.policy {
        CoreVfsPolicy::HostUnrestricted => fs_ops::make_dir(path),
        CoreVfsPolicy::DenyAll { audit } | CoreVfsPolicy::ReadOnlyBundle { audit } => {
            if let Some(cb) = audit {
                cb("make_dir", path);
            }
            Err(PosixError::Eacces)
        }
        CoreVfsPolicy::BoundedMemFs { fs, audit, .. } => fs.make_dir(path).inspect_err(|e| {
            if *e == PosixError::Eacces
                && let Some(cb) = audit
            {
                cb("make_dir", path);
            }
        }),
        CoreVfsPolicy::PreopenDir { .. } => {
            state.run_preopen("make_dir", path, true, |root| root.make_dir(path))
        }
    }
}

fn vfs_del_dir(reg: &CoreFileRegistry, path: &Path) -> Result<(), PosixError> {
    let state = reg.vfs_state();
    match &state.policy {
        CoreVfsPolicy::HostUnrestricted => fs_ops::del_dir(path),
        CoreVfsPolicy::DenyAll { audit } | CoreVfsPolicy::ReadOnlyBundle { audit } => {
            if let Some(cb) = audit {
                cb("del_dir", path);
            }
            Err(PosixError::Eacces)
        }
        CoreVfsPolicy::BoundedMemFs { fs, audit, .. } => fs.del_dir(path).inspect_err(|e| {
            if *e == PosixError::Eacces
                && let Some(cb) = audit
            {
                cb("del_dir", path);
            }
        }),
        CoreVfsPolicy::PreopenDir { .. } => {
            state.run_preopen("del_dir", path, true, |root| root.del_dir(path))
        }
    }
}

fn vfs_delete(reg: &CoreFileRegistry, path: &Path) -> Result<(), PosixError> {
    let state = reg.vfs_state();
    match &state.policy {
        CoreVfsPolicy::HostUnrestricted => fs_ops::delete(path),
        CoreVfsPolicy::DenyAll { audit } | CoreVfsPolicy::ReadOnlyBundle { audit } => {
            if let Some(cb) = audit {
                cb("delete", path);
            }
            Err(PosixError::Eacces)
        }
        CoreVfsPolicy::BoundedMemFs { fs, audit, .. } => fs.delete(path).inspect_err(|e| {
            if *e == PosixError::Eacces
                && let Some(cb) = audit
            {
                cb("delete", path);
            }
        }),
        CoreVfsPolicy::PreopenDir { .. } => {
            state.run_preopen("delete", path, true, |root| root.delete(path))
        }
    }
}

/// `prim_file:read_link_nif/1` -> `{ok, NativeTargetBinary} | {error, Posix}`
pub fn cbif_prim_file_read_link_nif_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [path_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let path = match decode_native_binary_path(env, path_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(refused) => return refused,
    };
    let reg = file_registry_from_env(env);
    match vfs_read_link(&reg, &path) {
        Ok(bytes) => {
            let bin = alloc_binary_raw(&mut env.ctx.heap, &bytes);
            alloc_ok_tuple(env.ctx, bin)
        }
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:read_link/1` and `prim_file:read_link_all/1`
pub fn cbif_prim_file_read_link_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    allow_raw: bool,
) -> BifRet<'call> {
    let [path_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let path = match decode_path_arg(env.ctx, env.meta.atoms, path_v.raw(BIF_RAW)) {
        Ok(DecodedPath::Path(p)) => p,
        Ok(DecodedPath::BadPath) => return alloc_error_atom(env.ctx, env.meta.atoms, "badarg"),
        Err(e) => return BifRet::err(e),
    };
    let reg = file_registry_from_env(env);
    match vfs_read_link(&reg, &path) {
        Ok(bytes) => {
            let enc = crate::fs::encoding::resolve_native_name_encoding();
            let val = if enc == crate::fs::NativeNameEncoding::Utf8 {
                match core::str::from_utf8(&bytes) {
                    Ok(s) => match alloc_utf8_charlist(env.ctx, s) {
                        Ok(w) => w,
                        Err(e) => return BifRet::err(e),
                    },
                    Err(_) if allow_raw => alloc_binary_raw(&mut env.ctx.heap, &bytes),
                    Err(_) => return alloc_error_atom(env.ctx, env.meta.atoms, "einval"),
                }
            } else {
                match alloc_charlist(env.ctx, &bytes) {
                    Ok(w) => w,
                    Err(e) => return BifRet::err(e),
                }
            };
            alloc_ok_tuple(env.ctx, val)
        }
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:read_link/1`
pub fn cbif_prim_file_read_link_public_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_prim_file_read_link_1(env, args, false)
}

/// `prim_file:read_link_all/1`
pub fn cbif_prim_file_read_link_all_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_prim_file_read_link_1(env, args, true)
}

/// `prim_file:make_dir_nif/1` and `prim_file:make_dir/1`
pub fn cbif_prim_file_make_dir_common<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    native_binary_only: bool,
) -> BifRet<'call> {
    let [path_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let path = if native_binary_only {
        match decode_native_binary_path(env, path_v.raw(BIF_RAW)) {
            Ok(p) => p,
            Err(refused) => return refused,
        }
    } else {
        match decode_path_arg(env.ctx, env.meta.atoms, path_v.raw(BIF_RAW)) {
            Ok(DecodedPath::Path(p)) => p,
            Ok(DecodedPath::BadPath) => {
                return alloc_error_atom(env.ctx, env.meta.atoms, "badarg");
            }
            Err(e) => return BifRet::err(e),
        }
    };
    let reg = file_registry_from_env(env);
    match vfs_make_dir(&reg, &path) {
        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:make_dir_nif/1`
pub fn cbif_prim_file_make_dir_nif_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_prim_file_make_dir_common(env, args, true)
}

/// `prim_file:make_dir/1`
pub fn cbif_prim_file_make_dir_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_prim_file_make_dir_common(env, args, false)
}

/// `prim_file:del_dir_nif/1` and `prim_file:del_dir/1`
pub fn cbif_prim_file_del_dir_common<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    native_binary_only: bool,
) -> BifRet<'call> {
    let [path_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let path = if native_binary_only {
        match decode_native_binary_path(env, path_v.raw(BIF_RAW)) {
            Ok(p) => p,
            Err(refused) => return refused,
        }
    } else {
        match decode_path_arg(env.ctx, env.meta.atoms, path_v.raw(BIF_RAW)) {
            Ok(DecodedPath::Path(p)) => p,
            Ok(DecodedPath::BadPath) => {
                return alloc_error_atom(env.ctx, env.meta.atoms, "badarg");
            }
            Err(e) => return BifRet::err(e),
        }
    };
    let reg = file_registry_from_env(env);
    match vfs_del_dir(&reg, &path) {
        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:del_dir_nif/1`
pub fn cbif_prim_file_del_dir_nif_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_prim_file_del_dir_common(env, args, true)
}

/// `prim_file:del_dir/1`
pub fn cbif_prim_file_del_dir_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_prim_file_del_dir_common(env, args, false)
}

/// `prim_file:del_file_nif/1` and `prim_file:delete/1`
pub fn cbif_prim_file_del_file_common<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    native_binary_only: bool,
) -> BifRet<'call> {
    let [path_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let path = if native_binary_only {
        match decode_native_binary_path(env, path_v.raw(BIF_RAW)) {
            Ok(p) => p,
            Err(refused) => return refused,
        }
    } else {
        match decode_path_arg(env.ctx, env.meta.atoms, path_v.raw(BIF_RAW)) {
            Ok(DecodedPath::Path(p)) => p,
            Ok(DecodedPath::BadPath) => {
                return alloc_error_atom(env.ctx, env.meta.atoms, "badarg");
            }
            Err(e) => return BifRet::err(e),
        }
    };
    let reg = file_registry_from_env(env);
    match vfs_delete(&reg, &path) {
        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:del_file_nif/1`
pub fn cbif_prim_file_del_file_nif_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_prim_file_del_file_common(env, args, true)
}

/// `prim_file:delete/1`
pub fn cbif_prim_file_delete_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_prim_file_del_file_common(env, args, false)
}

enum PairOp {
    Rename,
    HardLink,
    SoftLink,
}

/// Renames or links `a` to `b` under `reg`'s policy. A denied rename is
/// audited against the operand that was refused.
fn vfs_pair_op(reg: &CoreFileRegistry, op: PairOp, a: &Path, b: &Path) -> Result<(), PosixError> {
    let state = reg.vfs_state();
    match &state.policy {
        CoreVfsPolicy::HostUnrestricted => match op {
            PairOp::Rename => fs_ops::rename(a, b),
            PairOp::HardLink => fs_ops::make_link(a, b),
            PairOp::SoftLink => fs_ops::make_symlink(a, b),
        },
        CoreVfsPolicy::DenyAll { audit } | CoreVfsPolicy::ReadOnlyBundle { audit } => {
            if let Some(cb) = audit {
                cb("pair_op", b);
            }
            Err(PosixError::Eacces)
        }
        CoreVfsPolicy::BoundedMemFs { fs, audit, .. } => match op {
            // Audited after the namespace lock is released.
            PairOp::Rename => fs.rename_attributed(a, b).map_err(|(err, path)| {
                if err == PosixError::Eacces
                    && let Some(cb) = audit
                {
                    cb("rename", path);
                }
                err
            }),
            PairOp::HardLink | PairOp::SoftLink => {
                if let Some(cb) = audit {
                    cb("link", b);
                }
                Err(PosixError::Eacces)
            }
        },
        CoreVfsPolicy::PreopenDir { audit, .. } => {
            if !matches!(op, PairOp::Rename) {
                if let Some(cb) = audit {
                    cb("pair_op", b);
                }
                Err(PosixError::Eacces)
            } else {
                state.run_preopen_attributed("rename", b, true, |root| root.rename(a, b))
            }
        }
    }
}

fn cbif_path_pair_common<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    native_binary_only: bool,
    op: PairOp,
) -> BifRet<'call> {
    let [a_v, b_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (a, b) = if native_binary_only {
        let a = match decode_native_binary_path(env, a_v.raw(BIF_RAW)) {
            Ok(p) => p,
            Err(refused) => return refused,
        };
        let b = match decode_native_binary_path(env, b_v.raw(BIF_RAW)) {
            Ok(p) => p,
            Err(refused) => return refused,
        };
        (a, b)
    } else {
        let a = match decode_path_arg(env.ctx, env.meta.atoms, a_v.raw(BIF_RAW)) {
            Ok(DecodedPath::Path(p)) => p,
            Ok(DecodedPath::BadPath) => {
                return alloc_error_atom(env.ctx, env.meta.atoms, "badarg");
            }
            Err(e) => return BifRet::err(e),
        };
        let b = match decode_path_arg(env.ctx, env.meta.atoms, b_v.raw(BIF_RAW)) {
            Ok(DecodedPath::Path(p)) => p,
            Ok(DecodedPath::BadPath) => {
                return alloc_error_atom(env.ctx, env.meta.atoms, "badarg");
            }
            Err(e) => return BifRet::err(e),
        };
        (a, b)
    };
    let res = vfs_pair_op(&file_registry_from_env(env), op, &a, &b);
    match res {
        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:rename_nif/2`
pub fn cbif_prim_file_rename_nif_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_path_pair_common(env, args, true, PairOp::Rename)
}

/// `prim_file:rename/2`
pub fn cbif_prim_file_rename_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_path_pair_common(env, args, false, PairOp::Rename)
}

/// `prim_file:make_hard_link_nif/2`
pub fn cbif_prim_file_make_hard_link_nif_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_path_pair_common(env, args, true, PairOp::HardLink)
}

/// `prim_file:make_link/2`
pub fn cbif_prim_file_make_link_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_path_pair_common(env, args, false, PairOp::HardLink)
}

/// `prim_file:make_soft_link_nif/2`
pub fn cbif_prim_file_make_soft_link_nif_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_path_pair_common(env, args, true, PairOp::SoftLink)
}

/// `prim_file:make_symlink/2`
pub fn cbif_prim_file_make_symlink_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_path_pair_common(env, args, false, PairOp::SoftLink)
}

/// `prim_file:altname_nif/1` -> `{error, enotsup}` on Unix
pub fn cbif_prim_file_altname_nif_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [path_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    if let Err(refused) = decode_native_binary_path(env, path_v.raw(BIF_RAW)) {
        return refused;
    }
    alloc_error_atom(env.ctx, env.meta.atoms, "enotsup")
}

/// `prim_file:altname/1` -> `{error, enotsup}` on Unix
pub fn cbif_prim_file_altname_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [path_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    match decode_path_arg(env.ctx, env.meta.atoms, path_v.raw(BIF_RAW)) {
        Ok(DecodedPath::Path(_)) => alloc_error_atom(env.ctx, env.meta.atoms, "enotsup"),
        Ok(DecodedPath::BadPath) => alloc_error_atom(env.ctx, env.meta.atoms, "badarg"),
        Err(e) => BifRet::err(e),
    }
}

/// `prim_file:get_cwd_nif/0` -> `{ok, NativeCwdBinary}`
pub fn cbif_prim_file_get_cwd_nif_0<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let reg = file_registry_from_env(env);
    let dir_res: Result<PathBuf, PosixError> = match reg.vfs_policy() {
        CoreVfsPolicy::HostUnrestricted => fs_ops::cwd_raw().map_err(|e| io_error_to_posix(&e)),
        CoreVfsPolicy::DenyAll { audit } => {
            if let Some(cb) = audit {
                cb("get_cwd", Path::new("."));
            }
            Err(PosixError::Eacces)
        }
        CoreVfsPolicy::ReadOnlyBundle { .. } | CoreVfsPolicy::PreopenDir { .. } => {
            Ok(PathBuf::from("/"))
        }
        CoreVfsPolicy::BoundedMemFs { fs, .. } => Ok(fs.cwd()),
    };
    match dir_res {
        Ok(dir) => {
            #[cfg(unix)]
            let bytes = dir.as_os_str().as_bytes().to_vec();
            #[cfg(not(unix))]
            let bytes = dir.to_string_lossy().into_owned().into_bytes();
            let bin = alloc_binary_raw(&mut env.ctx.heap, &bytes);
            alloc_ok_tuple(env.ctx, bin)
        }
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:get_cwd/0`
pub fn cbif_prim_file_get_cwd_0<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let reg = file_registry_from_env(env);
    let dir_res: Result<PathBuf, PosixError> = match reg.vfs_policy() {
        CoreVfsPolicy::HostUnrestricted => fs_ops::cwd_raw().map_err(|e| io_error_to_posix(&e)),
        CoreVfsPolicy::DenyAll { audit } => {
            if let Some(cb) = audit {
                cb("get_cwd", Path::new("."));
            }
            Err(PosixError::Eacces)
        }
        CoreVfsPolicy::ReadOnlyBundle { .. } | CoreVfsPolicy::PreopenDir { .. } => {
            Ok(PathBuf::from("/"))
        }
        CoreVfsPolicy::BoundedMemFs { fs, .. } => Ok(fs.cwd()),
    };
    match dir_res {
        Ok(dir) => {
            // `prim_file:get_cwd/0` decodes `get_cwd_nif/0`'s bytes with
            // `internal_native2name/1`, so an undecodable directory yields
            // `{ok, {error, Mode}}` just as it does on OTP.
            #[cfg(unix)]
            let bytes = dir.into_os_string().into_vec();
            #[cfg(not(unix))]
            let bytes = dir.to_string_lossy().into_owned().into_bytes();
            match native_name_term(env.ctx, env.meta.atoms, &bytes) {
                Ok(name) => alloc_ok_tuple(env.ctx, name),
                Err(e) => BifRet::err(e),
            }
        }
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:get_device_cwd_nif/1` -> `{error, enotsup}` on Unix
pub fn cbif_prim_file_get_device_cwd_nif_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [drive_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // `enif_get_int` admits a C `int`; a wider integer is badarg before the
    // platform owner answers.
    if read_int_i64(&env.ctx.heap, drive_v.raw(BIF_RAW)).is_none_or(|d| i32::try_from(d).is_err()) {
        return BifRet::err(BifErr::BadArg);
    }
    alloc_error_atom(env.ctx, env.meta.atoms, "enotsup")
}

fn vfs_set_cwd(reg: &CoreFileRegistry, path: &Path) -> Result<(), PosixError> {
    match reg.vfs_policy() {
        CoreVfsPolicy::HostUnrestricted => {
            std::env::set_current_dir(path).map_err(|e| io_error_to_posix(&e))
        }
        CoreVfsPolicy::BoundedMemFs { fs, audit, .. } => fs.set_cwd(path).inspect_err(|e| {
            if *e == PosixError::Eacces
                && let Some(cb) = &audit
            {
                cb("set_cwd", path);
            }
        }),
        CoreVfsPolicy::DenyAll { audit }
        | CoreVfsPolicy::ReadOnlyBundle { audit }
        | CoreVfsPolicy::PreopenDir { audit, .. } => {
            if let Some(cb) = audit {
                cb("set_cwd", path);
            }
            Err(PosixError::Eacces)
        }
    }
}

/// `prim_file:set_cwd_nif/1`
pub fn cbif_prim_file_set_cwd_nif_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [path_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let path = match decode_native_binary_path(env, path_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(refused) => return refused,
    };
    let reg = file_registry_from_env(env);
    match vfs_set_cwd(&reg, &path) {
        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:set_cwd/1`
pub fn cbif_prim_file_set_cwd_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [path_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // `is_path_translatable/1`: a list is always translatable, a binary only when it
    // is valid UTF-8 under a UTF-8 name encoding. A name binary is admitted at the path
    // limit before any of it is read, then read once for both the check and the path.
    let capped = {
        let read = env.ctx.heap.as_turn_read();
        read_binary_any_offset_capped(&read, read.brand(path_v.raw(BIF_RAW)), MAX_FILE_PATH_BYTES)
            .map(|view| view.map(BinView::into_vec))
    };
    let path = match capped {
        Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
        Ok(Some(bytes)) => {
            if crate::fs::encoding::resolve_native_name_encoding()
                == crate::fs::NativeNameEncoding::Utf8
                && core::str::from_utf8(&bytes).is_err()
            {
                return alloc_error_atom(env.ctx, env.meta.atoms, "no_translation");
            }
            match bytes_to_pathbuf(bytes) {
                Some(p) => p,
                None => return alloc_error_atom(env.ctx, env.meta.atoms, "badarg"),
            }
        }
        Ok(None) => match decode_path_arg(env.ctx, env.meta.atoms, path_v.raw(BIF_RAW)) {
            Ok(DecodedPath::Path(p)) => p,
            Ok(DecodedPath::BadPath) => return alloc_error_atom(env.ctx, env.meta.atoms, "badarg"),
            Err(e) => return BifRet::err(e),
        },
    };
    let reg = file_registry_from_env(env);
    match vfs_set_cwd(&reg, &path) {
        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// Reads a whole file the way [`read_file_without_host`] routes it: on Linux,
/// tries the non-blocking regular-file fast path (`openat2(RESOLVE_CACHED)` +
/// `statx` + `preadv2(RWF_NOWAIT)`) inline first and hands any uncached tail or
/// non-regular path (FIFO/device) to the dirty I/O pool.
fn read_file_reply<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    path: PathBuf,
) -> BifRet<'call> {
    let reg = file_registry_from_env(env);
    match read_file_without_host(&reg, &path) {
        Some(result) => reply_read_file(env, args, result),
        None => match fs_ops::try_read_file_nonblocking(&path, MAX_FILE_IO_BYTES) {
            #[cfg(target_os = "linux")]
            fs_ops::NonBlockingReadFile::Done(result) => reply_read_file_tracked(env, args, result),
            #[cfg(target_os = "linux")]
            fs_ops::NonBlockingReadFile::Continue { file, partial } => run_dirty_job(
                env,
                args,
                TypedDirtySchedule::Io,
                move || fs_ops::finish_read_file_handle_tracked(file, partial, MAX_FILE_IO_BYTES),
                reply_read_file_tracked,
            ),
            fs_ops::NonBlockingReadFile::Punt => run_dirty_job(
                env,
                args,
                TypedDirtySchedule::Io,
                move || fs_ops::read_file_bounded_tracked(&path, MAX_FILE_IO_BYTES),
                reply_read_file_tracked,
            ),
        },
    }
}

/// `{ok, Data}` or `{error, Reason}` for a whole-file read from a `Vec<u8>`.
fn reply_read_file<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    result: Result<Vec<u8>, PosixError>,
) -> BifRet<'call> {
    match result {
        Ok(bytes) => {
            let bin = alloc_binary_raw(&mut env.ctx.heap, &bytes);
            alloc_ok_tuple(env.ctx, bin)
        }
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `{ok, Data}` or `{error, Reason}` adopting a `TrackedBinVec` directly into a
/// `RefcBin` when `len > 64` (avoiding a second full `memcpy`).
fn reply_read_file_tracked<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    result: Result<TrackedBinVec, PosixError>,
) -> BifRet<'call> {
    match result {
        Ok(bytes) => {
            let bin = if bytes.len() <= ON_HEAP_BIN_LIMIT {
                alloc_binary_raw(&mut env.ctx.heap, &bytes)
            } else {
                alloc_shared_refc_bin_raw(&mut env.ctx.heap, Arc::new(TrackedBinBox::from(bytes)))
            };
            alloc_ok_tuple(env.ctx, bin)
        }
        Err(posix) => alloc_posix_error(env.ctx, env.meta.atoms, posix),
    }
}

/// `prim_file:read_file_nif/1`
pub fn cbif_prim_file_read_file_nif_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [path_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let path = match decode_native_binary_path(env, path_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(refused) => return refused,
    };
    read_file_reply(env, args, path)
}

/// `prim_file:read_file/1`
pub fn cbif_prim_file_read_file_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [path_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let path = match decode_path_arg(env.ctx, env.meta.atoms, path_v.raw(BIF_RAW)) {
        Ok(DecodedPath::Path(p)) => p,
        Ok(DecodedPath::BadPath) => return alloc_error_atom(env.ctx, env.meta.atoms, "badarg"),
        Err(e) => return BifRet::err(e),
    };
    read_file_reply(env, args, path)
}

/// `prim_file:internal_name2native/1`
pub fn cbif_prim_file_internal_name2native_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [name_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    if name_v.raw(BIF_RAW).0 == NIL_RAW {
        return alloc_binary_term(env.ctx, &[0]);
    }
    if is_immediate_word(name_v.raw(BIF_RAW)) {
        return BifRet::err(BifErr::BadArg);
    }
    let enc = crate::fs::encoding::resolve_native_name_encoding();
    let (cps, raw_bin) = match decode_codepoint_list(env.ctx, name_v.raw(BIF_RAW)) {
        Ok(v) => v,
        Err(e) => return BifRet::err(e),
    };
    if let Some(mut bin) = raw_bin {
        if bin.contains(&0) {
            return BifRet::err(BifErr::BadArg);
        }
        bin.push(0);
        return alloc_binary_term(env.ctx, &bin);
    }
    let mut bytes = match codepoints_to_native_bytes(&cps, enc) {
        Ok(bytes) => bytes,
        Err(e) => return BifRet::err(e),
    };
    bytes.push(0);
    alloc_binary_term(env.ctx, &bytes)
}

/// `prim_file:internal_native2name/1`
pub fn cbif_prim_file_internal_native2name_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [bin_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(bytes) = read_bin_bytes(&env.ctx.heap, bin_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    match native_name_term(env.ctx, env.meta.atoms, &bytes) {
        Ok(w) => BifRet::ok(env.ctx.brand_raw(w)),
        Err(e) => BifRet::err(e),
    }
}

/// `prim_file:internal_normalize_utf8/1`: composes a decomposed UTF-8 name
/// with OTP's filename composition table, raising `badarg` for anything but a
/// UTF-8 binary.
pub fn cbif_prim_file_internal_normalize_utf8_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [arg] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(bytes) = read_bin_bytes(&env.ctx.heap, arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(s) = core::str::from_utf8(&bytes) else {
        return BifRet::err(BifErr::BadArg);
    };
    let chars: Vec<u32> = s.chars().map(u32::from).collect();
    match alloc_codepoint_list(env.ctx, &crate::fs::utf8_compose::compose(&chars)) {
        Ok(w) => BifRet::ok(env.ctx.brand_raw(w)),
        Err(e) => BifRet::err(e),
    }
}

/// Whether the `len`-byte binary `w` is UTF-8, read in blocks so that a long bit-shifted
/// binary is never realigned whole.
fn is_utf8_binary(heap: &HeapMut<'_>, w: RawWord, len: usize) -> bool {
    const BLOCK: usize = 4096;
    let mut from = 0;
    while from < len {
        let step = (len - from).min(BLOCK);
        let Some(view) = read_binary_range_any_offset_in_heap(heap, w, from, step) else {
            return false;
        };
        from += match core::str::from_utf8(view.as_slice()) {
            Ok(_) => step,
            // A character cut off by the block's end starts the next block.
            Err(e) if e.error_len().is_none() && from + step < len => e.valid_up_to(),
            Err(_) => return false,
        };
    }
    true
}

/// `prim_file:is_translatable/1`
pub fn cbif_prim_file_is_translatable_1<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [arg] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // `prim_file_is_translatable_1`: a binary only, valid UTF-8 unless names are latin1.
    let heap = &env.ctx.heap;
    let Some(len) = read_whole_byte_len_in_heap(heap, arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let translatable = match crate::fs::encoding::resolve_native_name_encoding() {
        crate::fs::NativeNameEncoding::Utf8 => is_utf8_binary(heap, arg.raw(BIF_RAW), len),
        crate::fs::NativeNameEncoding::Latin1 => true,
    };
    let atom = if translatable { ATOM_TRUE } else { ATOM_FALSE };
    BifRet::ok(env.ctx.brand_raw(RawWord::atom(atom)))
}

/// `file:native_name_encoding/0`
pub fn cbif_file_native_name_encoding_0<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let name = match crate::fs::encoding::resolve_native_name_encoding() {
        crate::fs::NativeNameEncoding::Utf8 => "utf8",
        crate::fs::NativeNameEncoding::Latin1 => "latin1",
    };
    BifRet::ok(
        env.ctx
            .brand_raw(RawWord::atom(env.meta.atoms.intern(name))),
    )
}

// ---------------------------------------------------------------------------
// Single-Source CoreBifEntry table, CoreFileBifRegistry & CoreBifRegistration
// ---------------------------------------------------------------------------

macro_rules! declare_core_file_bifs {
    ($(($mod:expr, $name:expr, $arity:expr, $cost:expr, $pub:expr, $func:ident)),* $(,)?) => {
        /// Static zero-`dyn` table of `prim_file`, `erl_prim_loader`, and `file` BIF entrypoints.
        pub static CORE_FILE_BIF_TABLE: &[CoreBifEntry] = &[
            $(
                CoreBifEntry {
                    module: $mod,
                    name: $name,
                    arity: $arity,
                    func: $func,
                },
            )*
        ];

        $(
            inventory::submit! {
                CoreBifRegistration {
                    module: $mod,
                    function: $name,
                    arity: $arity,
                    base_cost: $cost,
                    capability: None,
                    is_public: $pub,
                    wants_process: true,
                    func: $func,
                    reentrant: None,
                    native_impl: env!("CARGO_PKG_NAME"),
                    origin: module_path!(),
                }
            }
        )*
    };
}

// Only write operations that may make partial disk progress before hitting
// `EAGAIN` remain excluded from the JIT fast-BIF probe; read, open, close, and
// metadata NIFs run directly on the JIT fast path and decline via
// `env.can_park()` only when they actually need to park on a dirty job.
macro_rules! parks_caller {
    ($(($name:expr, $arity:expr)),* $(,)?) => {
        $(
            inventory::submit! {
                dreamvm_core_bif::CoreBifParksCaller {
                    module: "prim_file",
                    function: $name,
                    arity: $arity,
                }
            }
        )*
    };
}

parks_caller!(("write_nif", 2), ("pwrite_nif", 3));

declare_core_file_bifs!(
    // Private OTP 29 prim_file NIFs
    (
        "prim_file",
        "open_nif",
        2,
        5,
        false,
        cbif_prim_file_open_nif_2
    ),
    (
        "prim_file",
        "close_nif",
        1,
        2,
        false,
        cbif_prim_file_close_1
    ),
    (
        "prim_file",
        "delayed_close_nif",
        1,
        2,
        false,
        cbif_prim_file_delayed_close_nif_1
    ),
    ("prim_file", "read_nif", 2, 5, false, cbif_prim_file_read_2),
    (
        "prim_file",
        "write_nif",
        2,
        5,
        false,
        cbif_prim_file_write_2
    ),
    (
        "prim_file",
        "pread_nif",
        3,
        5,
        false,
        cbif_prim_file_pread_3
    ),
    (
        "prim_file",
        "pwrite_nif",
        3,
        5,
        false,
        cbif_prim_file_pwrite_3
    ),
    (
        "prim_file",
        "seek_nif",
        3,
        2,
        false,
        cbif_prim_file_seek_nif_3
    ),
    (
        "prim_file",
        "sync_nif",
        2,
        5,
        false,
        cbif_prim_file_sync_nif_2
    ),
    (
        "prim_file",
        "truncate_nif",
        1,
        3,
        false,
        cbif_prim_file_truncate_1
    ),
    (
        "prim_file",
        "allocate_nif",
        3,
        5,
        false,
        cbif_prim_file_allocate_3
    ),
    (
        "prim_file",
        "advise_nif",
        4,
        2,
        false,
        cbif_prim_file_advise_4
    ),
    (
        "prim_file",
        "read_info_nif",
        2,
        4,
        false,
        cbif_prim_file_read_info_nif_2
    ),
    (
        "prim_file",
        "read_handle_info_nif",
        1,
        3,
        false,
        cbif_prim_file_read_handle_info_nif_1
    ),
    (
        "prim_file",
        "set_permissions_nif",
        2,
        3,
        false,
        cbif_prim_file_set_permissions_nif_2
    ),
    (
        "prim_file",
        "set_owner_nif",
        3,
        3,
        false,
        cbif_prim_file_set_owner_nif_3
    ),
    (
        "prim_file",
        "set_time_nif",
        4,
        3,
        false,
        cbif_prim_file_set_time_nif_4
    ),
    (
        "prim_file",
        "read_link_nif",
        1,
        3,
        false,
        cbif_prim_file_read_link_nif_1
    ),
    (
        "prim_file",
        "list_dir_nif",
        1,
        5,
        false,
        cbif_prim_file_list_dir_nif_1
    ),
    (
        "prim_file",
        "make_dir_nif",
        1,
        3,
        false,
        cbif_prim_file_make_dir_nif_1
    ),
    (
        "prim_file",
        "del_dir_nif",
        1,
        3,
        false,
        cbif_prim_file_del_dir_nif_1
    ),
    (
        "prim_file",
        "del_file_nif",
        1,
        3,
        false,
        cbif_prim_file_del_file_nif_1
    ),
    (
        "prim_file",
        "rename_nif",
        2,
        3,
        false,
        cbif_prim_file_rename_nif_2
    ),
    (
        "prim_file",
        "make_hard_link_nif",
        2,
        3,
        false,
        cbif_prim_file_make_hard_link_nif_2
    ),
    (
        "prim_file",
        "make_soft_link_nif",
        2,
        3,
        false,
        cbif_prim_file_make_soft_link_nif_2
    ),
    (
        "prim_file",
        "altname_nif",
        1,
        2,
        false,
        cbif_prim_file_altname_nif_1
    ),
    (
        "prim_file",
        "get_cwd_nif",
        0,
        2,
        false,
        cbif_prim_file_get_cwd_nif_0
    ),
    (
        "prim_file",
        "get_device_cwd_nif",
        1,
        2,
        false,
        cbif_prim_file_get_device_cwd_nif_1
    ),
    (
        "prim_file",
        "set_cwd_nif",
        1,
        2,
        false,
        cbif_prim_file_set_cwd_nif_1
    ),
    (
        "prim_file",
        "get_handle_nif",
        1,
        2,
        false,
        cbif_prim_file_get_handle_1
    ),
    (
        "prim_file",
        "file_desc_to_ref_nif",
        1,
        2,
        false,
        cbif_prim_file_file_desc_to_ref_nif_1
    ),
    (
        "prim_file",
        "read_file_nif",
        1,
        5,
        false,
        cbif_prim_file_read_file_nif_1
    ),
    (
        "prim_file",
        "ipread_s32bu_p32bu_nif",
        3,
        5,
        false,
        cbif_prim_file_ipread_s32bu_p32bu_nif_3
    ),
    (
        "prim_file",
        "internal_name2native",
        1,
        1,
        true,
        cbif_prim_file_internal_name2native_1
    ),
    (
        "prim_file",
        "internal_native2name",
        1,
        1,
        true,
        cbif_prim_file_internal_native2name_1
    ),
    (
        "prim_file",
        "internal_normalize_utf8",
        1,
        1,
        true,
        cbif_prim_file_internal_normalize_utf8_1
    ),
    (
        "prim_file",
        "is_translatable",
        1,
        1,
        true,
        cbif_prim_file_is_translatable_1
    ),
    // Public prim_file functions that run natively in place of their Erlang bodies
    (
        "prim_file",
        "list_dir",
        1,
        5,
        true,
        cbif_prim_file_list_dir_1
    ),
    (
        "prim_file",
        "list_dir_all",
        1,
        5,
        true,
        cbif_prim_file_list_dir_all_1
    ),
    ("prim_file", "get_cwd", 0, 2, true, cbif_prim_file_get_cwd_0),
    ("prim_file", "set_cwd", 1, 2, true, cbif_prim_file_set_cwd_1),
    ("prim_file", "delete", 1, 3, true, cbif_prim_file_delete_1),
    (
        "prim_file",
        "make_dir",
        1,
        3,
        true,
        cbif_prim_file_make_dir_1
    ),
    ("prim_file", "del_dir", 1, 3, true, cbif_prim_file_del_dir_1),
    ("prim_file", "altname", 1, 2, true, cbif_prim_file_altname_1),
    (
        "prim_file",
        "read_link",
        1,
        3,
        true,
        cbif_prim_file_read_link_public_1
    ),
    (
        "prim_file",
        "read_link_all",
        1,
        3,
        true,
        cbif_prim_file_read_link_all_1
    ),
    (
        "prim_file",
        "read_file",
        1,
        5,
        true,
        cbif_prim_file_read_file_1
    ),
    (
        "prim_file",
        "read_file_info",
        1,
        4,
        true,
        cbif_prim_file_read_file_info_1
    ),
    (
        "prim_file",
        "read_file_info",
        2,
        4,
        true,
        cbif_prim_file_read_file_info_2
    ),
    (
        "prim_file",
        "read_link_info",
        1,
        4,
        true,
        cbif_prim_file_read_link_info_1
    ),
    (
        "prim_file",
        "read_link_info",
        2,
        4,
        true,
        cbif_prim_file_read_link_info_2
    ),
    ("prim_file", "rename", 2, 3, true, cbif_prim_file_rename_2),
    (
        "prim_file",
        "make_link",
        2,
        3,
        true,
        cbif_prim_file_make_link_2
    ),
    (
        "prim_file",
        "make_symlink",
        2,
        3,
        true,
        cbif_prim_file_make_symlink_2
    ),
    // file
    (
        "file",
        "native_name_encoding",
        0,
        1,
        true,
        cbif_file_native_name_encoding_0
    ),
);

/// Retains this crate's `CoreBifRegistration` inventory slice across static linking.
#[doc(hidden)]
#[must_use]
pub const fn core_bif_link_anchor() -> usize {
    CORE_FILE_BIF_TABLE.len()
}

/// Static zero-`dyn` lookup & dispatch facade over [`CORE_FILE_BIF_TABLE`].
pub struct CoreFileBifRegistry;

impl CoreFileBifRegistry {
    /// Resolves `(module, name, arity)` into a slot index inside [`CORE_FILE_BIF_TABLE`].
    #[must_use]
    pub fn resolve_by_names(module: &str, name: &str, arity: u8) -> Option<usize> {
        CORE_FILE_BIF_TABLE
            .iter()
            .position(|e| e.arity == arity && e.module == module && e.name == name)
    }

    /// Resolves atom indices into a slot index inside [`CORE_FILE_BIF_TABLE`].
    #[must_use]
    pub fn resolve_atoms(
        atoms: &AtomTable,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> Option<usize> {
        atoms.with_read_slice(|slice| {
            let m = slice.get(mod_atom as usize)?.as_str();
            let f = slice.get(fun_atom as usize)?.as_str();
            Self::resolve_by_names(m, f, arity)
        })
    }

    /// Dispatches a previously resolved [`CORE_FILE_BIF_TABLE`] slot returning [`BifRet<'call>`] in `%rax`.
    #[inline(always)]
    pub fn call<'ctx, 'call, 'vm>(
        slot: usize,
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        let Some(entry) = CORE_FILE_BIF_TABLE.get(slot) else {
            return BifRet::err(BifErr::BadArg);
        };
        (entry.func)(env, args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt;
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::HDR_REFC_BIN;
    use std::cell::Cell;

    thread_local! {
        /// Makes the next `close_host` on this thread report this error.
        pub(super) static INJECTED_CLOSE_ERROR: Cell<Option<PosixError>> =
            const { Cell::new(None) };
    }

    /// `close_nif` closes through one transition: a close that finds the handle
    /// still registered but its backing already taken by a racing close has
    /// nothing to close and answers `{error, einval}`, as `close_nif` does for a
    /// file that is already closed.
    #[cfg(unix)]
    #[test]
    fn a_close_that_lost_the_race_for_the_backing_answers_einval() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("raced.bin");
        std::fs::write(&path, b"x").unwrap();
        let reg = Arc::new(CoreFileRegistry::new());
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(1024, 128);

        with_core_file_registry(Arc::clone(&reg), || {
            owner
                .with_bif_ctx(|ctx| {
                    let native = [path.as_os_str().as_bytes(), &[0]].concat();
                    let name = alloc_binary_raw(&mut ctx.heap, &native);
                    let read = RawWord::atom(atoms.intern("read"));
                    let modes = alloc_list_words(ctx, &[read]);
                    let args = [ctx.brand_raw(name), ctx.brand_raw(modes)];
                    let mut env = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                    let opened = cbif_prim_file_open_nif_2(&mut env, &args);
                    let opened = opened.into_result().unwrap().raw(BIF_RAW);
                    let handle = read_tuple(&env.ctx.heap, opened).unwrap()[1];
                    let id = read_cold_handle_in_heap(&env.ctx.heap, handle).unwrap();
                    // The racing close has taken the backing but not yet retired the handle.
                    drop(reg.get_file(id).expect("registered").take_backing());

                    let args = [env.ctx.brand_raw(handle)];
                    let reply = cbif_prim_file_close_1(&mut env, &args);
                    let reply = reply.into_result().unwrap().raw(BIF_RAW);
                    let reply = read_tuple(&env.ctx.heap, reply).unwrap();
                    assert_eq!(reply[0], RawWord::atom(atoms.intern("error")));
                    assert_eq!(reply[1], RawWord::atom(atoms.intern("einval")));
                })
                .unwrap();
        });
    }

    /// A name whose character count exceeds the list limit is a system limit, not
    /// an empty name in the listing.
    #[test]
    fn a_listed_name_past_the_list_limit_is_a_system_limit() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(1024, 128);
        // A VM entered for this test keeps the encoding out of every other test.
        let _vm = dreamvm_resources::vm_settings::enter(
            dreamvm_resources::vm_settings::VmContext::new(Arc::new(
                dreamvm_resources::env_store::EnvStore::from_pairs::<_, &str, &str>([]),
            )),
        );
        crate::fs::encoding::set_native_name_encoding(Some(crate::fs::NativeNameEncoding::Utf8));
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                let huge = vec![b'a'; MAX_FILE_LIST_ELEMS + 1];
                let reply = reply_list_dir(&mut env, &[], (true, Ok(vec![b"ok".to_vec(), huge])));
                assert_eq!(reply.into_result().unwrap_err(), BifErr::SystemLimit);
            })
            .unwrap();
    }

    /// Every open of a `-configfd` number reads the bound bytes from their
    /// start, even while the process has another file under that number, and
    /// gives the guest no host descriptor.
    #[cfg(unix)]
    #[test]
    fn a_bound_descriptor_is_read_from_the_start_by_every_open() {
        use std::os::fd::AsRawFd;

        let occupant = File::open("/dev/null").unwrap();
        let number = occupant.as_raw_fd();
        let reg = Arc::new(CoreFileRegistry::new());
        reg.bind_configfd_replay([(number, Arc::from(&b"[{kernel, []}]."[..]))]);
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(1024, 128);

        with_core_file_registry(Arc::clone(&reg), || {
            owner
                .with_bif_ctx(|ctx| {
                    let args = [ctx.brand_raw(RawWord::small(i64::from(number)))];
                    let mut env = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                    let reply = cbif_prim_file_file_desc_to_ref_nif_1(&mut env, &args);
                    let reply = reply.into_result().unwrap().raw(BIF_RAW);
                    let reply = read_tuple(&env.ctx.heap, reply).unwrap();
                    assert_eq!(reply[0], RawWord::atom(ATOM_OK));
                })
                .unwrap();
        });

        let open = || {
            let replay = reg
                .open_configfd_replay(number)
                .expect("a bound descriptor");
            reg.insert_backing(replay, RawWord::NIL, true, false)
        };
        let (first, second) = (open(), open());
        assert!(reg.duplicate_descriptor(first.id()).is_none());
        let first = reg.get_file(first.id()).expect("an open handle");
        let second = reg.get_file(second.id()).expect("an open handle");
        assert_eq!(do_read_handle(&first, 8).unwrap().unwrap(), b"[{kernel");
        assert_eq!(do_read_handle(&second, 3).unwrap().unwrap(), b"[{k");
        assert_eq!(do_read_handle(&first, 99).unwrap().unwrap(), b", []}].");
        assert_eq!(do_read_handle(&first, 99).unwrap(), None);
        assert_eq!(do_write_handle(&second, b"x"), Err(PosixError::Ebadf));
        assert!(reg.open_configfd_replay(number + 1).is_none());
    }

    /// `file:sync/1` on a FIFO answers the host's `einval` even when no
    /// descriptor is left to hand the sync to a dirty job.
    #[cfg(target_os = "linux")]
    #[test]
    fn sync_without_a_spare_descriptor_still_reports_the_host_error() {
        use rustix::process::{Resource, getrlimit, setrlimit};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sync.fifo");
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            &path,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .unwrap();
        // Opened for reading and writing, a FIFO's open does not wait.
        let fifo = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let reg = Arc::new(CoreFileRegistry::new());
        let cold = reg.insert_backing(CoreFileBacking::Host(fifo), RawWord::NIL, true, true);
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(1024, 128);

        // Use up every descriptor below a lowered limit.
        let limit = getrlimit(Resource::Nofile);
        let mut lowered = limit;
        lowered.current = Some(256);
        setrlimit(Resource::Nofile, lowered).unwrap();
        let mut spare = Vec::new();
        while let Ok(f) = File::open("/dev/null") {
            spare.push(f);
        }

        let reply = with_core_file_registry(Arc::clone(&reg), || {
            let slot = CoreFileBifRegistry::resolve_by_names("prim_file", "sync_nif", 2).unwrap();
            owner
                .with_bif_ctx(|ctx| {
                    let handle = alloc_cold_handle_in_heap(&mut ctx.heap, &cold);
                    let args = [ctx.brand_raw(handle), ctx.brand_raw(RawWord::small(0))];
                    let mut cenv = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                    let reply = CoreFileBifRegistry::call(slot, &mut cenv, &args)
                        .into_result()
                        .unwrap()
                        .raw(BIF_RAW);
                    read_tuple(&cenv.ctx.heap, reply).map(<[RawWord]>::to_vec)
                })
                .unwrap()
                .0
        });
        drop(spare);
        setrlimit(Resource::Nofile, limit).unwrap();

        assert_eq!(
            reply,
            Some(vec![
                RawWord::atom(atoms.intern("error")),
                RawWord::atom(atoms.intern("einval")),
            ]),
            "a sync that cannot be handed off must still report the host's answer"
        );
    }

    #[test]
    fn core_file_lifecycle_pread_info_list_rename_delete_and_bare_write() {
        let dir = tempfile::tempdir().unwrap();
        let path_a = dir.path().join("alpha.bin");
        let path_b = dir.path().join("beta.bin");

        let reg = Arc::new(CoreFileRegistry::new());
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(1024, 128);

        with_core_file_registry(Arc::clone(&reg), || {
            let call_file = |owner: &mut RegionOwner,
                             name: &str,
                             arity: u8,
                             make_args: &dyn Fn(&mut BifCtx<'_>) -> Vec<RawWord>|
             -> RawWord {
                let slot = CoreFileBifRegistry::resolve_by_names("prim_file", name, arity).unwrap();
                let (w, _) = owner
                    .with_bif_ctx(|ctx| {
                        let raws = make_args(ctx);
                        let branded: Vec<BifVal<'_>> =
                            raws.into_iter().map(|r| ctx.brand_raw(r)).collect();
                        let mut cenv = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                        CoreFileBifRegistry::call(slot, &mut cenv, &branded)
                            .into_result()
                            .unwrap()
                            .raw(BIF_RAW)
                    })
                    .unwrap();
                w
            };

            // Native names carry the NUL terminator `prim_file.erl` appends.
            let p_a = [path_a.as_os_str().as_bytes(), &[0]].concat();
            let p_b = [path_b.as_os_str().as_bytes(), &[0]].concat();

            // open_nif(Path, [write, read, binary]) -> {ok, Handle}
            let open_res = call_file(&mut owner, "open_nif", 2, &|ctx| {
                let pb = alloc_binary_raw(&mut ctx.heap, &p_a);
                let rw = RawWord::atom(atoms.intern("read"));
                let ww = RawWord::atom(atoms.intern("write"));
                let bw = RawWord::atom(atoms.intern("binary"));
                let modes = alloc_list_words(ctx, &[rw, ww, bw]);
                vec![pb, modes]
            });
            let handle = {
                let t = owner.young.get(open_res.ptr_index()..).unwrap();
                assert_eq!(t[1], RawWord::atom(ATOM_OK));
                t[2]
            };
            assert_eq!(reg.open_handle_count(), 1);

            // write_nif > 64 bytes -> RefcBin
            let payload: Vec<u8> = (0..128u8).collect();
            let wr = call_file(&mut owner, "write_nif", 2, &|ctx| {
                let d = alloc_binary_raw(&mut ctx.heap, &payload);
                vec![handle, d]
            });
            assert_eq!(wr, RawWord::atom(ATOM_OK));

            // pread_nif(Handle, 16, 80) -> {ok, RefcBin}
            let pr = call_file(&mut owner, "pread_nif", 3, &|_| {
                vec![handle, RawWord::small(16), RawWord::small(80)]
            });
            let bin_w = owner.young[pr.ptr_index() + 2];
            assert_eq!(
                owner.young[bin_w.ptr_index()].0 & HDR_SUBTAG_MASK,
                HDR_REFC_BIN
            );
            let got_slice = owner
                .with_bif_ctx(|ctx| read_bin_bytes(&ctx.heap, bin_w).unwrap())
                .unwrap()
                .0;
            assert_eq!(got_slice, &payload[16..96]);

            // A successful allocate_nif is a write op too (`enotsup` off Linux).
            // The range lies inside the file, so its size stays 128.
            let al = call_file(&mut owner, "allocate_nif", 3, &|_| {
                vec![handle, RawWord::small(0), RawWord::small(64)]
            });
            #[cfg(target_os = "linux")]
            assert_eq!(al, RawWord::atom(ATOM_OK));
            let allocated = u64::from(al == RawWord::atom(ATOM_OK));

            // Counters incremented per-instance
            let id = owner
                .with_bif_ctx(|ctx| read_cold_handle_in_heap(&ctx.heap, handle).unwrap())
                .unwrap()
                .0;
            let res_arc = reg.get_file(id).unwrap();
            let snap = res_arc.snapshot_counters();
            assert_eq!(snap.read_ops, 1);
            assert_eq!(snap.write_ops, 1 + allocated);
            assert_eq!(snap.bytes_read, 80);
            assert_eq!(snap.bytes_written, 128);

            // close_nif
            let cr = call_file(&mut owner, "close_nif", 1, &|_| vec![handle]);
            assert_eq!(cr, RawWord::atom(ATOM_OK));
            assert_eq!(reg.open_handle_count(), 0);

            // read_info_nif + rename_nif + del_file_nif
            let info_w = call_file(&mut owner, "read_info_nif", 2, &|ctx| {
                let pb = alloc_binary_raw(&mut ctx.heap, &p_a);
                vec![pb, RawWord::small(1)]
            });
            let info_tup = owner.young.get(info_w.ptr_index()..).unwrap();
            assert_eq!(RawWord::header_payload(info_tup[0].0), 14);
            assert_eq!(info_tup[2], RawWord::small(128));

            let ren_w = call_file(&mut owner, "rename_nif", 2, &|ctx| {
                vec![
                    alloc_binary_raw(&mut ctx.heap, &p_a),
                    alloc_binary_raw(&mut ctx.heap, &p_b),
                ]
            });
            assert_eq!(ren_w, RawWord::atom(ATOM_OK));

            let del_w = call_file(&mut owner, "del_file_nif", 1, &|ctx| {
                vec![alloc_binary_raw(&mut ctx.heap, &p_b)]
            });
            assert_eq!(del_w, RawWord::atom(ATOM_OK));
            let del_again = call_file(&mut owner, "del_file_nif", 1, &|ctx| {
                vec![alloc_binary_raw(&mut ctx.heap, &p_b)]
            });
            let err_tup = owner.young.get(del_again.ptr_index()..).unwrap();
            assert_eq!(err_tup[1], RawWord::atom(atoms.intern("error")));
            assert_eq!(err_tup[2], RawWord::atom(atoms.intern("enoent")));

            // Without a VM to park in, a host write runs inline.
            let big = vec![0xABu8; 64];
            let wr2 = call_file(&mut owner, "open_nif", 2, &|ctx| {
                let pb = alloc_binary_raw(&mut ctx.heap, &p_a);
                let rw = RawWord::atom(atoms.intern("read"));
                let ww = RawWord::atom(atoms.intern("write"));
                let bw = RawWord::atom(atoms.intern("binary"));
                vec![pb, alloc_list_words(ctx, &[rw, ww, bw])]
            });
            let h2 = owner.young[wr2.ptr_index() + 2];
            let slot_wr =
                CoreFileBifRegistry::resolve_by_names("prim_file", "write_nif", 2).unwrap();
            let (written, _) = owner
                .with_bif_ctx(|ctx| {
                    let d = alloc_binary_raw(&mut ctx.heap, &big);
                    let args = [ctx.brand_raw(h2), ctx.brand_raw(d)];
                    let mut cenv = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                    CoreFileBifRegistry::call(slot_wr, &mut cenv, &args)
                        .into_result()
                        .map(|v| v.raw(BIF_RAW))
                })
                .unwrap();
            assert_eq!(written.ok(), Some(RawWord::atom(ATOM_OK)));
            assert_eq!(std::fs::read(&path_a).unwrap(), big);
            let _ = call_file(&mut owner, "close_nif", 1, &|_| vec![h2]);
            let _ = call_file(&mut owner, "del_file_nif", 1, &|ctx| {
                vec![alloc_binary_raw(&mut ctx.heap, &p_a)]
            });
        });
    }

    #[test]
    fn file_subsystem_on_bif_ctx_isolates_per_vm_registries_on_same_thread() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mem_a = BoundedMemFs::new(64 * 1024);
        mem_a.write_all(Path::new("/hello.txt"), b"vm-a").unwrap();
        let reg_a = Arc::new(CoreFileRegistry::new());
        reg_a
            .set_vfs_policy(CoreVfsPolicy::BoundedMemFs {
                fs: mem_a,
                allow_bundle_reads: false,
                audit: None,
            })
            .expect("install the policy");

        let mem_b = BoundedMemFs::new(64 * 1024);
        mem_b.write_all(Path::new("/hello.txt"), b"vm-b").unwrap();
        let reg_b = Arc::new(CoreFileRegistry::new());
        reg_b
            .set_vfs_policy(CoreVfsPolicy::BoundedMemFs {
                fs: mem_b,
                allow_bundle_reads: false,
                audit: None,
            })
            .expect("install the policy");

        let slot_read =
            CoreFileBifRegistry::resolve_by_names("prim_file", "read_file_nif", 1).unwrap();
        let mut owner = RegionOwner::with_capacity(1024, 128);
        let read_from = |owner: &mut RegionOwner, reg: &Arc<CoreFileRegistry>| -> Vec<u8> {
            let sub: Arc<dyn core::any::Any + Send + Sync> = reg.clone();
            owner
                .with_bif_ctx(|ctx| {
                    ctx.set_subsystems(Some(Arc::clone(&sub)), None);
                    let path_w = alloc_binary_raw(&mut ctx.heap, b"/hello.txt\0");
                    let args = [ctx.brand_raw(path_w)];
                    let mut env = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                    let val = CoreFileBifRegistry::call(slot_read, &mut env, &args)
                        .into_result()
                        .unwrap()
                        .raw(BIF_RAW);
                    let tup = env.ctx.heap.young.get(val.ptr_index()..).unwrap();
                    assert_eq!(tup[1], RawWord::atom(ATOM_OK));
                    let bin_w = tup[2];
                    read_bin_bytes(&env.ctx.heap, bin_w).unwrap()
                })
                .unwrap()
                .0
        };

        assert_eq!(read_from(&mut owner, &reg_a), b"vm-a");
        assert_eq!(read_from(&mut owner, &reg_b), b"vm-b");
    }

    #[test]
    fn memfs_rename_rejects_existing_directory_destination() {
        let fs = BoundedMemFs::new(4096);
        fs.write_all(Path::new("/src.txt"), b"payload").unwrap();
        fs.make_dir(Path::new("/target_dir")).unwrap();

        assert_eq!(
            fs.rename(Path::new("/src.txt"), Path::new("/target_dir")),
            Err(PosixError::Eisdir)
        );
        // Source file stays intact and directory stays a clean directory.
        assert_eq!(fs.read_all(Path::new("/src.txt")).unwrap(), b"payload");
        assert_eq!(
            fs.list_dir(Path::new("/target_dir")).unwrap(),
            Vec::<Vec<u8>>::new()
        );
        assert_eq!(fs.used_bytes(), 7);
    }

    /// A refused rename names the operand that was refused, for both
    /// confining policies.
    #[cfg(unix)]
    #[test]
    fn denied_rename_audits_the_refused_operand() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("inside.txt"), b"x").unwrap();
        let mem = BoundedMemFs::new(64 * 1024);
        mem.write_all(Path::new("/inside.txt"), b"x").unwrap();

        let audited: Arc<Mutex<Vec<(String, PathBuf)>>> = Arc::default();
        let audit = {
            let audited = Arc::clone(&audited);
            Some(Arc::new(move |op: &str, path: &Path| {
                audited
                    .lock()
                    .unwrap()
                    .push((op.to_owned(), path.to_owned()));
            }) as VfsAuditCallback)
        };
        let policies = [
            CoreVfsPolicy::BoundedMemFs {
                fs: mem,
                allow_bundle_reads: false,
                audit: audit.clone(),
            },
            CoreVfsPolicy::PreopenDir {
                canonical_root: std::fs::canonicalize(&root).unwrap(),
                read_only: false,
                audit,
            },
        ];
        let escaping = Path::new("../../outside.txt");
        let inside = Path::new("inside.txt");
        for policy in policies {
            let label = format!("{policy:?}");
            let reg = CoreFileRegistry::new();
            reg.set_vfs_policy(policy).expect("install the policy");
            for (src, dst) in [(escaping, inside), (inside, escaping)] {
                audited.lock().unwrap().clear();
                assert_eq!(
                    vfs_pair_op(&reg, PairOp::Rename, src, dst),
                    Err(PosixError::Eacces),
                    "{label}"
                );
                assert_eq!(
                    *audited.lock().unwrap(),
                    [("rename".to_owned(), escaping.to_path_buf())],
                    "{label}: {src:?} -> {dst:?}"
                );
            }
        }
    }

    #[test]
    fn memfs_rename_shares_single_cwd_snapshot() {
        let fs = BoundedMemFs::new(4096);
        fs.make_dir(Path::new("/a")).unwrap();
        fs.make_dir(Path::new("/b")).unwrap();
        fs.write_all(Path::new("/a/x"), b"1").unwrap();
        fs.write_all(Path::new("/b/x"), b"2").unwrap();
        fs.set_cwd(Path::new("/a")).unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let fs_cwd = Arc::clone(&fs);
        let done_cwd = Arc::clone(&done);
        let flipper = std::thread::spawn(move || {
            let mut toggle = false;
            while !done_cwd.load(Ordering::Relaxed) {
                let target = if toggle { "/a" } else { "/b" };
                let _ = fs_cwd.set_cwd(Path::new(target));
                toggle = !toggle;
            }
        });

        for _ in 0..200 {
            let _ = fs.rename(Path::new("x"), Path::new("y"));
            let _ = fs.rename(Path::new("y"), Path::new("x"));
        }
        done.store(true, Ordering::Relaxed);
        flipper.join().unwrap();

        // Neither file may ever migrate across directories due to split CWD reads.
        let in_a = fs
            .read_all(Path::new("/a/x"))
            .or_else(|_| fs.read_all(Path::new("/a/y")));
        let in_b = fs
            .read_all(Path::new("/b/x"))
            .or_else(|_| fs.read_all(Path::new("/b/y")));
        assert_eq!(in_a.unwrap(), b"1");
        assert_eq!(in_b.unwrap(), b"2");
    }

    #[test]
    fn cold_custody_drop_prunes_owner_index_entry() {
        let reg = CoreFileRegistry::new();
        let owner_pid = RawWord::small(42);
        let file = tempfile::tempfile().expect("tempfile");
        let cold = reg.insert_file(file, owner_pid, true, true);
        let id = cold.id();

        assert_eq!(reg.open_handle_count(), 1);
        assert_eq!(
            reg.owners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&owner_pid.0)
                .map(Vec::as_slice),
            Some(&[id][..])
        );

        // Dropping the last ColdRef retires the slot without explicit close/exit.
        drop(cold);

        assert_eq!(reg.open_handle_count(), 0);
        assert!(
            !reg.owners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&owner_pid.0),
            "owner index must be pruned when last cold custody retires"
        );
    }

    #[test]
    fn get_file_rejects_non_resource_handle_kind() {
        let reg = CoreFileRegistry::new();
        let file = tempfile::tempfile().expect("tempfile");
        let cold = reg.insert_file(file, RawWord::NIL, true, true);
        let id = cold.id();
        assert_eq!(id.kind, ColdKind::Resource);
        assert!(reg.get_file(id).is_some());

        let wrong_magic = ColdHandleId {
            kind: ColdKind::MagicRef,
            ..id
        };
        let wrong_callable = ColdHandleId {
            kind: ColdKind::NativeCallable,
            ..id
        };
        assert!(reg.get_file(wrong_magic).is_none());
        assert!(reg.get_file(wrong_callable).is_none());
        drop(cold);
    }

    #[cfg(unix)]
    #[test]
    fn preopen_dir_uses_owned_root_fd_even_after_root_is_renamed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("orig_root");
        let moved = tmp.path().join("moved_root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("secret.txt"), b"from-owned-root").unwrap();

        let reg = CoreFileRegistry::new();
        reg.set_vfs_policy(CoreVfsPolicy::PreopenDir {
            canonical_root: std::fs::canonicalize(&root).unwrap(),
            read_only: false,
            audit: None,
        })
        .expect("install the policy");

        // Move the directory and install a decoy at the old pathname.
        std::fs::rename(&root, &moved).unwrap();
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("secret.txt"), b"FROM-DECOY-PATH").unwrap();

        // Reads, stats, listings, and writes must stay bound to the owned root FD.
        assert_eq!(
            read_file_without_host(&reg, Path::new("/secret.txt"))
                .expect("a preopened root serves the read")
                .unwrap(),
            b"from-owned-root"
        );
        let listed = list_dir_without_host(&reg, Path::new("/"))
            .expect("a preopened root serves the listing")
            .unwrap();
        assert_eq!(listed, vec![b"secret.txt".to_vec()]);

        vfs_make_dir(&reg, Path::new("/sub")).unwrap();
        assert!(moved.join("sub").is_dir());
        assert!(!root.join("sub").exists());

        vfs_del_dir(&reg, Path::new("/sub")).unwrap();
        assert!(!moved.join("sub").exists());
    }

    /// A writable `directory` open is refused on the preopened-directory route as the
    /// host route refuses it, rather than taking a read-only shortcut.
    #[cfg(unix)]
    #[test]
    fn preopen_dir_refuses_a_writable_directory_open() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("sub")).unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let root_fd = rustix::fs::open(
            &root,
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        let open = |modes: CoreOpenModes| {
            preopen_open_file(&root_fd, &root, Path::new("/sub"), modes).map(drop)
        };
        let directory = CoreOpenModes {
            directory: true,
            ..CoreOpenModes::default()
        };
        assert_eq!(
            open(CoreOpenModes {
                read: true,
                ..directory
            }),
            Ok(())
        );
        for writable in [
            CoreOpenModes {
                write: true,
                ..directory
            },
            CoreOpenModes {
                read: true,
                write: true,
                ..directory
            },
            CoreOpenModes {
                append: true,
                write: true,
                ..directory
            },
        ] {
            assert_eq!(open(writable), Err(PosixError::Einval), "{writable:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn preopen_dir_read_link_info_does_not_follow_escaping_symlink_for_access() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside_readable");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(&outside, b"secret").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();

        let inside_ro = root.join("inside_ro");
        std::fs::write(&inside_ro, b"ok").unwrap();
        std::fs::set_permissions(&inside_ro, std::fs::Permissions::from_mode(0o400)).unwrap();
        std::os::unix::fs::symlink("inside_ro", root.join("in_root_link")).unwrap();
        std::os::unix::fs::symlink("missing_target", root.join("dangling_link")).unwrap();

        let reg = CoreFileRegistry::new();
        reg.set_vfs_policy(CoreVfsPolicy::PreopenDir {
            canonical_root: std::fs::canonicalize(&root).unwrap(),
            read_only: true,
            audit: None,
        })
        .expect("install the policy");

        // Following the escaping symlink is denied.
        assert_eq!(
            read_info_without_host(&reg, Path::new("/escape"), FileTimeFormat::Posix, true),
            Some(Err(PosixError::Eacces))
        );
        // No-follow link info on an escaping symlink does NOT probe the 0o644
        // outside target (which `access(2)` would report as ReadWrite) and
        // reports `Access::None` strictly within `root_fd`.
        let esc_info =
            read_info_without_host(&reg, Path::new("/escape"), FileTimeFormat::Posix, false)
                .expect("a preopened root serves the stat")
                .unwrap();
        assert_eq!(esc_info.file_type, Some(FileType::Symlink));
        assert_eq!(esc_info.access, Some(Access::None));

        // No-follow link info on an in-root symlink reports its in-root target's
        // access (`Access::Read` for 0o400), and a dangling link reports `None`.
        let in_root_info = read_info_without_host(
            &reg,
            Path::new("/in_root_link"),
            FileTimeFormat::Posix,
            false,
        )
        .expect("a preopened root serves the stat")
        .unwrap();
        assert_eq!(in_root_info.file_type, Some(FileType::Symlink));
        assert_eq!(in_root_info.access, Some(Access::Read));

        let dangling_info = read_info_without_host(
            &reg,
            Path::new("/dangling_link"),
            FileTimeFormat::Posix,
            false,
        )
        .expect("a preopened root serves the stat")
        .unwrap();
        assert_eq!(dangling_info.file_type, Some(FileType::Symlink));
        assert_eq!(dangling_info.access, Some(Access::None));

        std::fs::set_permissions(&inside_ro, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn whole_file_reads_enforce_max_file_io_bytes_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, b"0123456789").unwrap();

        assert_eq!(fs_ops::read_file_bounded(&path, 10).unwrap().len(), 10);
        assert_eq!(fs_ops::read_file_bounded(&path, 9), Err(PosixError::Enomem));

        let mem = BoundedMemFs::new(1024);
        mem.write_all(Path::new("/data.bin"), b"0123456789")
            .unwrap();
        assert_eq!(
            mem.read_all_bounded(Path::new("/data.bin"), 10)
                .unwrap()
                .len(),
            10
        );
        assert_eq!(
            mem.read_all_bounded(Path::new("/data.bin"), 9),
            Err(PosixError::Enomem)
        );

        let reg = CoreFileRegistry::new();
        reg.set_virtual_fs(CoreVirtualFsHooks {
            read_file: Some(Arc::new(|p| {
                (p == Path::new("/oversized.bin")).then(|| vec![0u8; MAX_FILE_IO_BYTES + 1])
            })),
            ..CoreVirtualFsHooks::default()
        });
        assert_eq!(
            read_file_without_host(&reg, Path::new("/oversized.bin")),
            Some(Err(PosixError::Enomem))
        );
    }

    #[test]
    fn memfs_exclusive_open_is_atomic_under_contention() {
        let fs = BoundedMemFs::new(64 * 1024);
        let reg = Arc::new(CoreFileRegistry::new());
        reg.set_vfs_policy(CoreVfsPolicy::BoundedMemFs {
            fs: Arc::clone(&fs),
            allow_bundle_reads: false,
            audit: None,
        })
        .expect("install the policy");

        let threads = 8usize;
        let rounds = 200usize;
        let barrier = Arc::new(std::sync::Barrier::new(threads));
        let modes = CoreOpenModes {
            write: true,
            exclusive: true,
            ..CoreOpenModes::default()
        };
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let reg = Arc::clone(&reg);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let mut wins = vec![false; rounds];
                    for (i, slot) in wins.iter_mut().enumerate() {
                        let path = PathBuf::from(format!("/race_{i}.lock"));
                        barrier.wait();
                        *slot = open_file_without_host(&reg, &path, modes)
                            .is_some_and(|opened| opened.is_ok());
                    }
                    wins
                })
            })
            .collect();
        let all_wins: Vec<Vec<bool>> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        for i in 0..rounds {
            let winners = all_wins.iter().filter(|w| w[i]).count();
            assert_eq!(
                winners, 1,
                "round {i}: exactly one exclusive creator may win"
            );
        }
    }

    #[test]
    fn memfs_open_handle_survives_unlink_and_rename_with_byte_accounting() {
        let fs = BoundedMemFs::new(1024);
        let reg = Arc::new(CoreFileRegistry::new());
        reg.set_vfs_policy(CoreVfsPolicy::BoundedMemFs {
            fs: Arc::clone(&fs),
            allow_bundle_reads: false,
            audit: None,
        })
        .expect("install the policy");

        let rw_modes = CoreOpenModes {
            read: true,
            write: true,
            ..CoreOpenModes::default()
        };
        let backing = open_file_without_host(&reg, Path::new("/file.txt"), rw_modes)
            .expect("the memory filesystem serves the open")
            .unwrap();
        let cold = reg.insert_backing(backing, RawWord::NIL, true, true);
        let id = cold.id();
        let res = reg.get_file(id).unwrap();

        do_write_handle(&res, b"original-data").unwrap();
        assert_eq!(fs.used_bytes(), 13);

        // Unlink while handle is open: bytes remain accounted and handle stays readable/writable.
        fs.delete(Path::new("/file.txt")).unwrap();
        assert_eq!(fs.used_bytes(), 13);
        assert_eq!(fs.read_all(Path::new("/file.txt")), Err(PosixError::Enoent));

        // Creating a new file at the same name must not alias the unlinked open handle.
        fs.write_all(Path::new("/file.txt"), b"new").unwrap();
        assert_eq!(fs.used_bytes(), 16);
        assert_eq!(
            do_pread_handle(&res, 0, 64).unwrap().as_deref(),
            Some(&b"original-data"[..])
        );

        // Stat on the unlinked open handle reports links == 0 and live size.
        {
            let guard = res.inner.lock().unwrap();
            let Some(CoreFileBacking::MemFs { fs, inode, .. }) = guard.as_ref() else {
                panic!("expected MemFs backing");
            };
            let info = fs.stat_inode(inode).unwrap();
            assert_eq!(info.size, Some(13));
            assert_eq!(info.links, Some(0));
        }

        // Closing the unlinked handle reclaims its 13 bytes while keeping the new file's 3 bytes.
        drop(res);
        drop(cold);
        assert_eq!(fs.used_bytes(), 3);

        // Rename preserves the same file object on an open handle.
        let backing2 = open_file_without_host(&reg, Path::new("/file.txt"), rw_modes)
            .expect("the memory filesystem serves the open")
            .unwrap();
        let cold2 = reg.insert_backing(backing2, RawWord::NIL, true, true);
        let id2 = cold2.id();
        let res2 = reg.get_file(id2).unwrap();
        fs.rename(Path::new("/file.txt"), Path::new("/moved.txt"))
            .unwrap();
        do_pwrite_handle(&res2, 3, b"-ext").unwrap();
        assert_eq!(fs.read_all(Path::new("/moved.txt")).unwrap(), b"new-ext");
        drop(res2);
        drop(cold2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_nonblocking_probe_handles_regular_files_dirs_and_preserves_fifo_enxio() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Regular files (small <= 64B and large > 64B) succeed inline once in dcache/page cache.
        let small = dir.path().join("small.txt");
        let large = dir.path().join("large.bin");
        let empty = dir.path().join("empty.bin");
        let large_payload: Vec<u8> = (0..8192).map(|i| (i % 251) as u8).collect();
        std::fs::write(&small, b"hello-inline").expect("write small");
        std::fs::write(&large, &large_payload).expect("write large");
        std::fs::write(&empty, b"").expect("write empty");
        // Warm dcache/page cache once.
        let _ = std::fs::read(&small);
        let _ = std::fs::read(&large);
        let _ = std::fs::read(&empty);

        match fs_ops::try_read_file_nonblocking(&small, MAX_FILE_IO_BYTES) {
            fs_ops::NonBlockingReadFile::Done(Ok(buf)) => assert_eq!(&*buf, b"hello-inline"),
            fs_ops::NonBlockingReadFile::Continue { file, partial } => {
                let buf = fs_ops::finish_read_file_handle_tracked(file, partial, MAX_FILE_IO_BYTES)
                    .expect("finish small");
                assert_eq!(&*buf, b"hello-inline");
            }
            fs_ops::NonBlockingReadFile::Done(Err(e)) => panic!("unexpected err: {e:?}"),
            fs_ops::NonBlockingReadFile::Punt => {
                // Acceptable on kernels without RESOLVE_CACHED; dirty path covers it.
            }
        }
        match fs_ops::try_read_file_nonblocking(&large, MAX_FILE_IO_BYTES) {
            fs_ops::NonBlockingReadFile::Done(Ok(buf)) => {
                assert_eq!(&*buf, large_payload.as_slice());
            }
            fs_ops::NonBlockingReadFile::Continue { file, partial } => {
                let buf = fs_ops::finish_read_file_handle_tracked(file, partial, MAX_FILE_IO_BYTES)
                    .expect("finish large");
                assert_eq!(&*buf, large_payload.as_slice());
            }
            fs_ops::NonBlockingReadFile::Done(Err(e)) => panic!("unexpected err: {e:?}"),
            fs_ops::NonBlockingReadFile::Punt => {}
        }
        match fs_ops::try_read_file_nonblocking(&empty, MAX_FILE_IO_BYTES) {
            fs_ops::NonBlockingReadFile::Done(Ok(buf)) => assert!(buf.is_empty()),
            fs_ops::NonBlockingReadFile::Continue { file, partial } => {
                let buf = fs_ops::finish_read_file_handle_tracked(file, partial, MAX_FILE_IO_BYTES)
                    .expect("finish empty");
                assert!(buf.is_empty());
            }
            fs_ops::NonBlockingReadFile::Done(Err(e)) => panic!("unexpected err: {e:?}"),
            fs_ops::NonBlockingReadFile::Punt => {}
        }

        // Directory returns EISDIR inline (or Punt on kernels without RESOLVE_CACHED).
        match fs_ops::try_open_regular_nonblocking(dir.path()) {
            fs_ops::NonBlockingOpen::Err(PosixError::Eisdir) | fs_ops::NonBlockingOpen::Punt => {}
            fs_ops::NonBlockingOpen::Regular { .. } => {
                panic!("directory must never open as regular file");
            }
            fs_ops::NonBlockingOpen::Err(other) => {
                panic!("expected Eisdir on directory, got {other:?}");
            }
        }

        // CRITICAL FIFO INVARIANT: probing a FIFO with `openat2(O_PATH, RESOLVE_CACHED)`
        // + `statx` must punt without blocking and must NEVER transiently bump `f_pipe->readers`
        // (a concurrent `open(fifo, O_WRONLY | O_NONBLOCK)` must keep seeing `ENXIO`).
        let fifo = dir.path().join("probe.fifo");
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            &fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .expect("mkfifoat");
        // Warm dcache for the FIFO inode.
        let _ = std::fs::metadata(&fifo);

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let fifo_bg = fifo.clone();
        let writer_probe = std::thread::spawn(move || {
            let mut spurious_opens = 0usize;
            while !stop_bg.load(Ordering::Relaxed) {
                match OpenOptions::new()
                    .write(true)
                    .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
                    .open(&fifo_bg)
                {
                    Ok(_) => spurious_opens += 1,
                    Err(e) => {
                        assert_eq!(
                            e.raw_os_error(),
                            Some(libc::ENXIO),
                            "writer open on readerless FIFO must see ENXIO, got {e:?}"
                        );
                    }
                }
            }
            spurious_opens
        });
        for _ in 0..2_000 {
            assert!(
                matches!(
                    fs_ops::try_open_regular_nonblocking(&fifo),
                    fs_ops::NonBlockingOpen::Punt
                ),
                "FIFO must always punt to dirty I/O pool"
            );
            assert!(
                matches!(
                    fs_ops::try_read_file_nonblocking(&fifo, MAX_FILE_IO_BYTES),
                    fs_ops::NonBlockingReadFile::Punt
                ),
                "FIFO read_file must always punt to dirty I/O pool"
            );
        }
        stop.store(true, Ordering::Relaxed);
        assert_eq!(
            writer_probe.join().expect("writer probe"),
            0,
            "O_PATH+statx probe must never bump f_pipe->readers"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_nonblocking_read_file_reads_zero_size_proc_file() {
        // `/proc/self/stat` reports `S_ISREG` with `stx_size == 0` while yielding live bytes.
        let path = Path::new("/proc/self/stat");
        if !path.exists() {
            return;
        }
        match fs_ops::try_read_file_nonblocking(path, MAX_FILE_IO_BYTES) {
            fs_ops::NonBlockingReadFile::Done(Ok(buf)) => {
                assert!(
                    !buf.is_empty(),
                    "/proc/self/stat must yield non-empty bytes despite stx_size == 0"
                );
            }
            fs_ops::NonBlockingReadFile::Continue { file, partial } => {
                let buf = fs_ops::finish_read_file_handle_tracked(file, partial, MAX_FILE_IO_BYTES)
                    .expect("finish /proc/self/stat");
                assert!(!buf.is_empty());
            }
            fs_ops::NonBlockingReadFile::Punt => {}
            fs_ops::NonBlockingReadFile::Done(Err(e)) => {
                panic!("unexpected error reading /proc/self/stat: {e:?}");
            }
        }
    }

    fn small_list(ctx: &mut BifCtx<'_>, items: &[i64]) -> RawWord {
        let words: Vec<RawWord> = items.iter().map(|&n| RawWord::small(n)).collect();
        alloc_list_words(ctx, &words)
    }

    /// `[[[...[65]...]]]`, `levels` lists deep.
    fn nested_list(ctx: &mut BifCtx<'_>, levels: usize) -> RawWord {
        let mut w = small_list(ctx, &[65]);
        for _ in 1..levels {
            w = alloc_list_words(ctx, &[w]);
        }
        w
    }

    fn small_ints(ctx: &BifCtx<'_>, mut w: RawWord) -> Vec<i64> {
        let mut out = Vec::new();
        while let Some((hd, tl)) = ctx.as_cons(ctx.brand_raw(w)) {
            out.push(hd.raw(BIF_RAW).as_small().expect("small element"));
            w = tl.raw(BIF_RAW);
        }
        out
    }

    /// Only descending into an element nests; a list's own continuation does not, so
    /// a flat iolist longer than the nesting limit is read whole.
    #[test]
    fn a_flat_iolist_longer_than_the_nesting_limit_is_read_whole() {
        let mut owner = RegionOwner::with_capacity(1 << 16, 128);
        owner
            .with_bif_ctx(|ctx| {
                let bytes: Vec<i64> = (0..(MAX_FILE_TERM_DEPTH as i64 * 3))
                    .map(|n| n % 256)
                    .collect();
                let list = small_list(ctx, &bytes);
                let out = read_iodata(ctx, list, MAX_FILE_IO_BYTES).expect("flat iolist");
                assert_eq!(out.len(), bytes.len());
                assert!(out.iter().zip(&bytes).all(|(&b, &n)| i64::from(b) == n));

                let nested = nested_list(ctx, 100);
                assert_eq!(read_iodata(ctx, nested, 16), Ok(vec![65]));
                let too_deep = nested_list(ctx, MAX_FILE_TERM_DEPTH + 10);
                assert_eq!(read_iodata(ctx, too_deep, 16), Err(BifErr::SystemLimit));
            })
            .unwrap();
    }

    /// The list-cell budget admits exactly its bound and refuses the cell after it.
    #[test]
    fn iodata_visits_exactly_its_list_cell_budget() {
        let mut owner = RegionOwner::with_capacity(1 << 12, 128);
        owner
            .with_bif_ctx(|ctx| {
                let three = small_list(ctx, &[1, 2, 3]);
                assert_eq!(read_iodata_limited(ctx, three, 16, 3), Ok(vec![1, 2, 3]));
                let four = small_list(ctx, &[1, 2, 3, 4]);
                assert_eq!(
                    read_iodata_limited(ctx, four, 16, 3),
                    Err(BifErr::SystemLimit)
                );
            })
            .unwrap();
    }

    /// A name list counts characters, not list continuations: a long flat name decodes,
    /// exactly the byte limit's worth is admitted, and one more is a system limit.
    #[test]
    fn a_flat_filename_list_is_bounded_by_characters_not_nesting() {
        let atoms = AtomTable::with_bootstrap();
        let mut owner = RegionOwner::with_capacity(1 << 20, 128);
        let _vm = dreamvm_resources::vm_settings::enter(
            dreamvm_resources::vm_settings::VmContext::new(Arc::new(
                dreamvm_resources::env_store::EnvStore::from_pairs::<_, &str, &str>([]),
            )),
        );
        crate::fs::encoding::set_native_name_encoding(Some(crate::fs::NativeNameEncoding::Utf8));
        owner
            .with_bif_ctx(|ctx| {
                let long = small_list(ctx, &vec![i64::from(b'a'); MAX_FILE_TERM_DEPTH * 2]);
                let Ok(DecodedPath::Path(path)) = decode_path_arg(ctx, &atoms, long) else {
                    panic!(
                        "a flat name of {} characters decodes",
                        MAX_FILE_TERM_DEPTH * 2
                    );
                };
                assert_eq!(path.as_os_str().len(), MAX_FILE_TERM_DEPTH * 2);

                let nested = nested_list(ctx, MAX_FILE_TERM_DEPTH + 10);
                assert!(matches!(
                    decode_path_arg(ctx, &atoms, nested),
                    Ok(DecodedPath::BadPath)
                ));

                let at_limit = small_list(ctx, &vec![i64::from(b'a'); MAX_FILE_PATH_BYTES]);
                assert!(matches!(
                    decode_path_arg(ctx, &atoms, at_limit),
                    Ok(DecodedPath::Path(_))
                ));
                let past_limit = small_list(ctx, &vec![i64::from(b'a'); MAX_FILE_PATH_BYTES + 1]);
                assert!(matches!(
                    decode_path_arg(ctx, &atoms, past_limit),
                    Err(BifErr::SystemLimit)
                ));
            })
            .unwrap();
    }

    /// The name byte limit is on the encoded name: characters UTF-8 widens to two bytes
    /// can pass the character count and still exceed it.
    #[test]
    fn a_filename_list_is_bounded_by_its_encoded_bytes() {
        let atoms = AtomTable::with_bootstrap();
        let mut owner = RegionOwner::with_capacity(1 << 20, 128);
        let _vm = dreamvm_resources::vm_settings::enter(
            dreamvm_resources::vm_settings::VmContext::new(Arc::new(
                dreamvm_resources::env_store::EnvStore::from_pairs::<_, &str, &str>([]),
            )),
        );
        owner
            .with_bif_ctx(|ctx| {
                let e_acute = small_list(ctx, &vec![0xE9; MAX_FILE_PATH_BYTES / 2 + 1]);
                crate::fs::encoding::set_native_name_encoding(Some(
                    crate::fs::NativeNameEncoding::Utf8,
                ));
                assert!(matches!(
                    decode_path_arg(ctx, &atoms, e_acute),
                    Err(BifErr::SystemLimit)
                ));
                // Latin-1 bytes are a path only where paths hold arbitrary bytes.
                #[cfg(unix)]
                {
                    crate::fs::encoding::set_native_name_encoding(Some(
                        crate::fs::NativeNameEncoding::Latin1,
                    ));
                    assert!(matches!(
                        decode_path_arg(ctx, &atoms, e_acute),
                        Ok(DecodedPath::Path(_))
                    ));
                }

                // The conversion BIF shares the bound.
                crate::fs::encoding::set_native_name_encoding(Some(
                    crate::fs::NativeNameEncoding::Utf8,
                ));
                let ets = EtsRegistry::new();
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                let args = [env.ctx.brand_raw(e_acute)];
                let reply = cbif_prim_file_internal_name2native_1(&mut env, &args);
                assert_eq!(reply.into_result().unwrap_err(), BifErr::SystemLimit);
            })
            .unwrap();
    }

    /// Shared sublists make a small term cost exponentially many visits; empty ones add
    /// no characters, so only the cons-cell count bounds the walk.
    #[test]
    fn a_filename_of_shared_empty_sublists_is_bounded_by_its_cons_visits() {
        let atoms = AtomTable::with_bootstrap();
        let mut owner = RegionOwner::with_capacity(1 << 12, 128);
        let _vm = dreamvm_resources::vm_settings::enter(
            dreamvm_resources::vm_settings::VmContext::new(Arc::new(
                dreamvm_resources::env_store::EnvStore::from_pairs::<_, &str, &str>([]),
            )),
        );
        owner
            .with_bif_ctx(|ctx| {
                // `L(n) = [L(n-1), L(n-1)]` over `[]` holds 2^n - 1 shared-cell visits in
                // a heap of `n` two-element lists.
                let mut shared = alloc_list_words(ctx, &[RawWord::NIL]);
                for _ in 0..40 {
                    shared = alloc_list_words(ctx, &[shared, shared]);
                }
                assert!(matches!(
                    decode_path_arg(ctx, &atoms, shared),
                    Err(BifErr::SystemLimit)
                ));
                let ets = EtsRegistry::new();
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                let args = [env.ctx.brand_raw(shared)];
                let reply = cbif_prim_file_internal_name2native_1(&mut env, &args);
                assert_eq!(reply.into_result().unwrap_err(), BifErr::SystemLimit);
            })
            .unwrap();
    }

    #[test]
    fn utf8_charlists_keep_their_scalars_in_order() {
        let mut owner = RegionOwner::with_capacity(1 << 10, 128);
        owner
            .with_bif_ctx(|ctx| {
                let list = alloc_utf8_charlist(ctx, "h\u{e9}\u{3bb}\u{1f600}").unwrap();
                assert_eq!(small_ints(ctx, list), [104, 0xE9, 0x3BB, 0x1F600]);
                assert_eq!(alloc_utf8_charlist(ctx, "").unwrap(), RawWord::NIL);
                let huge = "a".repeat(MAX_FILE_LIST_ELEMS + 1);
                assert_eq!(alloc_utf8_charlist(ctx, &huge), Err(BifErr::SystemLimit));
            })
            .unwrap();
    }

    /// A header may claim a payload up to the framed read's own maximum (just under
    /// 2 GiB); past the extent a plain read allows it is `enomem`, with no payload
    /// buffer sized from the claim.
    #[test]
    fn a_framed_read_refuses_a_payload_past_the_read_extent() {
        let header = |size: u32| {
            let mut h = size.to_be_bytes().to_vec();
            h.extend_from_slice(&8u32.to_be_bytes());
            h
        };
        let mut payload_reads = 0;
        let past = ipread(0, i64::from(i32::MAX), |_, size| {
            if size == 8 {
                Ok(Some(header(MAX_FILE_IO_BYTES as u32 + 1)))
            } else {
                payload_reads += 1;
                Ok(None)
            }
        });
        assert_eq!(past, Err(PosixError::Enomem));
        assert_eq!(payload_reads, 0);

        let at = ipread(0, i64::from(i32::MAX), |_, size| {
            Ok((size == 8).then(|| header(MAX_FILE_IO_BYTES as u32)))
        });
        assert_eq!(at, Ok(Some((MAX_FILE_IO_BYTES as u32, 8, None))));
    }

    /// `close_nif` answers the errno `close(2)` sets rather than `ok`.
    #[cfg(unix)]
    #[test]
    fn closing_a_host_file_reports_the_close_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("closed.bin");
        std::fs::write(&path, b"x").unwrap();
        assert_eq!(close_host(File::open(&path).unwrap()), Ok(()));

        let reg = Arc::new(CoreFileRegistry::new());
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(1024, 128);
        with_core_file_registry(Arc::clone(&reg), || {
            owner
                .with_bif_ctx(|ctx| {
                    let native = [path.as_os_str().as_bytes(), &[0]].concat();
                    let name = alloc_binary_raw(&mut ctx.heap, &native);
                    let read = RawWord::atom(atoms.intern("read"));
                    let modes = alloc_list_words(ctx, &[read]);
                    let args = [ctx.brand_raw(name), ctx.brand_raw(modes)];
                    let mut env = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);
                    let opened = cbif_prim_file_open_nif_2(&mut env, &args);
                    let opened = opened.into_result().unwrap().raw(BIF_RAW);
                    let handle = read_tuple(&env.ctx.heap, opened).unwrap()[1];

                    // The file stays owned and closes once; only the result is injected.
                    INJECTED_CLOSE_ERROR.with(|cell| cell.set(Some(PosixError::Ebadf)));
                    let args = [env.ctx.brand_raw(handle)];
                    let reply = cbif_prim_file_close_1(&mut env, &args);
                    let reply = reply.into_result().unwrap().raw(BIF_RAW);
                    let reply = read_tuple(&env.ctx.heap, reply).unwrap();
                    assert_eq!(reply[0], RawWord::atom(atoms.intern("error")));
                    assert_eq!(reply[1], RawWord::atom(atoms.intern("ebadf")));
                })
                .unwrap();
        });
    }
}
