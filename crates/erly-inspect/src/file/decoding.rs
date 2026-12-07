//! Decoding of file query, link, and mutation RPC replies.
//!
//! Public entry points:
//! - [`parse_read_file_reply`]: decodes `{ok, Binary} | {error, Reason}`.
//! - [`parse_list_dir_reply`]: decodes `{ok, [Filename]} | {error, Reason}`.
//! - [`parse_read_file_info_reply`]: decodes `{ok, #file_info{}} | {error, Reason}`.
//! - [`parse_read_link_reply`]: decodes `{ok, Filename} | {error, Reason}`.
//! - [`parse_mutation_reply`]: decodes `ok | {error, Reason}`.
//!
//! Any unexpected shape returns a typed error carrying a
//! `TermDescription` of the offending term. Unknown file-type atoms
//! surface as `FileType::Unknown(atom)` rather than an error; unknown
//! posix atoms surface as `PosixError::Other(atom)`.

use crate::deps::erly_rpc::take_badrpc_reason;
#[cfg(any(feature = "blocking", feature = "tokio"))]
use erly_etf::TermDescription;
use erly_etf::{Term, term_to_i64, term_to_u64};

use crate::file::error::{FileError, PosixError, describe_term};
#[cfg(any(feature = "blocking", feature = "tokio"))]
use crate::file::types::FileTimeFormat;
use crate::file::types::{Access, FileInfo, FileTime, FileType};

// ---------------------------------------------------------------------------
// file:read_file/1
// ---------------------------------------------------------------------------

/// Parse the reply from `file:read_file(Path)`.
///
/// Returns:
/// - `Ok(bytes)` when OTP returned `{ok, Binary}`.
/// - `Err(FileError::FileTooLarge { size, cap })` when `max_bytes` is set
///   and the binary's length exceeds it.
/// - `Err(FileError::Posix { reason })` when OTP returned `{error, posix_atom}`.
/// - `Err(FileError::BadArg { .. })` for `{error, badarg}`.
/// - `Err(FileError::Terminated { .. })` for `{error, terminated}`.
/// - `Err(FileError::SystemLimit { .. })` for `{error, system_limit}`.
/// - `Err(...)` on any other shape mismatch.
///
/// Reference: `kernel/src/file.erl:1075-1076`.
pub fn parse_read_file_reply(
    mut term: Term,
    max_bytes: Option<usize>,
) -> Result<Vec<u8>, FileError> {
    const CALL: &str = "file:read_file/1";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(FileError::BadRpc {
            call: CALL,
            reason: Box::new(reason),
        });
    }
    let (tag, mut payload) = split_ok_error_tuple(term, CALL)?;
    match tag {
        ReplyTag::Ok => match &mut payload {
            Term::Binary(bytes) => {
                if let Some(cap) = max_bytes
                    && bytes.len() > cap
                {
                    return Err(FileError::FileTooLarge {
                        call: CALL,
                        size: bytes.len(),
                        cap,
                    });
                }
                Ok(std::mem::take(bytes))
            }
            other => Err(FileError::ExpectedBinary {
                call: CALL,
                got: describe_term(other),
            }),
        },
        ReplyTag::Error => Err(decode_error_reason(payload, CALL)),
    }
}

// ---------------------------------------------------------------------------
// file:list_dir/1
// ---------------------------------------------------------------------------

/// Parse the reply from `file:list_dir(Dir)`.
///
/// Returns:
/// - `Ok(names)` when OTP returned `{ok, [Filename]}`. Each filename is
///   decoded from a charlist to a Rust `String`.
/// - `Err(FileError::Posix { reason })` when OTP returned `{error, posix_atom}`.
/// - `Err(FileError::BadArg { .. })` for `{error, badarg}`.
/// - `Err(FileError::Terminated { .. })` for `{error, terminated}`.
/// - `Err(FileError::SystemLimit { .. })` for `{error, system_limit}`.
/// - `Err(...)` on any other shape mismatch.
///
/// OTP's `list_dir/1` returns filenames as charlists (lists of codepoint
/// integers) by default. Per `file.erl:61-63`, when running in `utf8` mode,
/// `list_dir/1` and `read_link/1` never return raw filenames (a raw
/// filename is a binary). Unconvertible entries surface as
/// `{error, {no_translation, Binary}}` rather than appearing in the list.
/// A binary in the filename position would surface as `InvalidFilename`
/// rather than being silently converted.
///
/// `list_dir_all/1` (which returns raw filenames in-list) is a separate
/// BIF not covered by this crate.
///
/// Reference: `kernel/src/file.erl:1044-1045`.
pub fn parse_list_dir_reply(mut term: Term) -> Result<Vec<String>, FileError> {
    const CALL: &str = "file:list_dir/1";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(FileError::BadRpc {
            call: CALL,
            reason: Box::new(reason),
        });
    }
    let (tag, mut payload) = split_ok_error_tuple(term, CALL)?;
    match tag {
        ReplyTag::Ok => {
            let elements = match &mut payload {
                Term::Nil => return Ok(vec![]),
                // A nonempty tail would silently truncate the listing, so
                // an improper outer list is rejected (the per-element
                // charlist decoder applies the same rule to each name).
                Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
                    std::mem::take(elements)
                }
                other => {
                    return Err(FileError::UnexpectedReply {
                        call: CALL,
                        got: describe_term(other),
                    });
                }
            };
            let mut names = Vec::with_capacity(elements.len());
            for elem in elements {
                let name = decode_charlist_filename(elem, CALL)?;
                names.push(name);
            }
            Ok(names)
        }
        ReplyTag::Error => Err(decode_error_reason(payload, CALL)),
    }
}

// ---------------------------------------------------------------------------
// file:read_file_info/1
// ---------------------------------------------------------------------------

/// Parse the reply from `file:read_file_info(Path)`.
///
/// Returns:
/// - `Ok(FileInfo)` when OTP returned `{ok, #file_info{...}}`.
/// - `Err(FileError::Posix { reason })` when OTP returned `{error, posix_atom}`.
/// - `Err(FileError::BadArg { .. })` for `{error, badarg}`.
/// - `Err(FileError::Terminated { .. })` for `{error, terminated}`.
/// - `Err(FileError::SystemLimit { .. })` for `{error, system_limit}`.
/// - `Err(...)` on any shape mismatch.
///
/// On the dist wire `#file_info{}` arrives as a 14-element tuple
/// (the record tag plus 13 fields):
/// `{file_info, Size, Type, Access, Atime, Mtime, Ctime, Mode, Links,
///  MajorDevice, MinorDevice, Inode, Uid, Gid}`.
///
/// Time fields are local-calendar tuples `{{Y,M,D},{H,Mi,S}}` because we
/// call the one-argument form (which defaults to `{time, local}`).
///
/// Reference: `kernel/include/file.hrl`, `kernel/src/file.erl:665-666`.
pub fn parse_read_file_info_reply(term: Term) -> Result<FileInfo, FileError> {
    parse_file_info_reply(term, "file:read_file_info/1")
}

/// Parse a `read_file_info/2` or `read_link_info/2` reply and check the
/// decoded time fields against the representation the request asked for.
///
/// OTP honors the `{time, _}` option (`file.erl`): a `posix` request is
/// answered with epoch-seconds integers and a `local`/`universal`
/// request with calendar tuples. The option-blind [`parse_file_info_reply`]
/// accepts either shape, so a reply in the other representation would
/// silently type-check; this boundary rejects it instead.
///
/// The shared sans-I/O codec keeps its option-blind signature (the
/// borrowed [`crate::file::calls`] descriptors decode replies without
/// seeing the request); only the four option-aware client wrappers route
/// through here.
#[cfg(any(feature = "blocking", feature = "tokio"))]
pub(crate) fn parse_file_info_reply_matching_format(
    term: Term,
    call: &'static str,
    time_format: FileTimeFormat,
) -> Result<FileInfo, FileError> {
    let info = parse_file_info_reply(term, call)?;
    let expect_posix = matches!(time_format, FileTimeFormat::Posix);
    let times = [
        info.atime.as_ref(),
        info.mtime.as_ref(),
        info.ctime.as_ref(),
    ];
    let offending = times
        .into_iter()
        .flatten()
        .find(|t| matches!(t, FileTime::Posix { .. }) != expect_posix);
    if let Some(offending) = offending {
        // Describe the observed wire shape: an epoch-seconds integer for
        // a Posix time, the outer 2-tuple of a calendar datetime.
        let got = match offending {
            FileTime::Posix { seconds } => TermDescription::Integer(*seconds),
            FileTime::Calendar { .. } => TermDescription::Tuple(2),
        };
        return Err(FileError::WrongFieldType {
            field: "atime/mtime/ctime",
            call,
            got,
        });
    }
    Ok(info)
}

/// Parse a `file:read_file_info/1,2` or `file:read_link_info/1,2` reply.
///
/// The caller supplies the exact RPC label so typed errors identify the
/// arity that produced the reply.
pub fn parse_file_info_reply(mut term: Term, call: &'static str) -> Result<FileInfo, FileError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(FileError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let (tag, payload) = split_ok_error_tuple(term, call)?;
    match tag {
        ReplyTag::Ok => decode_file_info_tuple(payload, call),
        ReplyTag::Error => Err(decode_error_reason(payload, call)),
    }
}

/// Parse `file:read_link/1` as a UTF-8 Rust string.
///
/// OTP's non-`_all` form returns a charlist and reports `einval` when the
/// target cannot be translated under the peer's filename encoding.
pub fn parse_read_link_reply(mut term: Term) -> Result<String, FileError> {
    const CALL: &str = "file:read_link/1";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(FileError::BadRpc {
            call: CALL,
            reason: Box::new(reason),
        });
    }
    let (tag, payload) = split_ok_error_tuple(term, CALL)?;
    match tag {
        ReplyTag::Ok => decode_charlist_filename(payload, CALL),
        ReplyTag::Error => Err(decode_error_reason(payload, CALL)),
    }
}

/// Parse the bare `ok | {error, Reason}` reply shared by file mutations.
pub fn parse_mutation_reply(mut term: Term, call: &'static str) -> Result<(), FileError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(FileError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    if matches!(&term, Term::Atom(atom) if atom.as_str() == "ok") {
        return Ok(());
    }
    match split_ok_error_tuple(term, call) {
        Ok((ReplyTag::Error, reason)) => Err(decode_error_reason(reason, call)),
        Ok((ReplyTag::Ok, _)) => Err(FileError::UnexpectedReply {
            call,
            got: erly_etf::TermDescription::Tuple(2),
        }),
        Err(error) => Err(error),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

enum ReplyTag {
    Ok,
    Error,
}

/// Split a `{ok, Payload} | {error, Payload}` tuple.
///
/// Errors for anything that isn't a 2-element tuple tagged `ok` or `error`.
fn split_ok_error_tuple(mut term: Term, call: &'static str) -> Result<(ReplyTag, Term), FileError> {
    match &mut term {
        Term::Tuple(fields) if fields.len() == 2 => {
            let payload = fields.pop().expect("two tuple fields");
            let tag = fields.pop().expect("two tuple fields");
            let reply_tag = match &tag {
                Term::Atom(atom) if atom.as_str() == "ok" => ReplyTag::Ok,
                Term::Atom(atom) if atom.as_str() == "error" => ReplyTag::Error,
                _ => {
                    return Err(FileError::UnexpectedReply {
                        call,
                        got: describe_term(&tag),
                    });
                }
            };
            Ok((reply_tag, payload))
        }
        _ => Err(FileError::UnexpectedReply {
            call,
            got: describe_term(&term),
        }),
    }
}

/// Decode the `Reason` side of `{error, Reason}` into the appropriate
/// `FileError` variant.
///
/// OTP's `file` module returns (`file.erl:1073`):
/// - `badarg` -- decoded into [`FileError::BadArg`].
/// - `terminated` -- decoded into [`FileError::Terminated`].
/// - `system_limit` -- decoded into [`FileError::SystemLimit`].
/// - posix atoms (`enoent`, `eacces`, ...) -- decoded into a typed
///   [`PosixError`] variant and wrapped in [`FileError::Posix`].
/// - `{no_translation, Filename}` from `list_dir/1` when filename
///   encoding mismatches the VM's filename mode (`file.erl:1041`) --
///   decoded into [`FileError::NoTranslation`] with the latin-1
///   filename bytes preserved.
/// - any other shape -- surfaced as [`FileError::UnexpectedErrorReason`]
///   with the raw `TermDescription` for diagnosis.
///
/// The function always returns `Err`; the caller propagates with `?`.
fn decode_error_reason(mut reason: Term, call: &'static str) -> FileError {
    if let Term::Atom(atom) = &reason {
        return match atom.as_str() {
            "badarg" => FileError::BadArg { call },
            "terminated" => FileError::Terminated { call },
            "system_limit" => FileError::SystemLimit { call },
            _ => FileError::Posix {
                call,
                reason: PosixError::from_atom_str(atom.as_str()),
            },
        };
    }
    if matches!(
        &reason,
        Term::Tuple(fields)
            if fields.len() == 2
                && matches!(&fields[0], Term::Atom(tag) if tag.as_str() == "no_translation")
                && matches!(&fields[1], Term::Binary(_))
    ) {
        let Term::Tuple(fields) = &mut reason else {
            unreachable!("validated no_translation tuple");
        };
        let Term::Binary(filename) = &mut fields[1] else {
            unreachable!("validated no_translation binary filename");
        };
        return FileError::NoTranslation {
            call,
            filename: std::mem::take(filename),
        };
    }
    FileError::UnexpectedErrorReason {
        call,
        got: describe_term(&reason),
    }
}

/// Decode one filename element from `list_dir` as a charlist to a `String`.
///
/// OTP's `list_dir/1` returns filenames as charlists (lists of codepoint
/// integers) in default mode. Each element must be a non-negative integer
/// forming a valid Unicode scalar value.
fn decode_charlist_filename(elem: Term, call: &'static str) -> Result<String, FileError> {
    let elements = match &elem {
        Term::Nil => return Ok(String::new()),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements,
        Term::List { elements, .. } => {
            // Improper charlist: tail is not Nil.  Reject rather than
            // silently decoding the proper prefix.
            return Err(FileError::InvalidFilename {
                call,
                got: erly_etf::TermDescription::List {
                    length: elements.len(),
                },
            });
        }
        // `list_dir` can also return binaries when +fnu is active. Surfaced
        // as InvalidFilename rather than silently converting.
        other => {
            return Err(FileError::InvalidFilename {
                call,
                got: describe_term(other),
            });
        }
    };
    let mut s = String::with_capacity(elements.len());
    for codepoint_term in elements {
        let n = match codepoint_term {
            Term::SmallInteger(n) => u32::from(*n),
            Term::Integer(n) if *n >= 0 => *n as u32,
            other => {
                return Err(FileError::InvalidFilename {
                    call,
                    got: describe_term(other),
                });
            }
        };
        let ch = char::from_u32(n).ok_or(FileError::InvalidFilename {
            call,
            got: erly_etf::TermDescription::OtherShape,
        })?;
        s.push(ch);
    }
    Ok(s)
}

/// Decode the `#file_info{}` record tuple.
///
/// Wire shape (14 elements):
/// `{file_info, Size, Type, Access, Atime, Mtime, Ctime, Mode, Links,
///  MajorDevice, MinorDevice, Inode, Uid, Gid}`.
///
/// Element indices (0-based):
///   0: atom `file_info`
///   1: Size (non_neg_integer)
///   2: Type (atom)
///   3: Access (atom)
///   4: Atime ({{Y,M,D},{H,Mi,S}})
///   5: Mtime ({{Y,M,D},{H,Mi,S}})
///   6: Ctime ({{Y,M,D},{H,Mi,S}})
///   7: Mode (non_neg_integer)
///   8: Links (non_neg_integer)
///   9: MajorDevice (non_neg_integer)
///  10: MinorDevice (non_neg_integer)
///  11: Inode (non_neg_integer)
///  12: Uid (non_neg_integer)
///  13: Gid (non_neg_integer)
fn decode_file_info_tuple(mut term: Term, call: &'static str) -> Result<FileInfo, FileError> {
    let fields = match &mut term {
        Term::Tuple(f) if f.len() == 14 => std::mem::take(f),
        _ => {
            return Err(FileError::MalformedFileInfo {
                call,
                got: describe_term(&term),
            });
        }
    };

    // fields[0] must be atom `file_info`
    match &fields[0] {
        Term::Atom(a) if a.as_str() == "file_info" => {}
        other => {
            return Err(FileError::MalformedFileInfo {
                call,
                got: describe_term(other),
            });
        }
    }

    let size = decode_optional(&fields[1], |term| require_u64(term, "size", call))?;
    let file_type = decode_optional(&fields[2], |term| decode_file_type(term, call))?;
    let access = decode_optional(&fields[3], |term| decode_access(term, call))?;
    let atime = decode_optional(&fields[4], |term| decode_file_time(term, "atime", call))?;
    let mtime = decode_optional(&fields[5], |term| decode_file_time(term, "mtime", call))?;
    let ctime = decode_optional(&fields[6], |term| decode_file_time(term, "ctime", call))?;
    let mode = decode_optional(&fields[7], |term| require_u32(term, "mode", call))?;
    let links = decode_optional(&fields[8], |term| require_u32(term, "links", call))?;
    let major_device = decode_optional(&fields[9], |term| require_u64(term, "major_device", call))?;
    let minor_device =
        decode_optional(&fields[10], |term| require_u64(term, "minor_device", call))?;
    let inode = decode_optional(&fields[11], |term| require_u64(term, "inode", call))?;
    let uid = decode_optional(&fields[12], |term| require_u32(term, "uid", call))?;
    let gid = decode_optional(&fields[13], |term| require_u32(term, "gid", call))?;

    Ok(FileInfo {
        size,
        file_type,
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
    })
}

fn decode_optional<T>(
    term: &Term,
    decode: impl FnOnce(&Term) -> Result<T, FileError>,
) -> Result<Option<T>, FileError> {
    if matches!(term, Term::Atom(atom) if atom.as_str() == "undefined") {
        Ok(None)
    } else {
        decode(term).map(Some)
    }
}

/// Decode the `type` field atom to `FileType`.
///
/// Known OTP atoms: `device | directory | other | regular | symlink`.
/// Unknown atoms are preserved as `FileType::Unknown(atom)` for
/// forward-compatibility (not an error).
///
/// Reference: `kernel/include/file.hrl:29-30`.
fn decode_file_type(t: &Term, call: &'static str) -> Result<FileType, FileError> {
    match t {
        Term::Atom(a) => Ok(match a.as_str() {
            "device" => FileType::Device,
            "directory" => FileType::Directory,
            "other" => FileType::Other,
            "regular" => FileType::Regular,
            "symlink" => FileType::Symlink,
            unknown => FileType::Unknown(unknown.to_owned()),
        }),
        other => Err(FileError::WrongFieldType {
            field: "type",
            call,
            got: describe_term(other),
        }),
    }
}

/// Decode the `access` field atom to `Access`.
///
/// Known OTP atoms: `read | write | read_write | none`.
/// Unknown atoms surface as `WrongFieldType` because the access mode is a
/// closed set in the kernel ABI -- unlike file type, there's no plausible
/// forward extension that we should pass through silently.
///
/// Reference: `kernel/include/file.hrl:31`.
fn decode_access(t: &Term, call: &'static str) -> Result<Access, FileError> {
    match t {
        Term::Atom(a) => match a.as_str() {
            "read" => Ok(Access::Read),
            "write" => Ok(Access::Write),
            "read_write" => Ok(Access::ReadWrite),
            "none" => Ok(Access::None),
            other => Err(FileError::WrongFieldType {
                field: "access",
                call,
                got: erly_etf::TermDescription::Atom(other.to_owned()),
            }),
        },
        other => Err(FileError::WrongFieldType {
            field: "access",
            call,
            got: describe_term(other),
        }),
    }
}

/// Decode a time field from either a calendar tuple `{{Y,M,D},{H,Mi,S}}`
/// or a POSIX epoch-seconds integer.
///
/// OTP's `read_file_info/1` (one-argument form) uses the `local` time option
/// by default and returns time as calendar `datetime()` tuples. The two-
/// argument form with `{time, posix}` returns signed epoch seconds
/// (negative before 1970-01-01).
///
/// Calendar fields must lie in the `calendar:datetime()` domains (month
/// 1-12, day 1-31, hour 0-23, minute 0-59, second 0-59 per
/// `calendar.erl:170-176`), with second 60 additionally tolerated for
/// platforms that report leap seconds (the documented
/// [`FileTime::Calendar`] range, which is wider than OTP's `calendar`
/// domain). Any other out-of-domain value is `WrongFieldType` even though
/// its integer width fits.
///
/// Reference: `kernel/include/file.hrl:32-43`.
fn decode_file_time(
    t: &Term,
    field: &'static str,
    call: &'static str,
) -> Result<FileTime, FileError> {
    // POSIX integer: OTP uses enif_make_int64 for file time fields
    // (prim_file_nif.c:996-1016), clamped to EFILE_MIN_FILETIME
    // (-2145916800) and EFILE_MAX_FILETIME (253402300799). Values that
    // exceed i32::MAX (timestamps from 2038-01-19 onwards) encode as
    // SMALL_BIG_EXT over the distribution wire. term_to_i64 handles all
    // three integer wire shapes, including fitting Term::BigInt values.
    if let Some(seconds) = term_to_i64(t) {
        return Ok(FileTime::Posix { seconds });
    }
    // term_to_i64 returned None: the term is either a non-integer shape
    // (fall through to the calendar-tuple branch below) or a BigInt whose
    // magnitude does not fit in i64 (surface WrongFieldType -- OTP's
    // EFILE_MAX_FILETIME fits comfortably in i64; an out-of-range BigInt
    // is a malformed reply).
    if matches!(t, Term::BigInt(_)) {
        return Err(FileError::WrongFieldType {
            field,
            call,
            got: describe_term(t),
        });
    }

    // Calendar tuple: {{Y, M, D}, {H, Mi, S}}
    let outer = match t {
        Term::Tuple(f) if f.len() == 2 => f,
        other => {
            return Err(FileError::WrongFieldType {
                field,
                call,
                got: describe_term(other),
            });
        }
    };

    let date_fields = match &outer[0] {
        Term::Tuple(f) if f.len() == 3 => f,
        other => {
            return Err(FileError::WrongFieldType {
                field,
                call,
                got: describe_term(other),
            });
        }
    };

    let time_fields = match &outer[1] {
        Term::Tuple(f) if f.len() == 3 => f,
        other => {
            return Err(FileError::WrongFieldType {
                field,
                call,
                got: describe_term(other),
            });
        }
    };

    let year = require_u16(&date_fields[0], field, call)?;
    let month = require_u8(&date_fields[1], field, call)?;
    let day = require_u8(&date_fields[2], field, call)?;
    let hour = require_u8(&time_fields[0], field, call)?;
    let minute = require_u8(&time_fields[1], field, call)?;
    let second = require_u8(&time_fields[2], field, call)?;

    // Calendar domains per `calendar:datetime()` (`calendar.erl:170-176`:
    // month 1-12, day 1-31, hour 0-23, minute 0-59, second 0-59), with
    // second 60 additionally tolerated for platforms that report leap
    // seconds, matching the `FileTime::Calendar` contract's documented
    // range. Integer-width checks above cannot catch an out-of-domain
    // value; publishing one would violate the typed value's documented
    // ranges.
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return Err(FileError::WrongFieldType {
            field,
            call,
            got: describe_term(t),
        });
    }

    Ok(FileTime::Calendar {
        year,
        month,
        day,
        hour,
        minute,
        second,
    })
}

fn require_u64(t: &Term, field: &'static str, call: &'static str) -> Result<u64, FileError> {
    term_to_u64(t).ok_or_else(|| FileError::WrongFieldType {
        field,
        call,
        got: describe_term(t),
    })
}

fn require_u32(t: &Term, field: &'static str, call: &'static str) -> Result<u32, FileError> {
    let n = term_to_u64(t).ok_or_else(|| FileError::WrongFieldType {
        field,
        call,
        got: describe_term(t),
    })?;
    u32::try_from(n).map_err(|_| FileError::WrongFieldType {
        field,
        call,
        got: describe_term(t),
    })
}

fn require_u16(t: &Term, field: &'static str, call: &'static str) -> Result<u16, FileError> {
    let n = term_to_u64(t).ok_or_else(|| FileError::WrongFieldType {
        field,
        call,
        got: describe_term(t),
    })?;
    u16::try_from(n).map_err(|_| FileError::WrongFieldType {
        field,
        call,
        got: describe_term(t),
    })
}

fn require_u8(t: &Term, field: &'static str, call: &'static str) -> Result<u8, FileError> {
    let n = term_to_u64(t).ok_or_else(|| FileError::WrongFieldType {
        field,
        call,
        got: describe_term(t),
    })?;
    u8::try_from(n).map_err(|_| FileError::WrongFieldType {
        field,
        call,
        got: describe_term(t),
    })
}
