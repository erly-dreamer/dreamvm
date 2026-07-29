//! Typed-result -> reply `Term` encoding for `file_server_2` responses.
//!
//! Each `encode_*` function is the exact inverse of the corresponding
//! `parse_*_reply` in `erly-file`. The wire shapes are pinned against
//! `erly-file/src/decoding.rs`; the round-trip tests in the integration test
//! suite confirm they close.
//!
//! Wire shapes follow `prim_file` / `file_server_2` at the `prim_file` layer
//! (`kernel/src/file_server.erl`, `prim_file_nif.c`):
//! - Times are POSIX integer seconds, NOT calendar tuples (the calendar
//!   conversion is `file.erl`'s client-side job).
//! - Charlists for filenames and paths (list of codepoint integers).
//!
//! Time encoding variant choice (critical fidelity point):
//! - POSIX timestamps from `std::fs::Metadata` are i64 seconds since epoch.
//! - `Term::SmallInteger(u8)` holds 0..=255 -- too small for any real mtime.
//! - `Term::Integer(i32)` holds only up to 2^31-1 = 2038-01-19T03:14:07Z;
//!   post-2038 timestamps overflow.
//! - `Term::BigInt { sign, digits }` holds arbitrary precision, and
//!   `erly_etf::term_to_i64` recognises all three variants.
//! - We encode time as `Term::Integer(i32)` when the value fits in i32
//!   (pre-2038 on current systems), and as `Term::BigInt` when it does not.
//!   `term_to_i64` on the decode side accepts both, so the round-trip closes.
//!   Same logic applies to ctime (i64 from `MetadataExt::ctime()`).

use std::path::Path;
use std::sync::LazyLock;

use erly_etf::{BigInt, Sign, Term};
use erly_file::{Access, FileInfo, FileTime, FileType, PosixError};
use erly_symbols::Atom;

macro_rules! cached_atom {
    ($name:ident, $value:literal) => {
        static $name: LazyLock<Atom> = LazyLock::new(|| Atom::known($value));
    };
}

cached_atom!(OK_ATOM, "ok");
cached_atom!(ERROR_ATOM, "error");
cached_atom!(FILE_INFO_ATOM, "file_info");
cached_atom!(UNDEFINED_ATOM, "undefined");
cached_atom!(BADARG_ATOM, "badarg");
cached_atom!(REGULAR_ATOM, "regular");
cached_atom!(DIRECTORY_ATOM, "directory");
cached_atom!(SYMLINK_ATOM, "symlink");
cached_atom!(DEVICE_ATOM, "device");
cached_atom!(OTHER_ATOM, "other");
cached_atom!(READ_ATOM, "read");
cached_atom!(WRITE_ATOM, "write");
cached_atom!(READ_WRITE_ATOM, "read_write");
cached_atom!(NONE_ATOM, "none");

macro_rules! cached_posix_atoms {
    ($( $variant:ident => $name:ident = $value:literal ),+ $(,)?) => {
        $(cached_atom!($name, $value);)+

        fn posix_atom(reason: &PosixError) -> Atom {
            match reason {
                $(PosixError::$variant => clone_cached(&$name),)+
                PosixError::Other(value) => Atom::from_utf8(value.as_bytes())
                    .expect("PosixError::Other contains valid UTF-8 within the OTP atom cap"),
            }
        }
    };
}

cached_posix_atoms! {
    Eacces => EACCES_ATOM = "eacces",
    Eagain => EAGAIN_ATOM = "eagain",
    Ebadf => EBADF_ATOM = "ebadf",
    Ebadmsg => EBADMSG_ATOM = "ebadmsg",
    Ebusy => EBUSY_ATOM = "ebusy",
    Edeadlk => EDEADLK_ATOM = "edeadlk",
    Edeadlock => EDEADLOCK_ATOM = "edeadlock",
    Edquot => EDQUOT_ATOM = "edquot",
    Eexist => EEXIST_ATOM = "eexist",
    Efault => EFAULT_ATOM = "efault",
    Efbig => EFBIG_ATOM = "efbig",
    Eftype => EFTYPE_ATOM = "eftype",
    Eintr => EINTR_ATOM = "eintr",
    Einval => EINVAL_ATOM = "einval",
    Eio => EIO_ATOM = "eio",
    Eisdir => EISDIR_ATOM = "eisdir",
    Eloop => ELOOP_ATOM = "eloop",
    Emfile => EMFILE_ATOM = "emfile",
    Emlink => EMLINK_ATOM = "emlink",
    Emultihop => EMULTIHOP_ATOM = "emultihop",
    Enametoolong => ENAMETOOLONG_ATOM = "enametoolong",
    Enfile => ENFILE_ATOM = "enfile",
    Enobufs => ENOBUFS_ATOM = "enobufs",
    Enodev => ENODEV_ATOM = "enodev",
    Enolck => ENOLCK_ATOM = "enolck",
    Enolink => ENOLINK_ATOM = "enolink",
    Enoent => ENOENT_ATOM = "enoent",
    Enomem => ENOMEM_ATOM = "enomem",
    Enospc => ENOSPC_ATOM = "enospc",
    Enosr => ENOSR_ATOM = "enosr",
    Enostr => ENOSTR_ATOM = "enostr",
    Enosys => ENOSYS_ATOM = "enosys",
    Enotblk => ENOTBLK_ATOM = "enotblk",
    Enotdir => ENOTDIR_ATOM = "enotdir",
    Enotsup => ENOTSUP_ATOM = "enotsup",
    Enxio => ENXIO_ATOM = "enxio",
    Eopnotsupp => EOPNOTSUPP_ATOM = "eopnotsupp",
    Eoverflow => EOVERFLOW_ATOM = "eoverflow",
    Eperm => EPERM_ATOM = "eperm",
    Epipe => EPIPE_ATOM = "epipe",
    Erange => ERANGE_ATOM = "erange",
    Erofs => EROFS_ATOM = "erofs",
    Espipe => ESPIPE_ATOM = "espipe",
    Esrch => ESRCH_ATOM = "esrch",
    Estale => ESTALE_ATOM = "estale",
    Etxtbsy => ETXTBSY_ATOM = "etxtbsy",
    Exdev => EXDEV_ATOM = "exdev",
}

fn clone_cached(atom: &LazyLock<Atom>) -> Atom {
    LazyLock::force(atom).clone()
}

// ---------------------------------------------------------------------------
// Non-UTF-8 name handling
// ---------------------------------------------------------------------------

/// Attempt to decode raw filesystem name bytes as UTF-8 and build a charlist.
///
/// Returns `Some(charlist_term)` if `bytes` is valid UTF-8, `None` otherwise.
/// Charlist encoding: each Unicode scalar is encoded as a `SmallInteger` if
/// it fits in `u8`, else as `Integer(i32)`.
///
/// Used by `encode_list_dir_ok_filtered` / `encode_list_dir_all_ok` and the
/// `read_link` reply helpers to decide between charlist, binary, or skip/error.
fn decode_name_utf8(bytes: &[u8]) -> Option<Term> {
    let s = std::str::from_utf8(bytes).ok()?;
    Some(str_to_charlist(s))
}

// ---------------------------------------------------------------------------
// Cached response atoms
// ---------------------------------------------------------------------------

fn ok_atom() -> Term {
    Term::Atom(clone_cached(&OK_ATOM))
}

fn error_atom() -> Term {
    Term::Atom(clone_cached(&ERROR_ATOM))
}

// ---------------------------------------------------------------------------
// {ok, Binary}
// ---------------------------------------------------------------------------

/// Encode a successful `read_file` reply: `{ok, Binary}`.
///
/// Inverse of `erly_file::parse_read_file_reply`.
pub fn encode_read_file_ok(bytes: Vec<u8>) -> Term {
    Term::Tuple(vec![ok_atom(), Term::Binary(bytes)])
}

// ---------------------------------------------------------------------------
// {ok, [Charlist, ...]}  (list_dir / list_dir_all)
// ---------------------------------------------------------------------------

/// Encode a `list_dir` reply: `{ok, [Charlist, ...]}`.
///
/// For each raw name, if the bytes are valid UTF-8 the name is included as a
/// charlist; if they are not valid UTF-8 the name is **skipped**. This matches
/// OTP's `prim_file:list_dir_1(Name, SkipInvalid=true)` -> `list_dir_convert`
/// behaviour under the default `+fnuw` (UTF-8 native encoding, warn on
/// undecodable) flag.
///
/// An empty directory (or a directory where all names are undecodable) returns
/// `{ok, []}` (the list is `Term::Nil`).
///
/// Reference: `erts/preloaded/src/prim_file.erl` `list_dir_convert/2`.
pub fn encode_list_dir_ok(raw_names: &[Vec<u8>]) -> Term {
    let entries: Vec<Term> = raw_names
        .iter()
        .filter_map(|name| decode_name_utf8(name))
        .collect();
    let list = build_list(entries);
    Term::Tuple(vec![ok_atom(), list])
}

/// Encode a `list_dir_all` reply: `{ok, [Charlist | Binary, ...]}`.
///
/// For each raw name, if the bytes are valid UTF-8 the name is included as a
/// charlist; if they are not valid UTF-8 the name is included as a
/// `Term::Binary` carrying the raw bytes. This matches OTP's
/// `prim_file:list_dir_1(Name, SkipInvalid=false)` behaviour.
///
/// Reference: `erts/preloaded/src/prim_file.erl` `list_dir_1/2`.
pub fn encode_list_dir_all_ok(raw_names: &[Vec<u8>]) -> Term {
    let entries: Vec<Term> = raw_names
        .iter()
        .map(|name| decode_name_utf8(name).unwrap_or_else(|| Term::Binary(name.clone())))
        .collect();
    let list = build_list(entries);
    Term::Tuple(vec![ok_atom(), list])
}

// ---------------------------------------------------------------------------
// {ok, #file_info{}}
// ---------------------------------------------------------------------------

/// Encode a successful `read_file_info` / `read_link_info` reply:
/// `{ok, {file_info, ...}}`.
///
/// Inverse of `erly_file::parse_read_file_info_reply`.
///
/// Wire shape (14-element tuple):
/// `{file_info, Size, Type, Access, Atime, Mtime, Ctime, Mode, Links,
///  MajorDevice, MinorDevice, Inode, Uid, Gid}`
///
/// Times are POSIX integer seconds (`prim_file_nif.c` uses `enif_make_int64`).
/// The calendar conversion is `file.erl`'s client-side job.
pub fn encode_file_info_ok(info: &FileInfo) -> Term {
    let file_info_atom = Term::Atom(clone_cached(&FILE_INFO_ATOM));
    let size = encode_optional(info.size.as_ref(), |value| encode_u64(*value));
    let ftype = encode_optional(info.file_type.as_ref(), encode_file_type);
    let access = encode_optional(info.access.as_ref(), encode_access);
    let atime = encode_optional(info.atime.as_ref(), encode_file_time);
    let mtime = encode_optional(info.mtime.as_ref(), encode_file_time);
    let ctime = encode_optional(info.ctime.as_ref(), encode_file_time);
    let mode = encode_optional(info.mode.as_ref(), |value| encode_u64(u64::from(*value)));
    let links = encode_optional(info.links.as_ref(), |value| encode_u64(u64::from(*value)));
    let major_device = encode_optional(info.major_device.as_ref(), |value| encode_u64(*value));
    let minor_device = encode_optional(info.minor_device.as_ref(), |value| encode_u64(*value));
    let inode = encode_optional(info.inode.as_ref(), |value| encode_u64(*value));
    let uid = encode_optional(info.uid.as_ref(), |value| encode_u64(u64::from(*value)));
    let gid = encode_optional(info.gid.as_ref(), |value| encode_u64(u64::from(*value)));
    let tuple = Term::Tuple(vec![
        file_info_atom,
        size,
        ftype,
        access,
        atime,
        mtime,
        ctime,
        mode,
        links,
        major_device,
        minor_device,
        inode,
        uid,
        gid,
    ]);
    Term::Tuple(vec![ok_atom(), tuple])
}

fn encode_optional<T>(value: Option<&T>, encode: impl FnOnce(&T) -> Term) -> Term {
    value.map_or_else(|| Term::Atom(clone_cached(&UNDEFINED_ATOM)), encode)
}

// ---------------------------------------------------------------------------
// {ok, CharlistTarget} | {error, einval}  (read_link / read_link_all)
// ---------------------------------------------------------------------------

/// Encode a `read_link` reply from raw target bytes.
///
/// - Decodable UTF-8 target: `{ok, Charlist}`.
/// - Undecodable target: `{error, einval}`.
///
/// This matches OTP's `prim_file:read_link_1(Name, AcceptRawNames=false)`
/// -> `translate_raw_name/1` behaviour.
///
/// Reference: `erts/preloaded/src/prim_file.erl` `translate_raw_name/1`.
pub fn encode_read_link_reply(raw_target: &[u8]) -> Term {
    match decode_name_utf8(raw_target) {
        Some(charlist) => Term::Tuple(vec![ok_atom(), charlist]),
        None => encode_posix_error(&PosixError::Einval),
    }
}

/// Encode a `read_link_all` reply from raw target bytes.
///
/// - Decodable UTF-8 target: `{ok, Charlist}`.
/// - Undecodable target: `{ok, Binary}` (raw bytes preserved).
///
/// This matches OTP's `prim_file:read_link_1(Name, AcceptRawNames=true)`
/// behaviour.
///
/// Reference: `erts/preloaded/src/prim_file.erl` `read_link_1/2`.
pub fn encode_read_link_all_reply(raw_target: &[u8]) -> Term {
    match decode_name_utf8(raw_target) {
        Some(charlist) => Term::Tuple(vec![ok_atom(), charlist]),
        None => Term::Tuple(vec![ok_atom(), Term::Binary(raw_target.to_vec())]),
    }
}

// ---------------------------------------------------------------------------
// ok  (bare atom, write ops)
// ---------------------------------------------------------------------------

/// Encode a successful write-op reply: bare atom `ok`.
///
/// Reference: `prim_file` write/make_dir/del_dir/delete/rename reply.
pub fn encode_ok() -> Term {
    ok_atom()
}

// ---------------------------------------------------------------------------
// {error, PosixAtom}
// ---------------------------------------------------------------------------

/// Encode an error reply: `{error, PosixAtom}`.
///
/// The posix atom string comes from `PosixError::to_atom_str`, which is the
/// inverse of the decoder's `PosixError::from_atom_str`. The round-trip is
/// guaranteed by the `posix_to_atom_str_round_trips` test in `erly-file`.
pub fn encode_posix_error(reason: &PosixError) -> Term {
    Term::Tuple(vec![error_atom(), Term::Atom(posix_atom(reason))])
}

/// Encode the `{error, badarg}` reply.
///
/// `badarg` is not a POSIX errno, so it cannot route through
/// [`encode_posix_error`]. It is the reply OTP's `prim_file:read_info_1/3`
/// produces when `adjust_times` clause-errors on an unrecognised `{time, T}`
/// atom (the `catch error:_ -> {error, badarg}` arm), after a successful stat.
///
/// Reference: `erts/preloaded/src/prim_file.erl` `read_info_1/3`
/// (lines 657-668).
pub fn encode_badarg() -> Term {
    Term::Tuple(vec![error_atom(), Term::Atom(clone_cached(&BADARG_ATOM))])
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Encode a `FileType` as its OTP atom.
fn encode_file_type(ft: &FileType) -> Term {
    let atom = match ft {
        FileType::Regular => clone_cached(&REGULAR_ATOM),
        FileType::Directory => clone_cached(&DIRECTORY_ATOM),
        FileType::Symlink => clone_cached(&SYMLINK_ATOM),
        FileType::Device => clone_cached(&DEVICE_ATOM),
        FileType::Other => clone_cached(&OTHER_ATOM),
        FileType::Unknown(s) => {
            // Unknown atoms are preserved as-is so the round-trip reconstructs
            // the same FileType::Unknown variant. A Rust `String` is always
            // valid UTF-8, so the from_utf8 call is infallible; the host never
            // produces FileType::Unknown (it builds FileInfo from std::fs), so
            // this branch exists only for encode/decode symmetry.
            return Term::Atom(
                Atom::from_utf8(s.as_bytes()).expect("Unknown FileType atom is valid UTF-8"),
            );
        }
    };
    Term::Atom(atom)
}

/// Encode an `Access` as its OTP atom.
fn encode_access(a: &Access) -> Term {
    let atom = match a {
        Access::Read => clone_cached(&READ_ATOM),
        Access::Write => clone_cached(&WRITE_ATOM),
        Access::ReadWrite => clone_cached(&READ_WRITE_ATOM),
        Access::None => clone_cached(&NONE_ATOM),
    };
    Term::Atom(atom)
}

/// Encode a `FileTime` as a Term.
///
/// `FileTime::Posix { seconds }` is encoded as a signed integer (see module
/// doc for the i32 / BigInt variant choice).
/// `FileTime::Calendar { ... }` is encoded as the `{{Y,M,D},{H,Mi,S}}` tuple
/// (produced for `{time, local}` -- the default -- and `{time, universal}`;
/// see `fs_ops::posix_to_file_time`). `{time, posix}` yields `FileTime::Posix`
/// (the integer form).
pub fn encode_file_time(t: &FileTime) -> Term {
    match t {
        FileTime::Posix { seconds } => encode_i64(*seconds),
        FileTime::Calendar {
            year,
            month,
            day,
            hour,
            minute,
            second,
        } => {
            // Encode {{Y,M,D},{H,Mi,S}} for completeness (calendar round-trips).
            let date = Term::Tuple(vec![
                encode_u64(u64::from(*year)),
                encode_u64(u64::from(*month)),
                encode_u64(u64::from(*day)),
            ]);
            let time = Term::Tuple(vec![
                encode_u64(u64::from(*hour)),
                encode_u64(u64::from(*minute)),
                encode_u64(u64::from(*second)),
            ]);
            Term::Tuple(vec![date, time])
        }
    }
}

/// Encode a non-negative u64 into the smallest correct Term integer variant.
///
/// - 0..=255: `SmallInteger(u8)`
/// - 256..=i32::MAX: `Integer(i32)` (fits without sign loss)
/// - i32::MAX+1..=u64::MAX: `BigInt` (little-endian, positive)
pub fn encode_u64(n: u64) -> Term {
    if n <= u64::from(u8::MAX) {
        return Term::SmallInteger(n as u8);
    }
    if n <= i32::MAX as u64 {
        return Term::Integer(n as i32);
    }
    // BigInt: little-endian base-256, positive.
    let mut digits = n.to_le_bytes().to_vec();
    // Trim trailing zero bytes (most-significant zeros in little-endian).
    while digits.last() == Some(&0) {
        digits.pop();
    }
    Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits,
    })
}

/// Encode a signed i64 into the smallest correct Term integer variant.
///
/// - 0..=255: `SmallInteger(u8)`
/// - 256..=i32::MAX: `Integer(i32)`
/// - i32::MIN..=-1: `Integer(i32)` when it fits; `BigInt` with Negative sign otherwise.
/// - values outside i32 range: `BigInt`
pub fn encode_i64(n: i64) -> Term {
    if n >= 0 && n <= u8::MAX as i64 {
        return Term::SmallInteger(n as u8);
    }
    if n >= i32::MIN as i64 && n <= i32::MAX as i64 {
        return Term::Integer(n as i32);
    }
    // BigInt: little-endian magnitude + sign.
    let (sign, mag) = if n >= 0 {
        (Sign::Positive, n as u64)
    } else {
        // i64::MIN is -2^63; wrapping_abs() is safe here.
        (Sign::Negative, (n as u64).wrapping_neg())
    };
    let mut digits = mag.to_le_bytes().to_vec();
    while digits.last() == Some(&0) {
        digits.pop();
    }
    if digits.is_empty() {
        digits.push(0);
    }
    Term::BigInt(BigInt { sign, digits })
}

/// Encode a filesystem path as an OTP charlist (list of codepoint integers).
///
/// OTP file returns paths/filenames as charlists over the distribution wire.
/// Reference: `code_server.erl`'s `path_to_charlist` pattern; same encoding.
pub fn path_to_charlist(p: &Path) -> Term {
    str_to_charlist(&p.to_string_lossy())
}

/// Encode a string as an OTP charlist (list of codepoint integers).
pub fn str_to_charlist(s: &str) -> Term {
    let elements: Vec<Term> = s
        .chars()
        .map(|c| {
            let n = c as u32;
            if n <= u8::MAX as u32 {
                Term::SmallInteger(n as u8)
            } else {
                Term::Integer(n as i32)
            }
        })
        .collect();
    build_list(elements)
}

/// Assemble a proper list (tail = Nil).
fn build_list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::term_to_i64;

    #[test]
    fn encode_u64_small() {
        assert_eq!(encode_u64(0), Term::SmallInteger(0));
        assert_eq!(encode_u64(255), Term::SmallInteger(255));
    }

    #[test]
    fn encode_u64_integer() {
        assert_eq!(encode_u64(256), Term::Integer(256));
        assert_eq!(encode_u64(i32::MAX as u64), Term::Integer(i32::MAX));
    }

    #[test]
    fn encode_u64_bigint() {
        let n = i32::MAX as u64 + 1;
        let t = encode_u64(n);
        match &t {
            Term::BigInt(b) => assert_eq!(b.sign, Sign::Positive),
            other => panic!("expected BigInt, got {other:?}"),
        }
        // term_to_i64 must recover the value.
        assert_eq!(term_to_i64(&t), Some(n as i64));
    }

    #[test]
    fn encode_i64_negative_fits_in_i32() {
        let t = encode_i64(-1);
        assert_eq!(t, Term::Integer(-1));
    }

    #[test]
    fn encode_i64_large_positive() {
        // 2040-01-01 is after 2038 overflow boundary.
        let ts: i64 = 2_209_032_000; // approx seconds to 2040
        let t = encode_i64(ts);
        // Should be BigInt.
        assert!(matches!(t, Term::BigInt(_)));
        assert_eq!(term_to_i64(&t), Some(ts));
    }

    #[test]
    fn encode_i64_round_trips_via_term_to_i64() {
        for &n in &[
            -1i64,
            0,
            127,
            255,
            256,
            i32::MAX as i64,
            i32::MAX as i64 + 1,
            3_000_000_000,
        ] {
            let t = encode_i64(n);
            let recovered = term_to_i64(&t);
            assert_eq!(recovered, Some(n), "round-trip failed for {n}");
        }
    }

    #[test]
    fn posix_error_term_is_two_tuple() {
        let t = encode_posix_error(&PosixError::Enoent);
        match &t {
            Term::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "error"));
                assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "enoent"));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn fixed_response_atoms_reuse_their_backing_text() {
        let first_ok = encode_ok();
        let second_ok = encode_ok();
        let (Term::Atom(first_ok), Term::Atom(second_ok)) = (&first_ok, &second_ok) else {
            panic!("encode_ok must return an atom");
        };
        assert!(std::ptr::eq(first_ok.as_str(), second_ok.as_str()));

        let first_error = encode_posix_error(&PosixError::Enoent);
        let second_error = encode_posix_error(&PosixError::Enoent);
        let (Term::Tuple(first_error), Term::Tuple(second_error)) = (&first_error, &second_error)
        else {
            panic!("encode_posix_error must return a tuple");
        };
        let (Term::Atom(first_reason), Term::Atom(second_reason)) =
            (&first_error[1], &second_error[1])
        else {
            panic!("the POSIX reason must be an atom");
        };
        assert!(std::ptr::eq(first_reason.as_str(), second_reason.as_str()));
    }

    #[test]
    fn file_info_undefined_fields_round_trip() {
        let info = FileInfo {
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
        };

        let reply = encode_file_info_ok(&info);
        let decoded =
            erly_file::parse_read_file_info_reply(reply).expect("undefined fields round-trip");
        assert_eq!(decoded, info);
    }
}
