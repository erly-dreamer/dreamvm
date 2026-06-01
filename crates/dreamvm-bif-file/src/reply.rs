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
pub(crate) fn ok_file_info(info: FileInfo) -> Term {
    Term(Repr::Tuple(vec![
        term_atom(atom_ok()),
        file_info_to_record(info),
    ]))
}

/// `{error, Posix}` for a failed verb.
pub(crate) fn error_posix(err: PosixError) -> Term {
    Term(Repr::Tuple(vec![term_atom(atom_error()), term_posix(err)]))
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
///  MajorDevice, MinorDevice, Inode, Uid, Gid}`. Times are posix-integer
/// seconds (the NIF boundary shape; `file.erl`'s `read_file_info/1` then
/// converts to a calendar tuple via the `{time, _}` option).
///
/// `size` / `major_device` / `minor_device` / `inode` are `u64` in erly's
/// `FileInfo` but OTP's `#file_info{}` types them as `integer()`, which has
/// no upper bound. A naive `as i64` would silently sign-flip on values past
/// `i64::MAX` (ZFS / large-XFS inodes can reach there); [`u64_term`]
/// promotes to a `Repr::BigInt` on overflow to preserve the BEAM contract.
fn file_info_to_record(info: FileInfo) -> Term {
    Term(Repr::Tuple(vec![
        term_atom(atom_file_info()),
        u64_term(info.size),
        file_type_atom(info.file_type),
        access_atom(info.access),
        file_time(info.atime),
        file_time(info.mtime),
        file_time(info.ctime),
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

fn file_time(t: FileTime) -> Term {
    match t {
        FileTime::Posix { seconds } => Term::from(seconds),
        // erly's `fs_ops::read_file_info` only ever produces `FileTime::Posix`
        // (confirmed at `crates/erly-file-host-core/src/fs_ops.rs`: every
        // `FileTime` it constructs goes through `FileTime::Posix { seconds }`
        // -- the calendar-tuple conversion is `file.erl`'s client-side job).
        // A Calendar variant here would mean the erly contract drifted; fail
        // fast per the resilience discipline rather than silently substitute.
        FileTime::Calendar { .. } => unreachable!(
            "erly_file_host_core::fs_ops::read_file_info contract: \
             only FileTime::Posix is produced at the NIF-boundary shape"
        ),
    }
}
