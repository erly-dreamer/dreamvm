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

use std::sync::OnceLock;

#[cfg(feature = "term-heap-kernel-migration")]
use crate::trap::FileReply;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::FilenameWarning;
use dreamvm_term::Term;
use erly_file::{Access, FileInfo, FileTime, FileType, PosixError};
use erly_symbols::Atom;
use num_bigint::BigInt;

// ---------------------------------------------------------------------------
// Cached atom helpers
// ---------------------------------------------------------------------------

/// One-time atom cache for the small set of literals these BIFs emit. Each
/// `OnceLock` is initialized on first use; subsequent calls clone the cached
/// `Atom` value (a cheap canonical-identity copy).
macro_rules! atom_const {
    ($name:ident, $text:literal) => {
        fn $name() -> Atom {
            static CACHE: OnceLock<Atom> = OnceLock::new();
            CACHE
                .get_or_init(|| Atom::from_utf8($text.as_bytes()).expect("static atom"))
                .clone()
        }
    };
}

atom_const!(atom_ok, "ok");
atom_const!(atom_error, "error");
atom_const!(atom_file_info, "file_info");
atom_const!(atom_device, "device");
atom_const!(atom_directory, "directory");
atom_const!(atom_other, "other");
atom_const!(atom_regular, "regular");
atom_const!(atom_symlink, "symlink");
atom_const!(atom_read, "read");
atom_const!(atom_write, "write");
atom_const!(atom_read_write, "read_write");
atom_const!(atom_none, "none");
atom_const!(atom_no_translation, "no_translation");
atom_const!(atom_undefined, "undefined");

#[inline]
fn term_atom(a: Atom) -> Term {
    Term::atom(a)
}

#[inline]
fn term_named_atom(text: &str) -> Term {
    Term::atom(Atom::from_utf8(text.as_bytes()).expect("valid atom"))
}

#[inline]
fn term_posix(p: PosixError) -> Term {
    term_named_atom(p.to_atom_str())
}

// ---------------------------------------------------------------------------
// Public: reply constructors
// ---------------------------------------------------------------------------

/// `{ok, Binary}` for a successful read.
pub(crate) fn ok_binary(bytes: Vec<u8>) -> Term {
    Term::tuple(vec![term_atom(atom_ok()), Term::binary(bytes)])
}

/// `{ok, Unsigned}` for offsets and byte counts returned by the host.
///
/// OTP constructs file positions with `enif_make_uint64`, while Erlang-side
/// copy accumulation uses arbitrary-precision integers. Preserve that positive
/// domain instead of sign-flipping values above `i64::MAX`.
pub(crate) fn ok_u64(value: u64) -> Term {
    Term::tuple(vec![term_atom(atom_ok()), u64_term(value)])
}

/// `ok`: success for verbs returning the bare atom (`set_cwd`).
pub(crate) fn ok_atom() -> Term {
    term_atom(atom_ok())
}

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

/// `{ok, [Charlist | Binary]}` for `list_dir` / `list_dir_all`, honouring the
/// boot-installed filename encoding for entries that are not valid in it.
///
/// Mirrors ERTS `prim_file:internal_native2name/1` composed with
/// `prim_file:list_dir_convert/3`:
///
/// - **latin1** (`+fnl`, or `+fna`/auto on a non-UTF-8 locale): every entry is
///   a per-byte latin-1 charlist. All byte sequences decode, so `invalid` never
///   fires, matching ERTS `erts_bin_bytes_to_list`. A name that happens to be
///   valid UTF-8 is still rendered byte-per-byte (ERTS does not collapse
///   multi-byte sequences to a single code point under `+fnl`).
/// - **utf8** (`+fnu`, or `+fna`/auto on a UTF-8 locale): a valid-UTF-8 entry
///   is a code-point charlist; an undecodable one takes `invalid`, skipped
///   (`list_dir`) or returned as a raw `binary()` (`list_dir_all`), matching
///   ERTS' `{error, _}` arm.
///
/// Warning mode: under `+fnue` ([`InvalidName::Error`]) the first undecodable
/// entry aborts the whole listing with `{error, {no_translation, RawName}}`
/// (the `{error, _}` catch-all of `list_dir_convert/3`); `+fnuw`/no-flag
/// ([`InvalidName::Warning`]) warn then skip; `+fnui` ([`InvalidName::Skip`])
/// skips silently. `list_dir_all` ([`InvalidName::KeepAsBinary`]) keeps the raw
/// binary regardless of the mode. The boot path selects the `list_dir` variant
/// via [`list_dir_invalid_name`] from `VmFlags::filename_warning_mode`
/// installed by `dreamvm-cli`.
pub(crate) fn ok_dir_names(names: Vec<Vec<u8>>, invalid: InvalidName) -> Term {
    ok_dir_names_with_warning(names, invalid, |_| {})
}

/// Render directory names and report each undecodable entry selected by the
/// `+fnuw` policy before skipping it. Keeping the callback here lets the
/// term-and-filesystem adapter remain independent of process ownership while
/// the process-aware BIF body sends OTP's warning event.
pub(crate) fn ok_dir_names_with_warning(
    names: Vec<Vec<u8>>,
    invalid: InvalidName,
    warn: impl FnMut(&[u8]),
) -> Term {
    let encoding = crate::encoding::resolve_native_name_encoding();
    ok_dir_names_with_warning_in_encoding(names, invalid, encoding, warn)
}

fn ok_dir_names_with_warning_in_encoding(
    names: Vec<Vec<u8>>,
    invalid: InvalidName,
    encoding: crate::encoding::NativeNameEncoding,
    mut warn: impl FnMut(&[u8]),
) -> Term {
    let mut items: Vec<Term> = Vec::with_capacity(names.len());
    // OTP's efile driver prepends each readdir result before
    // `prim_file:list_dir_convert/3` traverses that intermediate list and
    // prepends each accepted result again. `fs_ops` gives DREAM the original
    // filesystem order directly, so traverse it backwards for warning/error
    // effects, then restore accepted entries to their visible order.
    for name in names.into_iter().rev() {
        match decode_native_name(&name, encoding) {
            Some(charlist) => items.push(charlist),
            None => match invalid {
                InvalidName::Skip => {}
                InvalidName::Warning => warn(&name),
                InvalidName::KeepAsBinary => items.push(Term::binary(name)),
                // `+fnue`: fail the whole call on the first undecodable name.
                InvalidName::Error => return error_no_translation(name),
            },
        }
    }
    items.reverse();
    Term::tuple(vec![term_atom(atom_ok()), proper_list(items)])
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_ok_dir_names(names: Vec<Vec<u8>>, invalid: InvalidName) -> FileReply {
    let encoding = crate::encoding::resolve_native_name_encoding();
    selected_ok_dir_names_in_encoding(names, invalid, encoding)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_ok_dir_names_in_encoding(
    names: Vec<Vec<u8>>,
    invalid: InvalidName,
    encoding: crate::encoding::NativeNameEncoding,
) -> FileReply {
    let mut items = Vec::with_capacity(names.len());
    for name in names.into_iter().rev() {
        match selected_decode_native_name(&name, encoding) {
            Some(charlist) => items.push(charlist),
            None => match invalid {
                InvalidName::Skip | InvalidName::Warning => {}
                InvalidName::KeepAsBinary => items.push(FileReply::binary(name)),
                InvalidName::Error => {
                    let reason = FileReply::tuple([
                        FileReply::atom("no_translation"),
                        FileReply::binary(name),
                    ]);
                    return FileReply::tuple([FileReply::atom("error"), reason]);
                }
            },
        }
    }
    items.reverse();
    FileReply::ok_value(FileReply::list(items))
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

/// `{error, {no_translation, RawName}}`: the `+fnue` `list_dir` failure for a
/// filename that cannot be decoded in the active encoding. `RawName` is the raw
/// filesystem bytes as a `binary()`, matching the `{error, _}` catch-all arm of
/// `prim_file:list_dir_convert/3`, where `RawName` is the binary the
/// `list_dir_nif` returned.
fn error_no_translation(raw_name: Vec<u8>) -> Term {
    let inner = Term::tuple(vec![
        term_atom(atom_no_translation()),
        Term::binary(raw_name),
    ]);
    Term::tuple(vec![term_atom(atom_error()), inner])
}

/// Decode a raw filesystem name into a charlist `Term` per the active encoding,
/// or `None` when the bytes are not valid in it.
///
/// - `Latin1`: never `None`; each byte becomes one code point (`0..=255`),
///   the ERTS `ERL_FILENAME_LATIN1` `erts_bin_bytes_to_list` path.
/// - `Utf8`: `Some(code-point charlist)` for valid UTF-8, else `None` (the
///   ERTS `{error, _}` arm `list_dir_convert/3` turns into a skip or a raw
///   binary).
fn decode_native_name(bytes: &[u8], encoding: crate::encoding::NativeNameEncoding) -> Option<Term> {
    use crate::encoding::NativeNameEncoding;
    match encoding {
        NativeNameEncoding::Latin1 => Some(latin1_charlist(bytes)),
        NativeNameEncoding::Utf8 => std::str::from_utf8(bytes)
            .ok()
            .map(|s| int_charlist(s.chars().map(|c| c as i64))),
    }
}

/// Per-byte latin-1 charlist: each byte becomes one integer code point.
fn latin1_charlist(bytes: &[u8]) -> Term {
    int_charlist(bytes.iter().map(|b| *b as i64))
}

/// Build a proper list of integer `Term`s from an iterator of code points.
fn int_charlist(codepoints: impl DoubleEndedIterator<Item = i64>) -> Term {
    let mut acc = Term::nil();
    for cp in codepoints.rev() {
        acc = Term::cons(Term::from(cp), acc);
    }
    acc
}

/// `{ok, #file_info{}}` for `read_file_info`.
///
/// The time fields in `info` are already rendered by `erly_file_host_core::fs_ops`
/// in the format requested (`FileTime::Posix` or `FileTime::Calendar`); this
/// function only wraps the record into the `{ok, Tuple}` envelope.
pub(crate) fn ok_file_info(info: FileInfo) -> Term {
    Term::tuple(vec![term_atom(atom_ok()), file_info_to_record(info)])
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

/// `{ok, #file_info{}}` for an immutable virtual archive entry.
pub(crate) fn ok_virtual_file_info(info: VirtualFileInfo) -> Term {
    let undefined = || term_named_atom("undefined");
    let file_type = match info.file_type {
        VirtualFileType::Regular => term_atom(atom_regular()),
        VirtualFileType::Directory => term_atom(atom_directory()),
    };
    let record = Term::tuple(vec![
        term_atom(atom_file_info()),
        u64_term(info.size),
        file_type,
        term_atom(atom_read()),
        undefined(),
        undefined(),
        undefined(),
        Term::from(info.mode),
        Term::from(1i64),
        Term::from(0i64),
        Term::from(0i64),
        Term::from(0i64),
        Term::from(0i64),
        Term::from(0i64),
    ]);
    Term::tuple(vec![term_atom(atom_ok()), record])
}

/// `{error, Posix}` for a failed verb.
pub(crate) fn error_posix(err: PosixError) -> Term {
    Term::tuple(vec![term_atom(atom_error()), term_posix(err)])
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_error_posix(err: PosixError) -> FileReply {
    FileReply::error_named(err.to_atom_str())
}

/// `{error, ReasonAtom}` for a named failure reason (e.g. `{error, badarg}`).
///
/// Used when C BEAM returns a typed error tuple rather than throwing. For
/// example `prim_file:read_file_info/1` with a non-path argument returns
/// `{error, badarg}` on C BEAM but DREAM's `extract_path` would throw.
pub(crate) fn error_named_reason(reason: &str) -> Term {
    Term::tuple(vec![term_atom(atom_error()), term_named_atom(reason)])
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_error_named_reason(reason: &str) -> FileReply {
    FileReply::error_named(reason)
}

/// `error`: the bare atom `erl_prim_loader:read_file/1` returns on failure.
pub(crate) fn error_atom() -> Term {
    term_atom(atom_error())
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_error_atom() -> FileReply {
    FileReply::atom("error")
}

// ---------------------------------------------------------------------------
// Term construction helpers
// ---------------------------------------------------------------------------

/// Decode a single raw path (cwd / `read_link` target) into a charlist Term.
///
/// UTF-8 bytes become a code-point charlist (the OTP `+fnu` default); non-UTF-8
/// bytes fall back to a per-byte latin-1 rendering so the boot path keeps
/// working on a path that happens to mix encodings. This is the single-name
/// path (`get_cwd`, `read_link`); the directory-listing verbs go through
/// [`ok_dir_names`], which is encoding-aware and applies the OTP skip / raw-
/// binary treatment to undecodable entries.
pub(crate) fn bytes_to_charlist(bytes: &[u8]) -> Term {
    match std::str::from_utf8(bytes) {
        Ok(s) => int_charlist(s.chars().map(|c| c as i64)),
        Err(_) => latin1_charlist(bytes),
    }
}

fn proper_list(items: Vec<Term>) -> Term {
    let mut acc = Term::nil();
    for it in items.into_iter().rev() {
        acc = Term::cons(it, acc);
    }
    acc
}

/// Render a `FileInfo` into the 14-element `#file_info{}` tuple.
///
/// Shape matches OTP's `#file_info{}` record wire form:
/// `{file_info, Size, Type, Access, Atime, Mtime, Ctime, Mode, Links,
///  MajorDevice, MinorDevice, Inode, Uid, Gid}`.
///
/// The three time fields are already rendered by `erly_file_host_core::fs_ops`
/// according to the `FileTimeFormat` requested by the caller:
/// - `FileTime::Posix { seconds }` -> integer seconds (`{time, posix}`).
/// - `FileTime::Calendar { year, month, day, hour, minute, second }` ->
///   `{{Y,M,D},{H,M,S}}` tuple (`{time, local}` or `{time, universal}`).
///
/// `size` / `major_device` / `minor_device` / `inode` are `u64` in erly's
/// `FileInfo` but OTP's `#file_info{}` types them as `integer()`, which has
/// no upper bound. A naive `as i64` would silently sign-flip on values past
/// `i64::MAX` (ZFS / large-XFS inodes can reach there); [`u64_term`]
/// promotes to a `Repr::BigInt` on overflow to preserve the BEAM contract.
fn file_info_to_record(info: FileInfo) -> Term {
    Term::tuple(vec![
        term_atom(atom_file_info()),
        optional_term(info.size, u64_term),
        optional_term(info.file_type, file_type_atom),
        optional_term(info.access, access_atom),
        optional_term(info.atime, file_time_term),
        optional_term(info.mtime, file_time_term),
        optional_term(info.ctime, file_time_term),
        optional_term(info.mode, Term::from),
        optional_term(info.links, Term::from),
        optional_term(info.major_device, u64_term),
        optional_term(info.minor_device, u64_term),
        optional_term(info.inode, u64_term),
        optional_term(info.uid, Term::from),
        optional_term(info.gid, Term::from),
    ])
}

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

/// Preserve OTP's `undefined` marker when erly reports an absent metadata
/// field, otherwise encode the field's exact typed value.
fn optional_term<T>(value: Option<T>, encode: impl FnOnce(T) -> Term) -> Term {
    value.map_or_else(|| term_atom(atom_undefined()), encode)
}

/// Build an integer `Term` from a `u64`, promoting to `Repr::BigInt` when
/// the value does not fit in `i64`.
///
/// The boot path's `.app` / `sys.config` / cert reads never trip the
/// overflow arm in practice (size, inode, dev for those files are all
/// small), but the BEAM contract demands `integer()`, not "u63", so the
/// promotion is correctness, not paranoia.
fn u64_term(v: u64) -> Term {
    match i64::try_from(v) {
        Ok(n) => Term::from(n),
        Err(_) => Term::from(BigInt::from(v)),
    }
}

fn file_type_atom(t: FileType) -> Term {
    match t {
        FileType::Device => term_atom(atom_device()),
        FileType::Directory => term_atom(atom_directory()),
        FileType::Other => term_atom(atom_other()),
        FileType::Regular => term_atom(atom_regular()),
        FileType::Symlink => term_atom(atom_symlink()),
        FileType::Unknown(s) => term_named_atom(&s),
    }
}

fn access_atom(a: Access) -> Term {
    match a {
        Access::Read => term_atom(atom_read()),
        Access::Write => term_atom(atom_write()),
        Access::ReadWrite => term_atom(atom_read_write()),
        Access::None => term_atom(atom_none()),
    }
}

/// Encode a `FileTime` value into a DREAM `Term`.
///
/// - `FileTime::Posix { seconds }` -> integer `Term` (the `{time, posix}` shape).
/// - `FileTime::Calendar { .. }` -> `{{Y,M,D},{H,M,S}}` tuple (`{time, local}`
///   or `{time, universal}`).
///
/// The time rendering is done by `erly_file_host_core::fs_ops::read_file_info`,
/// which uses `localtime_r` / `gmtime_r` (the same syscall path as C BEAM).
/// This function only encodes the already-rendered value into a DREAM `Term`.
fn file_time_term(t: FileTime) -> Term {
    match t {
        FileTime::Posix { seconds } => Term::from(seconds),
        FileTime::Calendar {
            year,
            month,
            day,
            hour,
            minute,
            second,
        } => {
            let date = Term::tuple(vec![
                Term::from(year as i64),
                Term::from(month as i64),
                Term::from(day as i64),
            ]);
            let time = Term::tuple(vec![
                Term::from(hour as i64),
                Term::from(minute as i64),
                Term::from(second as i64),
            ]);
            Term::tuple(vec![date, time])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

    fn ordered_directory_names() -> Vec<Vec<u8>> {
        vec![
            b"first".to_vec(),
            b"bad_a_\xff".to_vec(),
            b"middle".to_vec(),
            b"bad_b_\xfe".to_vec(),
            b"last".to_vec(),
        ]
    }

    #[test]
    fn directory_warning_and_error_effects_follow_otp_reverse_traversal() {
        let names = ordered_directory_names();
        let mut warned = Vec::new();
        let warning_reply = ok_dir_names_with_warning_in_encoding(
            names.clone(),
            InvalidName::Warning,
            crate::encoding::NativeNameEncoding::Utf8,
            |raw| warned.push(raw.to_vec()),
        );
        let visible_reply = ok_dir_names_with_warning_in_encoding(
            names.clone(),
            InvalidName::Skip,
            crate::encoding::NativeNameEncoding::Utf8,
            |_| unreachable!("ignore mode cannot warn"),
        );

        assert_eq!(warning_reply, visible_reply);
        assert_eq!(warned, [b"bad_b_\xfe".to_vec(), b"bad_a_\xff".to_vec()]);

        let error_reply = ok_dir_names_with_warning_in_encoding(
            names,
            InvalidName::Error,
            crate::encoding::NativeNameEncoding::Utf8,
            |_| unreachable!("error mode cannot warn"),
        );
        assert_eq!(error_reply, error_no_translation(b"bad_b_\xfe".to_vec()));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_directory_stages_typed_warnings_in_otp_effect_order() {
        let names = ordered_directory_names();
        let caller = dreamvm_term::Pid::external(erly_symbols::Pid::new(
            Atom::from_utf8(b"caller@node").expect("node atom"),
            1,
            0,
            0,
        ));
        let result = selected_list_dir_reply_in_encoding(
            names.clone(),
            InvalidName::Warning,
            crate::encoding::NativeNameEncoding::Utf8,
            |raw| FilenameWarning::new(caller.clone(), raw),
        );
        let visible_reply = selected_ok_dir_names_in_encoding(
            names.clone(),
            InvalidName::Skip,
            crate::encoding::NativeNameEncoding::Utf8,
        )
        .into_term();

        assert_eq!(result.reply.into_term(), visible_reply);
        assert_eq!(result.warnings.len(), 2);
        let expected_names = [&b"bad_b_\xfe"[..], &b"bad_a_\xff"[..]];
        for (warning, expected_name) in result.warnings.iter().zip(expected_names) {
            let (actual_caller, raw_name) = warning.parts();
            assert_eq!(actual_caller, &caller);
            assert_eq!(raw_name, expected_name);
        }

        let error = selected_list_dir_reply_in_encoding(
            names,
            InvalidName::Error,
            crate::encoding::NativeNameEncoding::Utf8,
            |_| unreachable!("+fnue cannot construct a warning DTO"),
        );
        assert!(error.warnings.is_empty());
        assert_eq!(
            error.reply.into_term(),
            error_no_translation(b"bad_b_\xfe".to_vec())
        );
    }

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

    fn all_undefined_file_info() -> FileInfo {
        FileInfo {
            size: None,
            file_type: None,
            access: None,
            atime: None,
            mtime: None,
            ctime: None,
            mode: None,
            links: None,
            major_device: None,
            minor_device: None,
            inode: None,
            uid: None,
            gid: None,
        }
    }

    #[test]
    fn file_info_record_preserves_all_undefined_fields() {
        let record = file_info_to_record(all_undefined_file_info());
        let ReprView::Tuple(fields) = record.view() else {
            panic!("file_info record must be a tuple")
        };

        assert_eq!(fields.len(), 14);
        assert_eq!(fields[0], term_atom(atom_file_info()));
        let undefined = term_atom(atom_undefined());
        assert!(
            fields[1..].iter().all(|field| field == &undefined),
            "every absent field must remain undefined"
        );
    }

    #[test]
    fn file_info_record_preserves_mixed_defined_and_undefined_fields() {
        let record = file_info_to_record(FileInfo {
            size: Some(u64::MAX),
            file_type: Some(FileType::Regular),
            access: Some(Access::ReadWrite),
            atime: None,
            mtime: Some(FileTime::Posix { seconds: -5 }),
            ctime: Some(FileTime::Calendar {
                year: 2026,
                month: 7,
                day: 28,
                hour: 23,
                minute: 59,
                second: 58,
            }),
            mode: None,
            links: Some(3),
            major_device: None,
            minor_device: Some(u64::MAX),
            inode: Some(99),
            uid: None,
            gid: Some(42),
        });
        let ReprView::Tuple(fields) = record.view() else {
            panic!("file_info record must be a tuple")
        };

        assert_eq!(fields.len(), 14);
        assert!(matches!(
            fields[1].view(),
            ReprView::BigInt(value) if value == &BigInt::from(u64::MAX)
        ));
        assert_eq!(fields[2], term_atom(atom_regular()));
        assert_eq!(fields[3], term_atom(atom_read_write()));
        assert_eq!(fields[4], term_atom(atom_undefined()));
        assert_eq!(fields[5], Term::from(-5i64));
        assert_eq!(
            fields[6],
            Term::tuple(vec![
                Term::tuple(vec![
                    Term::from(2026i64),
                    Term::from(7i64),
                    Term::from(28i64),
                ]),
                Term::tuple(vec![
                    Term::from(23i64),
                    Term::from(59i64),
                    Term::from(58i64),
                ]),
            ])
        );
        assert_eq!(fields[7], term_atom(atom_undefined()));
        assert_eq!(fields[8], Term::from(3u32));
        assert_eq!(fields[9], term_atom(atom_undefined()));
        assert!(matches!(
            fields[10].view(),
            ReprView::BigInt(value) if value == &BigInt::from(u64::MAX)
        ));
        assert_eq!(fields[11], Term::from(99i64));
        assert_eq!(fields[12], term_atom(atom_undefined()));
        assert_eq!(fields[13], Term::from(42u32));
    }

    #[test]
    fn unsigned_success_reply_promotes_without_sign_flipping() {
        let small = ok_u64(42);
        let ReprView::Tuple(small_fields) = small.view() else {
            panic!("success reply must be a tuple")
        };
        assert!(matches!(small_fields[1].view(), ReprView::Int(42)));

        let wide = ok_u64(u64::MAX);
        let ReprView::Tuple(wide_fields) = wide.view() else {
            panic!("success reply must be a tuple")
        };
        let ReprView::BigInt(value) = wide_fields[1].view() else {
            panic!("u64::MAX must be a positive bignum")
        };
        assert_eq!(value, &BigInt::from(u64::MAX));
    }
}
