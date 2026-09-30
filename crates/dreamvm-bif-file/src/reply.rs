//! Reply-term construction for the `prim_file:*` BIFs.
//!
//! Maps the typed results coming out of `erly_file_host_core::fs_ops` (raw
//! bytes, `FileInfo`, name lists, `PosixError`) into the OTP wire shapes the
//! caller expects:
//!
//! - `{ok, Term} | {error, Posix}` for the verb returns.
//! - `Posix` is an atom built from `erly_file::PosixError::to_atom_str`.
//! - `#file_info{}` becomes the 14-element tuple
//!   `{file_info, Size, Type, Access, Atime, Mtime, Ctime, Mode, Links,
//!    MajorDevice, MinorDevice, Inode, Uid, Gid}`.
//!   The time fields are whatever the `fs_ops::read_file_info` call rendered:
//!   - `FileTime::Posix { seconds }` -> integer seconds (the `{time, posix}` shape).
//!   - `FileTime::Calendar { .. }` -> `{{Y,M,D},{H,M,S}}` tuple (`{time, local}` /
//!     `{time, universal}`).  The conversion is done in erly's `fs_ops` using
//!     `localtime_r` (matching C BEAM's TZ handling), not here.

#[cfg(feature = "term-heap-kernel-migration")]
use crate::trap::FileReply;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::FilenameWarning;

use erly_file::{Access, FileInfo, FileTime, FileType, PosixError};
use erly_symbols::Atom;

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_ok_binary(bytes: Vec<u8>) -> FileReply {
    FileReply::ok_value(FileReply::binary(bytes))
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_ok_u64(value: u64) -> FileReply {
    FileReply::ok_value(FileReply::integer(value))
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_ok_charlist(bytes: &[u8]) -> FileReply {
    FileReply::ok_value(FileReply::charlist(bytes))
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_ok_atom() -> FileReply {
    FileReply::ok()
}

/// How `list_dir` vs `list_dir_all` treat a directory entry whose bytes do not
/// decode in the active filename encoding (the OTP `SkipInvalid` flag threaded
/// through `prim_file:list_dir_convert/3`).
#[derive(Clone, Copy)]
pub(crate) enum InvalidName {
    /// `list_dir` (`SkipInvalid=true`) under `+fnui`: drop the entry silently.
    Skip,
    /// `list_dir` (`SkipInvalid=true`) under `+fnuw` (or no flag): send the OTP
    /// warning event to `logger`, then drop the entry.
    Warning,
    /// `list_dir` (`SkipInvalid=true`) under `+fnue`: fail the whole call with
    /// `{error, {no_translation, RawName}}` (RawName = the raw bytes as a
    /// `binary()`) on the first undecodable entry, matching the `{error, _}`
    /// catch-all arm of `prim_file:list_dir_convert/3` (`prim_file.erl`).
    Error,
    /// `list_dir_all` (`SkipInvalid=false`): keep the raw bytes as a
    /// `binary()`. Independent of the warning mode -- the `SkipInvalid =:=
    /// false` clause matches before the warning-mode arms in OTP.
    KeepAsBinary,
}

/// Select the `list_dir` (`SkipInvalid=true`) undecodable-entry treatment from
/// the boot-installed `+fn{u,a}{w,i,e}` warning mode.
///
/// `+fnue` -> [`InvalidName::Error`] (fail the call); `+fnuw`/default ->
/// [`InvalidName::Warning`] (warn then skip); `+fnui` ->
/// [`InvalidName::Skip`] (silent skip). `list_dir_all` never calls this; it
/// always keeps the raw binary regardless of the mode.
pub(crate) fn list_dir_invalid_name() -> InvalidName {
    match crate::encoding::resolve_filename_warning_mode() {
        crate::encoding::FilenameWarningMode::Error => InvalidName::Error,
        crate::encoding::FilenameWarningMode::Warning => InvalidName::Warning,
        crate::encoding::FilenameWarningMode::Ignore => InvalidName::Skip,
    }
}

/// Selected `prim_file:list_dir/1` reply and its ordered filename warnings.
///
/// Both values are process-independent host descriptions. The scheduler later
/// builds the return and every logger event together under one destination
/// transaction.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedListDirReply {
    pub(crate) reply: FileReply,
    pub(crate) warnings: Vec<FilenameWarning>,
}

/// Convert one raw directory listing through OTP's reverse intermediate-list
/// traversal under the scheduler-captured filename policy.
///
/// The worker produces only the host reply and purpose-specific warning
/// descriptions. It does not consult thread-local VM settings.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_list_dir_reply_in_encoding(
    names: Vec<Vec<u8>>,
    invalid: InvalidName,
    encoding: crate::encoding::NativeNameEncoding,
    mut warning: impl FnMut(Box<[u8]>) -> FilenameWarning,
) -> SelectedListDirReply {
    let mut items = Vec::with_capacity(names.len());
    let mut warnings = Vec::new();
    for name in names.into_iter().rev() {
        match selected_decode_native_name(&name, encoding) {
            Some(charlist) => items.push(charlist),
            None => match invalid {
                InvalidName::Skip => {}
                InvalidName::Warning => warnings.push(warning(name.into_boxed_slice())),
                InvalidName::KeepAsBinary => items.push(FileReply::binary(name)),
                InvalidName::Error => {
                    debug_assert!(warnings.is_empty());
                    let reason = FileReply::tuple([
                        FileReply::atom("no_translation"),
                        FileReply::binary(name),
                    ]);
                    return SelectedListDirReply {
                        reply: FileReply::tuple([FileReply::atom("error"), reason]),
                        warnings,
                    };
                }
            },
        }
    }
    items.reverse();
    SelectedListDirReply {
        reply: FileReply::ok_value(FileReply::list(items)),
        warnings,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_decode_native_name(
    bytes: &[u8],
    encoding: crate::encoding::NativeNameEncoding,
) -> Option<FileReply> {
    use crate::encoding::NativeNameEncoding;
    let values: Vec<FileReply> = match encoding {
        NativeNameEncoding::Latin1 => bytes
            .iter()
            .map(|byte| FileReply::integer(i64::from(*byte)))
            .collect(),
        NativeNameEncoding::Utf8 => std::str::from_utf8(bytes)
            .ok()?
            .chars()
            .map(|value| FileReply::integer(i64::from(value as u32)))
            .collect(),
    };
    Some(FileReply::list(values))
}

/// Decode one native symlink target under the boot-resolved filename encoding.
///
/// OTP's `read_link_1/2` maps a failed `internal_native2name/1` decode to
/// `einval` for `read_link/1`, while `read_link_all/1` returns the raw binary.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_read_link_reply(
    bytes: Vec<u8>,
    accept_raw_names: bool,
    encoding: crate::encoding::NativeNameEncoding,
) -> FileReply {
    match selected_decode_native_name(&bytes, encoding) {
        Some(name) => FileReply::ok_value(name),
        None if accept_raw_names => selected_ok_binary(bytes),
        None => FileReply::error_named("einval"),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_ok_file_info(info: FileInfo) -> FileReply {
    FileReply::ok_value(selected_file_info_record(info))
}

/// The subset of `#file_info{}` an immutable virtual archive can supply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VirtualFileType {
    /// A regular file stored in the archive.
    Regular,
    /// An explicit or implied archive directory.
    Directory,
}

/// Stable metadata for a path in an immutable virtual archive.
///
/// Archives provide an uncompressed size, an entry type, and a POSIX-style
/// mode including the matching file-type bits.
/// They do not provide host filesystem timestamps, ownership, device identity,
/// or inode identity. Those fields are rendered as `undefined` or zero rather
/// than fabricated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VirtualFileInfo {
    /// Uncompressed file size, or zero for a directory.
    pub size: u64,
    /// Whether the path names a regular file or directory.
    pub file_type: VirtualFileType,
    /// POSIX-style mode, including file-type and permission bits.
    pub mode: u32,
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_error_posix(err: PosixError) -> FileReply {
    FileReply::error_named(err.to_atom_str())
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_error_named_reason(reason: &str) -> FileReply {
    FileReply::error_named(reason)
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_error_atom() -> FileReply {
    FileReply::atom("error")
}

// ---------------------------------------------------------------------------
// Term construction helpers
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_file_info_record(info: FileInfo) -> FileReply {
    let undefined = || FileReply::atom("undefined");
    let file_type = info.file_type.map_or_else(undefined, |value| {
        FileReply::atom(match value {
            FileType::Device => "device",
            FileType::Directory => "directory",
            FileType::Other => "other",
            FileType::Regular => "regular",
            FileType::Symlink => "symlink",
            FileType::Unknown(value) => return FileReply::atom(&value),
        })
    });
    let access = info.access.map_or_else(undefined, |value| {
        FileReply::atom(match value {
            Access::Read => "read",
            Access::Write => "write",
            Access::ReadWrite => "read_write",
            Access::None => "none",
        })
    });
    FileReply::tuple([
        FileReply::atom("file_info"),
        info.size.map_or_else(undefined, FileReply::integer),
        file_type,
        access,
        info.atime.map_or_else(undefined, selected_file_time),
        info.mtime.map_or_else(undefined, selected_file_time),
        info.ctime.map_or_else(undefined, selected_file_time),
        info.mode.map_or_else(undefined, FileReply::integer),
        info.links.map_or_else(undefined, FileReply::integer),
        info.major_device.map_or_else(undefined, FileReply::integer),
        info.minor_device.map_or_else(undefined, FileReply::integer),
        info.inode.map_or_else(undefined, FileReply::integer),
        info.uid.map_or_else(undefined, FileReply::integer),
        info.gid.map_or_else(undefined, FileReply::integer),
    ])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_file_time(time: FileTime) -> FileReply {
    match time {
        FileTime::Posix { seconds } => FileReply::integer(seconds),
        FileTime::Calendar {
            year,
            month,
            day,
            hour,
            minute,
            second,
        } => FileReply::tuple([
            FileReply::tuple([
                FileReply::integer(year),
                FileReply::integer(month),
                FileReply::integer(day),
            ]),
            FileReply::tuple([
                FileReply::integer(hour),
                FileReply::integer(minute),
                FileReply::integer(second),
            ]),
        ]),
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_tests {
    use super::*;

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_link_target_decode_follows_filename_encoding_and_raw_policy() {
        use crate::encoding::NativeNameEncoding;

        let raw = vec![0xff];
        let FileReply::Tuple(error) =
            selected_read_link_reply(raw.clone(), false, NativeNameEncoding::Utf8)
        else {
            panic!("invalid UTF-8 must return an error tuple");
        };
        assert!(
            matches!(error.as_slice(), [FileReply::Atom(tag), FileReply::Atom(reason)]
            if tag.as_str() == "error" && reason.as_str() == "einval")
        );

        let FileReply::Tuple(ok_raw) =
            selected_read_link_reply(raw.clone(), true, NativeNameEncoding::Utf8)
        else {
            panic!("read_link_all must return an ok tuple");
        };
        assert!(
            matches!(ok_raw.as_slice(), [FileReply::Atom(tag), FileReply::Binary(bytes)]
            if tag.as_str() == "ok" && bytes.as_slice() == raw.as_slice())
        );

        let FileReply::Tuple(ok_decoded) =
            selected_read_link_reply(raw, false, NativeNameEncoding::Latin1)
        else {
            panic!("Latin-1 target must return an ok tuple");
        };
        assert!(
            matches!(ok_decoded.as_slice(), [FileReply::Atom(tag), FileReply::List(chars)]
            if tag.as_str() == "ok"
                && matches!(chars.as_slice(), [FileReply::Integer(value)]
                    if value == &num_bigint::BigInt::from(255)))
        );
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_loader_full_name_uses_active_filename_encoding() {
        use crate::encoding::NativeNameEncoding;

        let bytes = [0xc3, 0xa9];
        let FileReply::List(latin1) =
            selected_decode_native_name(&bytes, NativeNameEncoding::Latin1).unwrap()
        else {
            panic!("Latin-1 filename must decode to a charlist");
        };
        assert!(matches!(latin1.as_slice(),
            [FileReply::Integer(first), FileReply::Integer(second)]
                if first == &num_bigint::BigInt::from(0xc3)
                    && second == &num_bigint::BigInt::from(0xa9)));

        let FileReply::List(utf8) =
            selected_decode_native_name(&bytes, NativeNameEncoding::Utf8).unwrap()
        else {
            panic!("UTF-8 filename must decode to a charlist");
        };
        assert!(matches!(utf8.as_slice(), [FileReply::Integer(value)]
            if value == &num_bigint::BigInt::from(0xe9)));
    }
}
