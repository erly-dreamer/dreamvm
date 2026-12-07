//! Typed reply shapes for the `file` BIF family.
//!
//! `FileInfo` mirrors the `#file_info{}` record from `kernel/include/file.hrl`.
//! `FileType` models the `type` field atom set.
//! `Access` models the `access` field atom set.
//! `FileTime` carries the timestamp returned in `#file_info{}` time fields;
//! the variant depends on the `file_info_option()` used at call time.
//! `FileTimeFormat` encodes the `{time, local | universal | posix}` option.
//!
//! Reference: `kernel/include/file.hrl` and `kernel/doc/references/file.md`.

use erly_etf::Term;
use erly_symbols::Atom;

/// Options accepted by `file:read_file_info/2` and
/// `file:read_link_info/2`.
///
/// `time_format` controls the representation of the record's time fields.
/// `raw` bypasses the peer's file server and calls `prim_file` directly,
/// matching OTP's `raw` file-info option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileInfoOptions {
    /// The requested time representation.
    pub time_format: FileTimeFormat,
    /// Whether OTP should bypass its file server.
    pub raw: bool,
}

impl Default for FileInfoOptions {
    fn default() -> Self {
        Self {
            time_format: FileTimeFormat::Local,
            raw: false,
        }
    }
}

// ---------------------------------------------------------------------------
// FileTimeFormat
// ---------------------------------------------------------------------------

/// The `{time, ...}` option accepted by `file:read_file_info/2`.
///
/// Controls the representation of `atime`, `mtime`, and `ctime` in the
/// returned `#file_info{}` record.
///
/// Reference: `kernel/src/file.erl:342-343`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileTimeFormat {
    /// `{time, local}` -- calendar tuple `{{Y,M,D},{H,Mi,S}}` in the local
    /// timezone. This is the default for the one-argument
    /// `read_file_info/1` form.
    Local,
    /// `{time, universal}` -- calendar tuple `{{Y,M,D},{H,Mi,S}}` in UTC.
    Universal,
    /// `{time, posix}` -- signed integer (POSIX epoch seconds; pre-epoch
    /// timestamps are negative). Useful for cross-machine / cross-timezone comparisons.
    Posix,
}

impl FileTimeFormat {
    /// Encode as the `{time, Atom}` option term for the
    /// `file:read_file_info/2` args list.
    pub(crate) fn to_term(self) -> Term {
        let atom_str = match self {
            Self::Local => "local",
            Self::Universal => "universal",
            Self::Posix => "posix",
        };
        let time_key = Atom::from_utf8(b"time").expect("static atom");
        let time_val = Atom::from_utf8(atom_str.as_bytes()).expect("static atom");
        Term::Tuple(vec![Term::Atom(time_key), Term::Atom(time_val)])
    }
}

/// A calendar timestamp accepted by `file:change_time/2,3`.
///
/// OTP validates the calendar after receiving the tuple. This type preserves
/// the tuple's integer fields without assuming a timezone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileDateTime {
    /// Calendar year.
    pub year: i32,
    /// Calendar month.
    pub month: i32,
    /// Calendar day.
    pub day: i32,
    /// Hour.
    pub hour: i32,
    /// Minute.
    pub minute: i32,
    /// Second.
    pub second: i32,
}

impl FileDateTime {
    /// Construct a calendar timestamp.
    pub const fn new(year: i32, month: i32, day: i32, hour: i32, minute: i32, second: i32) -> Self {
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }

    pub(crate) fn to_term(self) -> Term {
        Term::Tuple(vec![
            Term::Tuple(vec![
                Term::Integer(self.year),
                Term::Integer(self.month),
                Term::Integer(self.day),
            ]),
            Term::Tuple(vec![
                Term::Integer(self.hour),
                Term::Integer(self.minute),
                Term::Integer(self.second),
            ]),
        ])
    }
}

/// Additional modes accepted by `file:write_file/3`.
///
/// OTP implicitly prepends `binary` and `write`, so those modes are not
/// represented here. Read-only modes and text encodings are likewise omitted
/// because they conflict with the whole-file binary write operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteFileOption {
    /// Append to the file instead of truncating it.
    Append,
    /// Fail with `eexist` when the path already exists.
    Exclusive,
    /// Bypass OTP's file server.
    Raw,
    /// Synchronize file data before the call returns.
    Sync,
    /// Enable OTP's default delayed-write buffering.
    DelayedWrite,
    /// Enable delayed-write buffering with explicit byte and delay bounds.
    DelayedWriteWith {
        /// Buffer size in bytes.
        size: u64,
        /// Maximum delay in milliseconds.
        delay: u64,
    },
    /// Read or write a gzip-compressed file.
    Compressed,
    /// Write one compressed member.
    CompressedOne,
}

// ---------------------------------------------------------------------------
// FileTime
// ---------------------------------------------------------------------------

/// A timestamp as returned in the `atime`, `mtime`, or `ctime` field of
/// `#file_info{}`.
///
/// The variant matches the `{time, ...}` option used at call time:
/// - [`FileTime::Calendar`] -- produced by `{time, local}` (default) or
///   `{time, universal}`. Carries a decomposed date-time tuple.
/// - [`FileTime::Posix`] -- produced by `{time, posix}`. Carries a
///   POSIX epoch seconds integer. Useful for cross-machine or
///   cross-timezone comparisons.
///
/// Reference: `kernel/include/file.hrl`, `kernel/doc/references/file.md`
/// (the `atime`, `mtime`, `ctime` fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileTime {
    /// Calendar tuple produced by `{time, local}` or `{time, universal}`.
    Calendar {
        /// Year (e.g. 2024).
        year: u16,
        /// Month (1-12).
        month: u8,
        /// Day (1-31).
        day: u8,
        /// Hour (0-23).
        hour: u8,
        /// Minute (0-59).
        minute: u8,
        /// Second (0-59, or 60 for a leap second on platforms that report it).
        second: u8,
    },
    /// POSIX epoch seconds produced by `{time, posix}`.
    ///
    /// Signed: OTP emits file times as `int64` seconds clamped to
    /// [-2145916800, 253402300799], so pre-epoch timestamps are negative.
    Posix {
        /// Seconds since the POSIX epoch (1970-01-01T00:00:00Z).
        seconds: i64,
    },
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
/// non-device, non-symlink). `Unknown` is the erly-side "we don't recognise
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
/// `kernel/include/file.hrl`). OTP permits the atom `undefined` in every
/// field, so every Rust field is optional. A value reported as absent stays
/// absent rather than being replaced with a plausible-looking zero or enum
/// variant.
///
/// On the distribution wire, `#file_info{}` becomes the tuple:
/// `{file_info, Size, Type, Access, Atime, Mtime, Ctime, Mode, Links,
///  MajorDevice, MinorDevice, Inode, Uid, Gid}`.
///
/// Reference: `kernel/include/file.hrl`, `kernel/doc/references/file.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    /// File size in bytes, or `None` for OTP's `undefined`.
    pub size: Option<u64>,
    /// File type, or `None` for OTP's `undefined`.
    pub file_type: Option<FileType>,
    /// Access mode, or `None` for OTP's `undefined`.
    pub access: Option<Access>,
    /// Last access time, or `None` for OTP's `undefined`.
    pub atime: Option<FileTime>,
    /// Last modification time, or `None` for OTP's `undefined`.
    pub mtime: Option<FileTime>,
    /// Last status-change time on Unix; creation time on Windows.
    /// `None` represents OTP's `undefined`.
    pub ctime: Option<FileTime>,
    /// File permission bits, or `None` for OTP's `undefined`.
    pub mode: Option<u32>,
    /// Number of hard links, or `None` for OTP's `undefined`.
    pub links: Option<u32>,
    /// File-system identifier, or `None` for OTP's `undefined`.
    pub major_device: Option<u64>,
    /// Minor device number, or `None` for OTP's `undefined`.
    pub minor_device: Option<u64>,
    /// Inode number, or `None` for OTP's `undefined`.
    pub inode: Option<u64>,
    /// Owner user ID, or `None` for OTP's `undefined`.
    pub uid: Option<u32>,
    /// Owner group ID, or `None` for OTP's `undefined`.
    pub gid: Option<u32>,
}
