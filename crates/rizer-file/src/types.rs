//! Typed reply shapes for the `file` BIF family.
//!
//! `FileInfo` mirrors the `#file_info{}` record from `kernel/include/file.hrl`.
//! `FileType` models the `type` field atom set.
//! `Access` models the `access` field atom set.
//! `FileTime` carries the local-time tuple `{{Y,M,D},{H,Mi,S}}` that OTP
//! returns by default (without `{time, posix}`).
//!
//! Reference: `kernel/include/file.hrl` and `kernel/doc/references/file.md`.

// ---------------------------------------------------------------------------
// FileTime
// ---------------------------------------------------------------------------

/// A local-time timestamp as returned by `file:read_file_info/1`.
///
/// OTP returns time fields as `{{Year, Month, Day}, {Hour, Min, Sec}}` local
/// calendar tuples by default. The `{time, posix}` option produces POSIX
/// epoch integers instead, but that form requires `read_file_info/2` --
/// out of scope for v0.1.
///
/// Reference: `kernel/include/file.hrl`, `kernel/doc/references/file.md`
/// (the `atime`, `mtime`, `ctime` fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTime {
    /// Year (e.g. 2024).
    pub year: u16,
    /// Month (1-12).
    pub month: u8,
    /// Day (1-31).
    pub day: u8,
    /// Hour (0-23).
    pub hour: u8,
    /// Minute (0-59).
    pub minute: u8,
    /// Second (0-59, or 60 for a leap second on platforms that report it).
    pub second: u8,
}

// ---------------------------------------------------------------------------
// FileType
// ---------------------------------------------------------------------------

/// The file type as returned in the `type` field of `#file_info{}`.
///
/// OTP atom set: `device | directory | other | regular | symlink`.
///
/// - `Device` -- `device`: a block or character device file.
/// - `Directory` -- `directory`: a directory.
/// - `Other` -- `other`: none of the above (FIFO, socket, etc.).
/// - `Regular` -- `regular`: an ordinary file.
/// - `Symlink` -- `symlink`: a symbolic link.
/// - `Unknown` -- a future OTP atom not yet in this list. Forward-compat
///   escape: the decoder surfaces unknown atoms as this variant (carrying
///   the raw atom) rather than returning an error.
///
/// Note: `Other` is a *valid* OTP value (non-regular, non-directory,
/// non-device, non-symlink). `Unknown` is the rizer-side "we don't recognise
/// this atom" bucket -- these are distinct roles.
///
/// Reference: `kernel/include/file.hrl:29-30`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileType {
    /// `device` -- a block or character device.
    Device,
    /// `directory` -- a directory.
    Directory,
    /// `other` -- a file that is not regular, directory, device, or symlink
    /// (e.g. a FIFO or socket).
    Other,
    /// `regular` -- an ordinary file.
    Regular,
    /// `symlink` -- a symbolic link.
    Symlink,
    /// A file-type atom returned by OTP that this decoder does not recognise.
    ///
    /// Retained so callers are not broken by a new OTP atom. The inner string
    /// is the raw atom text.
    Unknown(String),
}

// ---------------------------------------------------------------------------
// Access
// ---------------------------------------------------------------------------

/// The access mode as returned in the `access` field of `#file_info{}`.
///
/// OTP atom set: `read | write | read_write | none`.
///
/// Reference: `kernel/include/file.hrl:31`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// `read` -- the file can be read but not written.
    Read,
    /// `write` -- the file can be written but not read.
    Write,
    /// `read_write` -- the file can be both read and written.
    ReadWrite,
    /// `none` -- neither read nor write is permitted.
    None,
}

// ---------------------------------------------------------------------------
// FileInfo
// ---------------------------------------------------------------------------

/// Typed representation of the `#file_info{}` record.
///
/// All fields correspond directly to `#file_info{}` fields (see
/// `kernel/include/file.hrl`). Fields that OTP documents as potentially
/// `undefined` (platform-specific or fd-based calls) are wrapped in
/// `Option`; fields OTP guarantees to be set for a successful
/// `read_file_info/1` on a named file are non-optional.
///
/// On the distribution wire, `#file_info{}` becomes the tuple:
/// `{file_info, Size, Type, Access, Atime, Mtime, Ctime, Mode, Links,
///  MajorDevice, MinorDevice, Inode, Uid, Gid}`.
///
/// Reference: `kernel/include/file.hrl`, `kernel/doc/references/file.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    /// File size in bytes.
    pub size: u64,
    /// File type: regular, directory, device, symlink, other, or unknown.
    pub file_type: FileType,
    /// Access mode: read, write, read_write, or none.
    pub access: Access,
    /// Last access time (local calendar tuple by default).
    pub atime: FileTime,
    /// Last modification time (local calendar tuple by default).
    pub mtime: FileTime,
    /// Last status-change time on Unix; creation time on Windows.
    /// (Local calendar tuple by default.)
    pub ctime: FileTime,
    /// File permission bits (Unix mode integer, or Windows approximation).
    pub mode: u32,
    /// Number of hard links to the file (1 on filesystems without link support).
    pub links: u32,
    /// File-system identifier: drive number on Windows, major device on Unix.
    pub major_device: u64,
    /// Minor device number; only meaningful for device files on Unix.
    /// Zero on non-Unix platforms.
    pub minor_device: u64,
    /// Inode number on Unix. Zero on non-Unix platforms.
    pub inode: u64,
    /// Owner user ID on Unix. Zero on non-Unix platforms.
    pub uid: u32,
    /// Owner group ID on Unix. Zero on non-Unix platforms.
    pub gid: u32,
}
