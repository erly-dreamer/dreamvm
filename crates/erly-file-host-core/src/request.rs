//! Decode `envelope.request` into a typed [`FileRequest`].
//!
//! The request set is dispatched by the leading atom of the tuple
//! (or a bare atom for `get_cwd`), matching `file_server_2`'s
//! `handle_call/3` clauses in `kernel/src/file_server.erl`.
//!
//! Path arguments accept both `Term::Binary` (UTF-8 bytes) and charlists
//! (proper lists of non-negative codepoint integers), the two shapes an OTP
//! peer might send over the distribution wire.

use std::path::PathBuf;

use erly_etf::{Term, term_to_i64, term_to_u64};
use erly_file::FileTimeFormat;

use crate::device::OpenModes;

// ---------------------------------------------------------------------------
// TimeOption
// ---------------------------------------------------------------------------

/// The resolved `{time, T}` option for a `read_file_info` / `read_link_info`
/// request, as decoded from the request's `Opts` proplist.
///
/// OTP's `prim_file:read_info_1/3` runs the stat (`read_info_nif`) FIRST and
/// only then calls `adjust_times(FileInfo, TimeType)`. An unrecognised time
/// atom makes `adjust_times` raise a function-clause error, which
/// `read_info_1`'s `catch error:_ -> {error, badarg}` converts into a
/// `{error, badarg}` reply -- but only if the stat itself succeeded. So a
/// bad time atom on a nonexistent path still surfaces `{error, enoent}`,
/// not `{error, badarg}`.
///
/// We therefore decode the bad-atom case to [`TimeOption::Badarg`] rather
/// than rejecting the whole request: the request is well-formed at the
/// `file_server` layer (it matches `{read_file_info, Name, Opts}`), and the
/// host must still stat the path before deciding between the filesystem
/// error and `badarg`. Coercing an unknown atom to `Local` would be the
/// coerce-on-malformed antipattern (silent fabrication); `Badarg` preserves
/// the failure faithfully.
///
/// Reference: `erts/preloaded/src/prim_file.erl` `read_info_1/3`
/// (lines 657-668) and `adjust_times/2` (lines 684-692).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeOption {
    /// A recognised `{time, posix | universal | local}` (or the default
    /// `local` when no `{time, _}` entry is present).
    Format(FileTimeFormat),
    /// An unrecognised `{time, Atom}` (e.g. `{time, bogus}`). The host stats
    /// the path, then -- if the stat succeeded -- replies `{error, badarg}`,
    /// matching OTP's `adjust_times` clause-error path.
    Badarg,
}

// ---------------------------------------------------------------------------
// WriteFileInfo arguments
// ---------------------------------------------------------------------------

/// A single `atime` / `mtime` / `ctime` value decoded from an inbound
/// `#file_info{}` record for `write_file_info`, before the calendar-to-POSIX
/// conversion the host performs at apply time.
///
/// OTP's `prim_file:to_posix_seconds/2` accepts a bare integer only under
/// `{time, posix}` and a `{{Y,Mo,D},{H,Mi,S}}` calendar tuple only under
/// `{time, local}` / `{time, universal}`; any other pairing raises a
/// clause error that `write_file_info_1`'s `catch` turns into
/// `{error, badarg}`. The decoder therefore only ever produces a variant that
/// is *valid for the resolved time type* -- an integer under a non-`posix`
/// time type (or a calendar tuple under `posix`, or an out-of-range calendar
/// field) makes the whole record decode to `None` (badarg). See
/// [`decode_request`].
///
/// Reference: `erts/preloaded/src/prim_file.erl` `to_posix_seconds/2`
/// and `file_info_convert_{a,m,c}time/2,3`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawFileTime {
    /// The `undefined` atom -- "leave unchanged"; the host substitutes a
    /// default at apply time (atime -> now, mtime -> atime, ctime -> mtime).
    Undefined,
    /// A POSIX epoch-seconds integer (only under `{time, posix}`).
    Posix(i64),
    /// A `{{Y,Mo,D},{H,Mi,S}}` calendar tuple (only under `{time, local}` /
    /// `{time, universal}`). Fields are range-validated at decode.
    Calendar {
        /// Year (e.g. 2024).
        year: i64,
        /// Month (1-12).
        month: i64,
        /// Day (1-31).
        day: i64,
        /// Hour (0-23).
        hour: i64,
        /// Minute (0-59).
        minute: i64,
        /// Second (0-60; 60 accommodates a reported leap second).
        second: i64,
    },
}

/// A decoded, apply-ready `write_file_info` payload.
///
/// Produced by [`decode_request`] from a `{write_file_info, Name, Info}` /
/// `{write_file_info, Name, Info, Opts}` request whose `Info` is a well-formed
/// `#file_info{}` record and whose fields are valid for the resolved time type.
/// A malformed record, a non-integer `mode`/`uid`/`gid`, an unknown `{time, _}`
/// atom, or a time value whose shape does not match the time type all decode to
/// `None` instead (OTP's `{error, badarg}`).
///
/// Only the fields `write_file_info` actually applies are retained: `mode`
/// (chmod), `uid`/`gid` (chown), and `atime`/`mtime`/`ctime` (utime). The
/// remaining `#file_info{}` fields (`size`, `type`, `access`, `links`,
/// `major_device`, `minor_device`, `inode`) are ignored, exactly as OTP's
/// `write_file_info_1/3` ignores them.
///
/// Reference: `erts/preloaded/src/prim_file.erl` `write_file_info_1/3`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteFileInfoArgs {
    /// The resolved `{time, T}` option (default `Local`), governing how a
    /// calendar tuple is interpreted at apply time.
    pub time_type: FileTimeFormat,
    /// New permission bits (`chmod`), or `None` for `undefined` (unchanged).
    pub mode: Option<u32>,
    /// New owner uid (`chown`), or `None` for `undefined` (unchanged).
    pub uid: Option<u32>,
    /// New owner gid (`chown`), or `None` for `undefined` (unchanged).
    pub gid: Option<u32>,
    /// Access time.
    pub atime: RawFileTime,
    /// Modification time.
    pub mtime: RawFileTime,
    /// Status-change / creation time. Retained for decode fidelity but not
    /// settable via `utime(2)` on Unix (OTP's `efile_set_time` also drops it).
    pub ctime: RawFileTime,
}

// ---------------------------------------------------------------------------
// FileRequest
// ---------------------------------------------------------------------------

/// A decoded `file_server_2` / `prim_file` request.
///
/// Discriminated by the leading atom of the request tuple (or a bare atom
/// for `get_cwd`). Reference: `kernel/src/file_server.erl` `handle_call/3`.
#[derive(Debug)]
pub enum FileRequest {
    // --- Streaming device surface ---
    /// `{open, Name, ModeList}` -- open a file and return a `file_io_server`
    /// device pid that serves the `io_request` / `file_request` protocol.
    ///
    /// OTP's `file_server_2` answers `{open, Name, ModeList}` by spawning a
    /// `file_io_server` process owned by the caller and replying
    /// `{ok, DevicePid}` (or `{error, Reason}`); the caller then drives
    /// `file:read_line/1`, `file:read/2`, etc. against that pid. This is the
    /// device that unblocks `file:open/2`, `file:path_consult/2`,
    /// `file:consult/1`, and `net_adm:host_file/0`.
    ///
    /// Reference: `kernel/src/file_server.erl` `handle_call({open, ...})`
    /// (line 101) and `kernel/src/file_io_server.erl` `do_start/4`.
    Open {
        /// The path to open (sandbox-resolved by the host).
        path: PathBuf,
        /// The parsed mode list (`read` / `write` / `binary` / encoding / ...).
        modes: OpenModes,
    },
    // --- Read surface ---
    /// `{read_file, Name}` -- read the whole file.
    ReadFile(PathBuf),
    /// `{read_file_info, Name}` / `{read_file_info, Name, Opts}` -- stat
    /// (follows symlinks).
    ///
    /// The [`TimeOption`] is decoded from the `Opts` proplist's `{time, T}`
    /// entry; the 2-arg form and a missing `{time, _}` both default to
    /// `Local` (matching OTP's `proplist_get_value(time, Opts, local)`).
    ReadFileInfo {
        /// The path to stat.
        path: PathBuf,
        /// The resolved `{time, T}` option (or `Badarg` for an unknown atom).
        time: TimeOption,
    },
    /// `{read_link_info, Name}` / `{read_link_info, Name, Opts}` -- lstat
    /// (does not follow symlinks).
    ///
    /// The [`TimeOption`] is decoded as for [`FileRequest::ReadFileInfo`].
    ReadLinkInfo {
        /// The path to lstat.
        path: PathBuf,
        /// The resolved `{time, T}` option (or `Badarg` for an unknown atom).
        time: TimeOption,
    },
    /// `{read_link, Name}` -- read symlink target; undecodable target -> `{error, einval}`.
    ///
    /// Reference: `erts/preloaded/src/prim_file.erl` `read_link_1/2`
    /// with `AcceptRawNames=false` -> `translate_raw_name/1`.
    ReadLink(PathBuf),
    /// `{read_link_all, Name}` -- read symlink target; undecodable target -> `{ok, Binary}`.
    ///
    /// Reference: `erts/preloaded/src/prim_file.erl` `read_link_1/2`
    /// with `AcceptRawNames=true`.
    ReadLinkAll(PathBuf),
    /// `{list_dir, Name}` -- list directory entries; undecodable names are SKIPPED.
    ///
    /// Reference: `erts/preloaded/src/prim_file.erl` `list_dir_1/2`
    /// with `SkipInvalid=true` -> `list_dir_convert/2`.
    ListDir(PathBuf),
    /// `{list_dir_all, Name}` -- list directory entries; undecodable names returned as binaries.
    ///
    /// Reference: `erts/preloaded/src/prim_file.erl` `list_dir_1/2`
    /// with `SkipInvalid=false`.
    ListDirAll(PathBuf),
    /// `get_cwd` (bare atom) / `{get_cwd}` -- return the effective root.
    GetCwd,
    // --- Write surface (only served when !config.read_only) ---
    /// `{write_file, Name, Bin}` -- create or overwrite a file.
    WriteFile {
        /// Target path.
        path: PathBuf,
        /// File contents.
        data: Vec<u8>,
    },
    /// `{make_dir, Name}` -- create a directory (non-recursive).
    MakeDir(PathBuf),
    /// `{del_dir, Name}` -- remove an empty directory.
    DelDir(PathBuf),
    /// `{delete, Name}` -- remove a file.
    Delete(PathBuf),
    /// `{rename, From, To}` -- rename / move a file.
    Rename {
        /// Source path.
        from: PathBuf,
        /// Destination path.
        to: PathBuf,
    },
    /// `{make_symlink, Existing, New}` -- create a symbolic link.
    MakeSymlink {
        /// The existing target the symlink points to.
        existing: PathBuf,
        /// The path of the new symlink.
        new: PathBuf,
    },
    /// `{make_link, Existing, New}` -- create a hard link.
    MakeLink {
        /// The existing file.
        existing: PathBuf,
        /// The path of the new hard link.
        new: PathBuf,
    },
    /// `{set_cwd, Name}` -- recognised but answered `{error, enotsup}`
    /// (deferred). A faithful `set_cwd` needs a cwd distinct from the
    /// immovable sandbox root; the rebind-the-root shortcut narrows the
    /// sandbox irreversibly. The path arg is not decoded. See `host.rs`.
    SetCwd,
    /// `{write_file_info, Name, Info}` / `{write_file_info, Name, Info, Opts}` --
    /// set file metadata (`mode`/`uid`/`gid`/`atime`/`mtime`).
    ///
    /// `info` is `Some(args)` when `Info` is a well-formed `#file_info{}`
    /// record whose fields are valid for the resolved `{time, T}` option, and
    /// `None` when it is not -- a malformed record, a non-integer
    /// `mode`/`uid`/`gid`, an unknown `{time, _}` atom, or a time value whose
    /// shape does not match the time type. The host answers `None` with
    /// `{error, badarg}`, matching OTP's `write_file_info_1/3` `catch`.
    ///
    /// Reference: `kernel/src/file_server.erl` `handle_call({write_file_info,
    /// ...})` and `erts/preloaded/src/prim_file.erl` `write_file_info_1/3`.
    WriteFileInfo {
        /// The target path (sandbox-resolved by the host).
        path: PathBuf,
        /// The decoded record, or `None` for a badarg-shaped request.
        info: Option<WriteFileInfoArgs>,
    },
    /// `{altname, Name}` -- Windows 8.3 short name. Not implemented on
    /// non-Windows platforms; the host replies `{error, enotsup}`, faithfully
    /// matching OTP's `prim_file:altname/1` behaviour on Linux (see
    /// `unix_prim_file.c` `efile_altname`).
    Altname,
}

// ---------------------------------------------------------------------------
// Decoder
// ---------------------------------------------------------------------------

/// Decode `envelope.request` into a typed `FileRequest`.
///
/// Returns `None` for any unrecognised shape. The host treats `None` as
/// "unrecognised request" and sends NO reply, matching OTP's
/// `file_server_2` catch-all (`{noreply, State}`).
pub fn decode_request(request: &Term) -> Option<FileRequest> {
    match request {
        // Bare atom: `get_cwd`.
        Term::Atom(a) if a.as_str() == "get_cwd" => return Some(FileRequest::GetCwd),

        Term::Tuple(fields) if !fields.is_empty() => {
            // Dispatch on the leading atom.
            let op = match &fields[0] {
                Term::Atom(a) => a.as_str(),
                _ => return None,
            };
            match op {
                // --- Streaming device surface ---
                // `{open, Name, ModeList}` -- OTP's file_server.erl matches
                // `{open, Name, ModeList} when is_list(ModeList)` (line 101)
                // and spawns a file_io_server; a non-list `Mode` falls to the
                // `{open, _Name, _Mode}` clause -> `{error, einval}` (line 105).
                // We decode the modes here; `OpenModes::parse` carries the
                // einval / badarg outcome so the host replies faithfully.
                "open" if fields.len() == 3 => {
                    let path = decode_path(&fields[1])?;
                    let modes = OpenModes::parse(&fields[2]);
                    return Some(FileRequest::Open { path, modes });
                }
                // --- Read surface ---
                "read_file" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::ReadFile(path));
                }
                "read_file_info" if fields.len() == 2 || fields.len() == 3 => {
                    let path = decode_path(&fields[1])?;
                    let time = decode_time_option(fields.get(2));
                    return Some(FileRequest::ReadFileInfo { path, time });
                }
                "read_link_info" if fields.len() == 2 || fields.len() == 3 => {
                    let path = decode_path(&fields[1])?;
                    let time = decode_time_option(fields.get(2));
                    return Some(FileRequest::ReadLinkInfo { path, time });
                }
                "read_link" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::ReadLink(path));
                }
                "read_link_all" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::ReadLinkAll(path));
                }
                "list_dir" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::ListDir(path));
                }
                "list_dir_all" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::ListDirAll(path));
                }
                "get_cwd" if fields.len() == 1 => {
                    return Some(FileRequest::GetCwd);
                }
                // --- Write surface ---
                "write_file" if fields.len() == 3 => {
                    let path = decode_path(&fields[1])?;
                    // The data argument is always Term::Binary: file:write_file/2
                    // binarises the iodata before dispatch (unlike path args,
                    // which also accept charlists).
                    let data = match &fields[2] {
                        Term::Binary(b) => b.clone(),
                        _ => return None,
                    };
                    return Some(FileRequest::WriteFile { path, data });
                }
                "make_dir" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::MakeDir(path));
                }
                "del_dir" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::DelDir(path));
                }
                "delete" if fields.len() == 2 => {
                    let path = decode_path(&fields[1])?;
                    return Some(FileRequest::Delete(path));
                }
                "rename" if fields.len() == 3 => {
                    let from = decode_path(&fields[1])?;
                    let to = decode_path(&fields[2])?;
                    return Some(FileRequest::Rename { from, to });
                }
                "make_symlink" if fields.len() == 3 => {
                    let existing = decode_path(&fields[1])?;
                    let new = decode_path(&fields[2])?;
                    return Some(FileRequest::MakeSymlink { existing, new });
                }
                "make_link" if fields.len() == 3 => {
                    let existing = decode_path(&fields[1])?;
                    let new = decode_path(&fields[2])?;
                    return Some(FileRequest::MakeLink { existing, new });
                }
                "set_cwd" if fields.len() == 2 => {
                    // Path not decoded -- set_cwd is answered `enotsup` (deferred).
                    return Some(FileRequest::SetCwd);
                }
                // write_file_info: arity 3 ({write_file_info, Name, Info}) or
                // arity 4 ({write_file_info, Name, Info, Opts}). The `#file_info{}`
                // record is decoded here; a shape OTP would reject decodes to
                // `info: None` (badarg), which the host answers `{error, badarg}`.
                "write_file_info" if fields.len() == 3 || fields.len() == 4 => {
                    let path = decode_path(&fields[1])?;
                    let info = decode_write_file_info(&fields[2], fields.get(3));
                    return Some(FileRequest::WriteFileInfo { path, info });
                }
                // altname: arity 2 ({altname, Name}).
                // Faithfully returns {error, enotsup} on non-Windows, matching
                // OTP's unix_prim_file.c `efile_altname` (unconditional enotsup
                // on Linux). The payload is not decoded.
                "altname" if fields.len() == 2 => {
                    return Some(FileRequest::Altname);
                }
                _ => {}
            }
        }
        _ => {}
    }
    None
}

/// Resolve the `{time, T}` option from a `read_file_info` / `read_link_info`
/// request's optional `Opts` argument.
///
/// Mirrors OTP `prim_file:read_file_info/1,2`:
/// `read_file_info(Name)` -> `local`;
/// `read_file_info(Name, Opts)` -> `proplist_get_value(time, Opts, local)`.
/// So a missing `Opts` (2-arg form), an `Opts` with no `{time, _}` entry, and
/// `{time, local}` all resolve to [`FileTimeFormat::Local`].
///
/// `{time, posix}` and `{time, universal}` map to the respective formats. An
/// unrecognised `{time, Atom}` resolves to [`TimeOption::Badarg`] (faithful to
/// `adjust_times`'s clause error -> `{error, badarg}`), NOT silently to local.
/// Other (non-`time`) proplist entries are ignored, matching
/// `proplist_get_value`.
///
/// `proplist_get_value` returns the FIRST matching key's value; we mirror that
/// by scanning front-to-back and taking the first `{time, _}` tuple.
///
/// Reference: `erts/preloaded/src/prim_file.erl` `read_file_info/1,2`
/// (lines 647-650) and `proplists:get_value/3` semantics.
fn decode_time_option(opts: Option<&Term>) -> TimeOption {
    let Some(opts) = opts else {
        // 2-arg form: no Opts -> default local.
        return TimeOption::Format(FileTimeFormat::Local);
    };
    // Walk the proplist for the first `{time, Atom}` entry. The Opts term is
    // a (possibly improper, possibly non-list) value; only proper-list
    // `{time, _}` tuples count. Anything else falls through to the default.
    if let Term::List { elements, .. } = opts {
        for entry in elements {
            if let Term::Tuple(pair) = entry
                && pair.len() == 2
                && let Term::Atom(key) = &pair[0]
                && key.as_str() == "time"
            {
                return match &pair[1] {
                    Term::Atom(v) => match v.as_str() {
                        "local" => TimeOption::Format(FileTimeFormat::Local),
                        "universal" => TimeOption::Format(FileTimeFormat::Universal),
                        "posix" => TimeOption::Format(FileTimeFormat::Posix),
                        // Unknown time atom: faithful badarg, not coerced.
                        _ => TimeOption::Badarg,
                    },
                    // `{time, NonAtom}` (e.g. an integer): adjust_times would
                    // also clause-error on a non-atom TimeType -> badarg.
                    _ => TimeOption::Badarg,
                };
            }
        }
    }
    // No `{time, _}` entry (or Opts not a list): default local.
    TimeOption::Format(FileTimeFormat::Local)
}

/// Decode a `{write_file_info, ...}` payload into apply-ready
/// [`WriteFileInfoArgs`], or `None` for any shape OTP's `write_file_info_1/3`
/// would answer `{error, badarg}`.
///
/// `None` is produced when:
/// - the `{time, _}` option is an unrecognised atom (OTP's `to_posix_seconds`
///   / `file_info_convert_*` have no clause for it -> clause error -> badarg,
///   regardless of whether any time field is actually set);
/// - `Info` is not a 14-element tuple headed by the `file_info` atom (the
///   record destructure in `write_file_info_1/3` fails);
/// - `mode`, `uid`, or `gid` is present but not a non-negative integer that
///   fits its C type (the `set_permissions` / `set_owner` NIF raises badarg);
/// - a time field's shape does not match the time type (integer under a
///   non-`posix` time type, or calendar tuple under `posix`), or a calendar
///   field is out of range.
///
/// Reference: `erts/preloaded/src/prim_file.erl` `write_file_info_1/3`.
fn decode_write_file_info(info: &Term, opts: Option<&Term>) -> Option<WriteFileInfoArgs> {
    // Resolve the time type first: an unknown atom is badarg on its own.
    let time_type = resolve_write_time_type(opts)?;

    // `Info` must be a 14-element tuple headed by the `file_info` atom (the
    // record tag + 13 fields; see erly-file `file.hrl` ordering).
    let Term::Tuple(f) = info else {
        return None;
    };
    if f.len() != 14 || !matches!(&f[0], Term::Atom(a) if a.as_str() == "file_info") {
        return None;
    }

    // Field positions (record tag at index 0): atime=4, mtime=5, ctime=6,
    // mode=7, uid=12, gid=13. The rest are read-only in `write_file_info`.
    let mode = decode_meta_field(&f[7])?;
    let uid = decode_meta_field(&f[12])?;
    let gid = decode_meta_field(&f[13])?;
    let atime = decode_raw_file_time(&f[4], time_type)?;
    let mtime = decode_raw_file_time(&f[5], time_type)?;
    let ctime = decode_raw_file_time(&f[6], time_type)?;

    Some(WriteFileInfoArgs {
        time_type,
        mode,
        uid,
        gid,
        atime,
        mtime,
        ctime,
    })
}

/// Resolve the `{time, T}` option for `write_file_info`.
///
/// Mirrors OTP `prim_file:write_file_info/2,3`:
/// `write_file_info(Name, Info)` -> `local`;
/// `write_file_info(Name, Info, Opts)` -> `proplist_get_value(time, Opts,
/// local)`. Unlike the read side (where an unknown time atom only errors when
/// a stat succeeds), an unknown time atom here always yields badarg, so this
/// returns `None` for it rather than a coerced default.
///
/// Reference: `erts/preloaded/src/prim_file.erl` `write_file_info/2,3`.
fn resolve_write_time_type(opts: Option<&Term>) -> Option<FileTimeFormat> {
    let Some(opts) = opts else {
        // 3-arg form: no Opts -> default local.
        return Some(FileTimeFormat::Local);
    };
    if let Term::List { elements, .. } = opts {
        for entry in elements {
            if let Term::Tuple(pair) = entry
                && pair.len() == 2
                && let Term::Atom(key) = &pair[0]
                && key.as_str() == "time"
            {
                return match &pair[1] {
                    Term::Atom(v) => match v.as_str() {
                        "local" => Some(FileTimeFormat::Local),
                        "universal" => Some(FileTimeFormat::Universal),
                        "posix" => Some(FileTimeFormat::Posix),
                        // Unknown time atom -> badarg (no `to_posix_seconds` /
                        // `file_info_convert_*` clause matches it).
                        _ => None,
                    },
                    _ => None,
                };
            }
        }
    }
    // No `{time, _}` entry (or Opts not a list): default local.
    Some(FileTimeFormat::Local)
}

/// Decode a `#file_info{}` integer metadata field (`mode` / `uid` / `gid`).
///
/// Returns `Some(None)` for the `undefined` atom ("leave unchanged"),
/// `Some(Some(v))` for a non-negative integer that fits `u32`, and `None` for
/// any other shape (a negative / oversized integer or a non-integer term),
/// which propagates to a `{error, badarg}` reply.
fn decode_meta_field(t: &Term) -> Option<Option<u32>> {
    if matches!(t, Term::Atom(a) if a.as_str() == "undefined") {
        return Some(None);
    }
    let v = term_to_u64(t)?;
    let v = u32::try_from(v).ok()?;
    Some(Some(v))
}

/// Decode a `#file_info{}` time field (`atime` / `mtime` / `ctime`) into a
/// [`RawFileTime`], validating its shape against `time_type`.
///
/// Returns `None` (badarg) when the shape does not match the time type: an
/// integer under a non-`posix` time type, a calendar tuple under `posix`, an
/// out-of-range calendar field, or any other term. This mirrors OTP's
/// `to_posix_seconds/2`, which has clauses only for `(integer, posix)` and
/// `({_,_}, universal | local)`.
fn decode_raw_file_time(t: &Term, time_type: FileTimeFormat) -> Option<RawFileTime> {
    match t {
        Term::Atom(a) if a.as_str() == "undefined" => Some(RawFileTime::Undefined),
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => {
            // An integer time is valid only under `{time, posix}`.
            if time_type != FileTimeFormat::Posix {
                return None;
            }
            Some(RawFileTime::Posix(term_to_i64(t)?))
        }
        Term::Tuple(pair) if pair.len() == 2 => {
            // A calendar tuple is valid only under `{time, local | universal}`.
            if time_type == FileTimeFormat::Posix {
                return None;
            }
            decode_calendar_tuple(&pair[0], &pair[1])
        }
        _ => None,
    }
}

/// Decode a `{{Y,Mo,D},{H,Mi,S}}` calendar tuple, range-validating each field.
///
/// OTP converts the tuple via `calendar`/`erlang:universaltime_to_posixtime`,
/// which raises `badarg` on an invalid date-time; we validate the component
/// ranges up front and return `None` (badarg) on any violation so the host
/// never hands `libc` an out-of-range `struct tm`.
fn decode_calendar_tuple(date: &Term, time: &Term) -> Option<RawFileTime> {
    let (Term::Tuple(d), Term::Tuple(t)) = (date, time) else {
        return None;
    };
    if d.len() != 3 || t.len() != 3 {
        return None;
    }
    let year = term_to_i64(&d[0])?;
    let month = term_to_i64(&d[1])?;
    let day = term_to_i64(&d[2])?;
    let hour = term_to_i64(&t[0])?;
    let minute = term_to_i64(&t[1])?;
    let second = term_to_i64(&t[2])?;
    // Range-validate (leap second 60 permitted, as OTP's calendar accepts).
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    Some(RawFileTime::Calendar {
        year,
        month,
        day,
        hour,
        minute,
        second,
    })
}

/// Decode a path argument from either a `Term::Binary` (UTF-8) or a charlist
/// (proper list of non-negative codepoint integers).
///
/// Returns `None` if the term is neither shape or contains invalid Unicode.
fn decode_path(t: &Term) -> Option<PathBuf> {
    match t {
        Term::Binary(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?;
            Some(PathBuf::from(s))
        }
        Term::Nil => Some(PathBuf::new()),
        Term::List { elements, tail } => {
            // Proper list only (tail must be Nil).
            if !matches!(tail.as_ref(), Term::Nil) {
                return None;
            }
            let mut s = String::with_capacity(elements.len());
            for elem in elements {
                // Accept any non-negative integer shape (SmallInteger,
                // Integer, BigInt) -- BEAM's ETF spec permits BIG_INTEGER_EXT
                // for charlist codepoints even though practical encoders
                // emit SMALL_INTEGER_EXT / INTEGER_EXT for values that fit.
                // Reject anything that does not fit in u32 (covers all
                // codepoints, as Unicode tops out at U+10FFFF).
                let n = u32::try_from(term_to_u64(elem)?).ok()?;
                let ch = char::from_u32(n)?;
                s.push(ch);
            }
            Some(PathBuf::from(s))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::{BigInt, Sign};
    use erly_symbols::Atom;

    fn atom(s: &'static [u8]) -> Term {
        Term::Atom(Atom::from_utf8(s).unwrap())
    }

    fn path_binary(s: &str) -> Term {
        Term::Binary(s.as_bytes().to_vec())
    }

    fn path_charlist(s: &str) -> Term {
        let elements: Vec<Term> = s.chars().map(|c| Term::SmallInteger(c as u8)).collect();
        if elements.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements,
                tail: Box::new(Term::Nil),
            }
        }
    }

    #[test]
    fn decode_read_file_binary_path() {
        let req = Term::Tuple(vec![atom(b"read_file"), path_binary("/foo/bar")]);
        let decoded = decode_request(&req).unwrap();
        assert!(
            matches!(decoded, FileRequest::ReadFile(p) if p == std::path::Path::new("/foo/bar"))
        );
    }

    #[test]
    fn decode_read_file_charlist_path() {
        let req = Term::Tuple(vec![atom(b"read_file"), path_charlist("/a/b")]);
        let decoded = decode_request(&req).unwrap();
        assert!(matches!(decoded, FileRequest::ReadFile(p) if p == std::path::Path::new("/a/b")));
    }

    /// Build a `[{time, Atom}]` proplist option term.
    fn time_opts(atom_str: &'static [u8]) -> Term {
        Term::List {
            elements: vec![Term::Tuple(vec![atom(b"time"), atom(atom_str)])],
            tail: Box::new(Term::Nil),
        }
    }

    #[test]
    fn decode_read_file_info_two_arg_defaults_local() {
        // {read_file_info, Name} -- no Opts -> default Local (OTP
        // read_file_info/1 -> read_info_1(Name, 1, local)).
        let req = Term::Tuple(vec![atom(b"read_file_info"), path_binary("foo")]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadFileInfo {
                time: TimeOption::Format(FileTimeFormat::Local),
                ..
            }
        ));
    }

    #[test]
    fn decode_read_file_info_empty_opts_defaults_local() {
        // {read_file_info, Name, []} -- empty Opts, no {time,_} -> default
        // Local (proplist_get_value(time, [], local)).
        let req = Term::Tuple(vec![atom(b"read_file_info"), path_binary("foo"), Term::Nil]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadFileInfo {
                time: TimeOption::Format(FileTimeFormat::Local),
                ..
            }
        ));
    }

    #[test]
    fn decode_read_file_info_time_posix() {
        let req = Term::Tuple(vec![
            atom(b"read_file_info"),
            path_binary("foo"),
            time_opts(b"posix"),
        ]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadFileInfo {
                time: TimeOption::Format(FileTimeFormat::Posix),
                ..
            }
        ));
    }

    #[test]
    fn decode_read_file_info_time_universal() {
        let req = Term::Tuple(vec![
            atom(b"read_file_info"),
            path_binary("foo"),
            time_opts(b"universal"),
        ]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadFileInfo {
                time: TimeOption::Format(FileTimeFormat::Universal),
                ..
            }
        ));
    }

    #[test]
    fn decode_read_file_info_time_local() {
        let req = Term::Tuple(vec![
            atom(b"read_file_info"),
            path_binary("foo"),
            time_opts(b"local"),
        ]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadFileInfo {
                time: TimeOption::Format(FileTimeFormat::Local),
                ..
            }
        ));
    }

    #[test]
    fn decode_read_file_info_unknown_time_atom_is_badarg() {
        // {read_file_info, Name, [{time, bogus}]} -- OTP's adjust_times
        // clause-errors on an unknown atom -> {error, badarg}. We decode it
        // as TimeOption::Badarg rather than coercing to local (the
        // coerce-on-malformed antipattern).
        let req = Term::Tuple(vec![
            atom(b"read_file_info"),
            path_binary("foo"),
            time_opts(b"bogus"),
        ]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadFileInfo {
                time: TimeOption::Badarg,
                ..
            }
        ));
    }

    #[test]
    fn decode_read_link_info_time_universal() {
        let req = Term::Tuple(vec![
            atom(b"read_link_info"),
            path_binary("foo"),
            time_opts(b"universal"),
        ]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadLinkInfo {
                time: TimeOption::Format(FileTimeFormat::Universal),
                ..
            }
        ));
    }

    #[test]
    fn decode_read_link_info_two_arg_defaults_local() {
        let req = Term::Tuple(vec![atom(b"read_link_info"), path_binary("foo")]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadLinkInfo {
                time: TimeOption::Format(FileTimeFormat::Local),
                ..
            }
        ));
    }

    #[test]
    fn decode_read_file_info_non_time_opts_ignored() {
        // A non-{time,_} proplist entry is ignored; default stays Local.
        let req = Term::Tuple(vec![
            atom(b"read_file_info"),
            path_binary("foo"),
            Term::List {
                elements: vec![Term::Tuple(vec![atom(b"raw"), atom(b"true")])],
                tail: Box::new(Term::Nil),
            },
        ]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadFileInfo {
                time: TimeOption::Format(FileTimeFormat::Local),
                ..
            }
        ));
    }

    #[test]
    fn decode_read_file_info_first_time_entry_wins() {
        // proplist_get_value returns the FIRST matching key; a later
        // {time, posix} after {time, universal} does not override.
        let req = Term::Tuple(vec![
            atom(b"read_file_info"),
            path_binary("foo"),
            Term::List {
                elements: vec![
                    Term::Tuple(vec![atom(b"time"), atom(b"universal")]),
                    Term::Tuple(vec![atom(b"time"), atom(b"posix")]),
                ],
                tail: Box::new(Term::Nil),
            },
        ]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadFileInfo {
                time: TimeOption::Format(FileTimeFormat::Universal),
                ..
            }
        ));
    }

    #[test]
    fn decode_list_dir() {
        let req = Term::Tuple(vec![atom(b"list_dir"), path_binary("dir")]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ListDir(_)
        ));
    }

    #[test]
    fn decode_list_dir_all() {
        let req = Term::Tuple(vec![atom(b"list_dir_all"), path_binary("dir")]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ListDirAll(_)
        ));
    }

    #[test]
    fn decode_read_link() {
        let req = Term::Tuple(vec![atom(b"read_link"), path_binary("sym")]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadLink(_)
        ));
    }

    #[test]
    fn decode_read_link_all() {
        let req = Term::Tuple(vec![atom(b"read_link_all"), path_binary("sym")]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::ReadLinkAll(_)
        ));
    }

    #[test]
    fn decode_get_cwd_bare_atom() {
        let req = atom(b"get_cwd");
        assert!(matches!(decode_request(&req).unwrap(), FileRequest::GetCwd));
    }

    #[test]
    fn decode_get_cwd_unit_tuple() {
        let req = Term::Tuple(vec![atom(b"get_cwd")]);
        assert!(matches!(decode_request(&req).unwrap(), FileRequest::GetCwd));
    }

    #[test]
    fn decode_write_file() {
        let req = Term::Tuple(vec![
            atom(b"write_file"),
            path_binary("out.txt"),
            Term::Binary(b"hello".to_vec()),
        ]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::WriteFile { .. }
        ));
    }

    #[test]
    fn decode_unrecognised_returns_none() {
        let req = Term::Tuple(vec![atom(b"unknown_op"), path_binary("x")]);
        assert!(decode_request(&req).is_none());
    }

    #[test]
    fn decode_empty_tuple_returns_none() {
        let req = Term::Tuple(vec![]);
        assert!(decode_request(&req).is_none());
    }

    #[test]
    fn decode_path_from_nil() {
        // Empty charlist (Nil) decodes as empty PathBuf.
        let t = Term::Nil;
        let p = decode_path(&t).unwrap();
        assert_eq!(p, PathBuf::new());
    }

    #[test]
    fn decode_path_charlist_accepts_bigint_codepoint() {
        // Codepoint U+1F600 (GRINNING FACE, 128512) constructed as a BigInt
        // even though it fits in i32 -- BEAM's ETF spec lets encoders emit
        // BIG_INTEGER_EXT for any integer, and a peer reaching for a non-
        // standard encoder must still produce a usable path.
        // 128512 = 0x0001_F600 -> little-endian bytes [0x00, 0xF6, 0x01].
        let cp = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0x00, 0xF6, 0x01],
        });
        let path = Term::List {
            elements: vec![
                Term::SmallInteger(b'/'),
                cp,
                Term::SmallInteger(b'.'),
                Term::SmallInteger(b't'),
                Term::SmallInteger(b'x'),
                Term::SmallInteger(b't'),
            ],
            tail: Box::new(Term::Nil),
        };
        let req = Term::Tuple(vec![atom(b"read_file"), path]);
        let decoded = decode_request(&req).unwrap();
        assert!(
            matches!(decoded, FileRequest::ReadFile(p) if p == std::path::Path::new("/\u{1F600}.txt"))
        );
    }

    #[test]
    fn decode_path_charlist_rejects_too_large_bigint() {
        // A BigInt magnitude exceeding u32::MAX cannot be a codepoint.
        // 9 little-endian base-256 digits all 0xFF blow past 64 bits.
        let cp = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0xFF; 9],
        });
        let path = Term::List {
            elements: vec![cp],
            tail: Box::new(Term::Nil),
        };
        let req = Term::Tuple(vec![atom(b"read_file"), path]);
        assert!(decode_request(&req).is_none());
    }

    #[test]
    fn decode_path_charlist_rejects_negative_bigint() {
        let cp = Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![0x01],
        });
        let path = Term::List {
            elements: vec![cp],
            tail: Box::new(Term::Nil),
        };
        let req = Term::Tuple(vec![atom(b"read_file"), path]);
        assert!(decode_request(&req).is_none());
    }

    // --- write_file_info decode ---

    /// Build a 14-element `#file_info{}` record term (undefined for the fields
    /// `write_file_info` ignores).
    fn file_info(atime: Term, mtime: Term, ctime: Term, mode: Term, uid: Term, gid: Term) -> Term {
        let u = || atom(b"undefined");
        Term::Tuple(vec![
            atom(b"file_info"),
            u(),
            u(),
            u(),
            atime,
            mtime,
            ctime,
            mode,
            u(),
            u(),
            u(),
            u(),
            uid,
            gid,
        ])
    }

    #[test]
    fn decode_write_file_info_posix_fields() {
        let u = || atom(b"undefined");
        let info = file_info(
            u(),
            Term::Integer(1_600_000_000),
            u(),
            Term::Integer(0o640),
            Term::SmallInteger(0),
            Term::SmallInteger(0),
        );
        let req = Term::Tuple(vec![
            atom(b"write_file_info"),
            path_binary("f"),
            info,
            time_opts(b"posix"),
        ]);
        match decode_request(&req).unwrap() {
            FileRequest::WriteFileInfo {
                info: Some(args), ..
            } => {
                assert_eq!(args.time_type, FileTimeFormat::Posix);
                assert_eq!(args.mode, Some(0o640));
                assert_eq!(args.uid, Some(0));
                assert_eq!(args.gid, Some(0));
                assert_eq!(args.mtime, RawFileTime::Posix(1_600_000_000));
                assert_eq!(args.atime, RawFileTime::Undefined);
            }
            other => panic!("expected decoded WriteFileInfo, got {other:?}"),
        }
    }

    #[test]
    fn decode_write_file_info_default_local_calendar() {
        let cal = Term::Tuple(vec![
            Term::Tuple(vec![
                Term::Integer(2021),
                Term::SmallInteger(6),
                Term::SmallInteger(15),
            ]),
            Term::Tuple(vec![
                Term::SmallInteger(12),
                Term::SmallInteger(30),
                Term::SmallInteger(0),
            ]),
        ]);
        let u = || atom(b"undefined");
        let info = file_info(u(), cal, u(), u(), u(), u());
        // 3-arg form -> default local.
        let req = Term::Tuple(vec![atom(b"write_file_info"), path_binary("f"), info]);
        match decode_request(&req).unwrap() {
            FileRequest::WriteFileInfo {
                info: Some(args), ..
            } => {
                assert_eq!(args.time_type, FileTimeFormat::Local);
                assert_eq!(
                    args.mtime,
                    RawFileTime::Calendar {
                        year: 2021,
                        month: 6,
                        day: 15,
                        hour: 12,
                        minute: 30,
                        second: 0,
                    }
                );
            }
            other => panic!("expected decoded WriteFileInfo, got {other:?}"),
        }
    }

    #[test]
    fn decode_write_file_info_malformed_record_is_badarg() {
        // Info is not a #file_info{} record.
        let req = Term::Tuple(vec![atom(b"write_file_info"), path_binary("f"), Term::Nil]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::WriteFileInfo { info: None, .. }
        ));
    }

    #[test]
    fn decode_write_file_info_integer_time_under_local_is_badarg() {
        // Integer mtime with default {time, local}: no to_posix_seconds clause.
        let u = || atom(b"undefined");
        let info = file_info(u(), Term::Integer(1_600_000_000), u(), u(), u(), u());
        let req = Term::Tuple(vec![atom(b"write_file_info"), path_binary("f"), info]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::WriteFileInfo { info: None, .. }
        ));
    }

    #[test]
    fn decode_write_file_info_calendar_under_posix_is_badarg() {
        let cal = Term::Tuple(vec![
            Term::Tuple(vec![
                Term::Integer(2021),
                Term::SmallInteger(6),
                Term::SmallInteger(15),
            ]),
            Term::Tuple(vec![
                Term::SmallInteger(0),
                Term::SmallInteger(0),
                Term::SmallInteger(0),
            ]),
        ]);
        let u = || atom(b"undefined");
        let info = file_info(u(), cal, u(), u(), u(), u());
        let req = Term::Tuple(vec![
            atom(b"write_file_info"),
            path_binary("f"),
            info,
            time_opts(b"posix"),
        ]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::WriteFileInfo { info: None, .. }
        ));
    }

    #[test]
    fn decode_write_file_info_unknown_time_atom_is_badarg() {
        let u = || atom(b"undefined");
        let info = file_info(u(), u(), u(), Term::Integer(0o600), u(), u());
        let req = Term::Tuple(vec![
            atom(b"write_file_info"),
            path_binary("f"),
            info,
            time_opts(b"bogus"),
        ]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::WriteFileInfo { info: None, .. }
        ));
    }

    #[test]
    fn decode_write_file_info_non_integer_mode_is_badarg() {
        // mode is an atom, not an integer -> badarg.
        let u = || atom(b"undefined");
        let info = file_info(u(), u(), u(), atom(b"rwx"), u(), u());
        let req = Term::Tuple(vec![atom(b"write_file_info"), path_binary("f"), info]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::WriteFileInfo { info: None, .. }
        ));
    }

    #[test]
    fn decode_write_file_info_out_of_range_calendar_is_badarg() {
        let cal = Term::Tuple(vec![
            Term::Tuple(vec![
                Term::Integer(2021),
                Term::SmallInteger(13), // invalid month
                Term::SmallInteger(15),
            ]),
            Term::Tuple(vec![
                Term::SmallInteger(0),
                Term::SmallInteger(0),
                Term::SmallInteger(0),
            ]),
        ]);
        let u = || atom(b"undefined");
        let info = file_info(u(), cal, u(), u(), u(), u());
        let req = Term::Tuple(vec![atom(b"write_file_info"), path_binary("f"), info]);
        assert!(matches!(
            decode_request(&req).unwrap(),
            FileRequest::WriteFileInfo { info: None, .. }
        ));
    }
}
