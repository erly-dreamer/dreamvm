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

use dreamvm_term::{Repr, Term};
use erly_file::{Access, FileInfo, FileTime, FileType, PosixError};
use erly_symbols::Atom;
use num_bigint::BigInt;

// ---------------------------------------------------------------------------
// Cached atom helpers
// ---------------------------------------------------------------------------

/// One-time atom cache for the small set of literals these BIFs emit. Each
/// `OnceLock` is initialized on first use; subsequent calls clone the cached
/// `Atom` value (a cheap canonical-identity copy per ADR 0004).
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
    Term(Repr::Tuple(Box::new(vec![
        term_atom(atom_ok()),
        Term(Repr::Binary(Box::new(bytes))),
    ])))
}

/// `{ok, Charlist}` for a successful path / cwd return.
pub(crate) fn ok_charlist(bytes: &[u8]) -> Term {
    Term(Repr::Tuple(Box::new(vec![
        term_atom(atom_ok()),
        bytes_to_charlist(bytes),
    ])))
}

/// `ok` -- success for verbs returning the bare atom (`set_cwd`).
pub(crate) fn ok_atom() -> Term {
    term_atom(atom_ok())
}

/// `{ok, [Charlist, ...]}` for `list_dir`.
pub(crate) fn ok_charlist_list(names: Vec<Vec<u8>>) -> Term {
    let items: Vec<Term> = names.into_iter().map(|n| bytes_to_charlist(&n)).collect();
    Term(Repr::Tuple(Box::new(vec![
        term_atom(atom_ok()),
        proper_list(items),
    ])))
}

/// `{ok, #file_info{}}` for `read_file_info`.
///
/// The time fields in `info` are already rendered by `erly_file_host_core::fs_ops`
/// in the format requested (`FileTime::Posix` or `FileTime::Calendar`); this
/// function only wraps the record into the `{ok, Tuple}` envelope.
pub(crate) fn ok_file_info(info: FileInfo) -> Term {
    Term(Repr::Tuple(Box::new(vec![
        term_atom(atom_ok()),
        file_info_to_record(info),
    ])))
}

/// `{error, Posix}` for a failed verb.
pub(crate) fn error_posix(err: PosixError) -> Term {
    Term(Repr::Tuple(Box::new(vec![
        term_atom(atom_error()),
        term_posix(err),
    ])))
}

/// `{error, ReasonAtom}` for a named failure reason (e.g. `{error, badarg}`).
///
/// Used when C BEAM returns a typed error tuple rather than throwing -- for
/// example `prim_file:read_file_info/1` with a non-path argument returns
/// `{error, badarg}` on C BEAM but DREAM's `extract_path` would throw.
pub(crate) fn error_named_reason(reason: &str) -> Term {
    Term(Repr::Tuple(Box::new(vec![
        term_atom(atom_error()),
        term_named_atom(reason),
    ])))
}

/// `error` -- the bare atom `erl_prim_loader:read_file/1` returns on failure.
pub(crate) fn error_atom() -> Term {
    term_atom(atom_error())
}

// ---------------------------------------------------------------------------
// Term construction helpers
// ---------------------------------------------------------------------------

/// Decode raw bytes (a filesystem name) into a charlist Term.
///
/// UTF-8 path: each code point becomes an integer in the list (the OTP `+fnu`
/// default). Non-UTF-8 bytes fall back to a latin-1 byte-per-char rendering
/// so the boot path keeps working on filesystems that happen to mix
/// encodings -- consistent with `erly-file-host-core`'s `list_dir`
/// `SkipInvalid=true` strategy (it skips undecodable entries entirely; this
/// path takes the per-byte fallback when the caller did not opt into the
/// skip surface).
fn bytes_to_charlist(bytes: &[u8]) -> Term {
    let codepoints: Vec<i64> = match std::str::from_utf8(bytes) {
        Ok(s) => s.chars().map(|c| c as i64).collect(),
        Err(_) => bytes.iter().map(|b| *b as i64).collect(),
    };
    let mut acc = Term(Repr::Nil);
    for cp in codepoints.into_iter().rev() {
        acc = Term(Repr::Cons(Box::new((Term::from(cp), acc))));
    }
    acc
}

fn proper_list(items: Vec<Term>) -> Term {
    let mut acc = Term(Repr::Nil);
    for it in items.into_iter().rev() {
        acc = Term(Repr::Cons(Box::new((it, acc))));
    }
    acc
}

/// Render a `FileInfo` into the 14-element `#file_info{}` tuple.
///
/// Shape matches `kernel/include/file.hrl` and the wire form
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
    Term(Repr::Tuple(Box::new(vec![
        term_atom(atom_file_info()),
        u64_term(info.size),
        file_type_atom(info.file_type),
        access_atom(info.access),
        file_time_term(info.atime),
        file_time_term(info.mtime),
        file_time_term(info.ctime),
        Term::from(info.mode),
        Term::from(info.links),
        u64_term(info.major_device),
        u64_term(info.minor_device),
        u64_term(info.inode),
        Term::from(info.uid),
        Term::from(info.gid),
    ])))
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
            let date = Term(Repr::Tuple(Box::new(vec![
                Term::from(year as i64),
                Term::from(month as i64),
                Term::from(day as i64),
            ])));
            let time = Term(Repr::Tuple(Box::new(vec![
                Term::from(hour as i64),
                Term::from(minute as i64),
                Term::from(second as i64),
            ])));
            Term(Repr::Tuple(Box::new(vec![date, time])))
        }
    }
}
