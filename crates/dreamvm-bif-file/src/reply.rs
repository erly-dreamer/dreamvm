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
//!    MajorDevice, MinorDevice, Inode, Uid, Gid}`, posix-integer times
//!   (the NIF boundary shape -- the calendar conversion is the calling
//!   `file.erl`'s job).

use std::sync::OnceLock;

use chrono::{DateTime, Datelike, Local, TimeZone, Timelike, Utc};
use dreamvm_term::{Repr, Term};
use erly_file::{Access, FileInfo, FileTime, FileType, PosixError};
use erly_symbols::Atom;
use num_bigint::BigInt;

/// How `#file_info{}` time fields should be encoded -- the BEAM-surface
/// shape requested by `{time, _}` in the caller's `Opts` proplist.
///
/// Maps 1:1 to OTP `prim_file:from_posix_seconds/2`'s second argument
/// (`prim_file.erl:909-912`): `Posix` returns the raw seconds integer
/// (the NIF-boundary shape), `Universal` returns a `{{Y,M,D},{H,M,S}}`
/// tuple in UTC, `Local` returns the same in the system's local TZ.
///
/// `Local` is OTP's default for both `prim_file:read_file_info/1` and
/// `prim_file:read_file_info/2` (the latter when `Opts` omits `time`);
/// `Posix` is the BIF body's working representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimeFormat {
    Posix,
    Universal,
    Local,
}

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
    Term(Repr::Tuple(vec![
        term_atom(atom_ok()),
        Term(Repr::Binary(bytes)),
    ]))
}

/// `{ok, Charlist}` for a successful path / cwd return.
pub(crate) fn ok_charlist(bytes: &[u8]) -> Term {
    Term(Repr::Tuple(vec![
        term_atom(atom_ok()),
        bytes_to_charlist(bytes),
    ]))
}

/// `ok` -- success for verbs returning the bare atom (`set_cwd`).
pub(crate) fn ok_atom() -> Term {
    term_atom(atom_ok())
}

/// `{ok, [Charlist, ...]}` for `list_dir`.
pub(crate) fn ok_charlist_list(names: Vec<Vec<u8>>) -> Term {
    let items: Vec<Term> = names.into_iter().map(|n| bytes_to_charlist(&n)).collect();
    Term(Repr::Tuple(vec![term_atom(atom_ok()), proper_list(items)]))
}

/// `{ok, #file_info{}}` for `read_file_info`.
///
/// `time` selects the BEAM-surface encoding of the three time fields
/// (`atime`, `mtime`, `ctime`); see [`TimeFormat`].
pub(crate) fn ok_file_info(info: FileInfo, time: TimeFormat) -> Term {
    Term(Repr::Tuple(vec![
        term_atom(atom_ok()),
        file_info_to_record(info, time),
    ]))
}

/// `{error, Posix}` for a failed verb.
pub(crate) fn error_posix(err: PosixError) -> Term {
    Term(Repr::Tuple(vec![term_atom(atom_error()), term_posix(err)]))
}

/// `{error, ReasonAtom}` for a named failure reason (e.g. `{error, badarg}`).
///
/// Used when C BEAM returns a typed error tuple rather than throwing -- for
/// example `prim_file:read_file_info/1` with a non-path argument returns
/// `{error, badarg}` on C BEAM but DREAM's `extract_path` would throw.
pub(crate) fn error_named_reason(reason: &str) -> Term {
    Term(Repr::Tuple(vec![
        term_atom(atom_error()),
        term_named_atom(reason),
    ]))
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
///  MajorDevice, MinorDevice, Inode, Uid, Gid}`. The three time fields
/// are encoded per `time` (see [`TimeFormat`]).
///
/// `size` / `major_device` / `minor_device` / `inode` are `u64` in erly's
/// `FileInfo` but OTP's `#file_info{}` types them as `integer()`, which has
/// no upper bound. A naive `as i64` would silently sign-flip on values past
/// `i64::MAX` (ZFS / large-XFS inodes can reach there); [`u64_term`]
/// promotes to a `Repr::BigInt` on overflow to preserve the BEAM contract.
fn file_info_to_record(info: FileInfo, time: TimeFormat) -> Term {
    Term(Repr::Tuple(vec![
        term_atom(atom_file_info()),
        u64_term(info.size),
        file_type_atom(info.file_type),
        access_atom(info.access),
        file_time(info.atime, time),
        file_time(info.mtime, time),
        file_time(info.ctime, time),
        Term::from(info.mode),
        Term::from(info.links),
        u64_term(info.major_device),
        u64_term(info.minor_device),
        u64_term(info.inode),
        Term::from(info.uid),
        Term::from(info.gid),
    ]))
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

fn file_time(t: FileTime, format: TimeFormat) -> Term {
    let seconds = match t {
        FileTime::Posix { seconds } => seconds,
        // erly's `fs_ops::read_file_info` only ever produces `FileTime::Posix`
        // (confirmed at `crates/erly-file-host-core/src/fs_ops.rs`: every
        // `FileTime` it constructs goes through `FileTime::Posix { seconds }`
        // -- the calendar-tuple conversion is the BIF boundary's job).
        // A Calendar variant here would mean the erly contract drifted; fail
        // fast per the resilience discipline rather than silently substitute.
        FileTime::Calendar { .. } => unreachable!(
            "erly_file_host_core::fs_ops::read_file_info contract: \
             only FileTime::Posix is produced at the NIF-boundary shape"
        ),
    };
    match format {
        TimeFormat::Posix => Term::from(seconds),
        TimeFormat::Universal => calendar_tuple_utc(seconds),
        TimeFormat::Local => calendar_tuple_local(seconds),
    }
}

/// `{{Y,M,D},{H,M,S}}` in UTC. Mirrors OTP
/// `erlang:posixtime_to_universaltime/1` (`prim_file.erl:909`).
fn calendar_tuple_utc(seconds: i64) -> Term {
    let dt = DateTime::<Utc>::from_timestamp(seconds, 0)
        // Out-of-range posix seconds: clamp to epoch. The boot path never
        // hits this -- a stat() syscall yields a sensible 64-bit value --
        // but the function is total because the calling BIF returns a Term,
        // not a Result.
        .unwrap_or_else(|| DateTime::<Utc>::from_timestamp(0, 0).expect("epoch fits"));
    datetime_to_tuple(
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
    )
}

/// `{{Y,M,D},{H,M,S}}` in the system's local timezone. Mirrors OTP
/// `erlang:universaltime_to_localtime(erlang:posixtime_to_universaltime(_))`
/// (`prim_file.erl:911`). The TZ database is read via `iana-time-zone`
/// (chrono's `Local` backend); a missing or unparseable `TZ` env var
/// falls back to UTC -- chrono's documented behaviour.
fn calendar_tuple_local(seconds: i64) -> Term {
    let dt = Local
        .timestamp_opt(seconds, 0)
        .single()
        .unwrap_or_else(|| Local.timestamp_opt(0, 0).single().expect("epoch fits"));
    datetime_to_tuple(
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
    )
}

fn datetime_to_tuple(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> Term {
    let date = Term(Repr::Tuple(vec![
        Term::from(year as i64),
        Term::from(month as i64),
        Term::from(day as i64),
    ]));
    let time = Term(Repr::Tuple(vec![
        Term::from(hour as i64),
        Term::from(minute as i64),
        Term::from(second as i64),
    ]));
    Term(Repr::Tuple(vec![date, time]))
}
