//! The `prim_file:*` + `erl_prim_loader:read_file/1` BIF bodies.
//!
//! Each body extracts its path argument via [`crate::path::extract_path`],
//! delegates the actual filesystem operation to `erly_file_host_core::fs_ops`,
//! maps any `PosixError` through [`crate::reply::error_posix`] (or to the bare
//! `error` atom for the `erl_prim_loader` form), and constructs the OTP-shaped
//! reply term.
//!
//! OTP boundaries the bodies match:
//!
//! - `prim_file:read_file/1` -- `{ok, Binary} | {error, Posix}`. Reference:
//!   `erts/preloaded/src/prim_file.erl` `read_file/1` (wraps `read_file_nif`).
//! - `prim_file:read_file_info/1` -- `{ok, #file_info{}} | {error, Posix}`,
//!   posix-integer times. Reference: `prim_file.erl` + the `prim_file_nif.c`
//!   `read_info_nif` body.
//! - `prim_file:list_dir/1` -- `{ok, [Charlist]} | {error, Posix}`.
//!   `SkipInvalid=true` (the OTP `+fnuw` default). Reference: `prim_file.erl`
//!   `list_dir_1/2`.
//! - `prim_file:get_cwd/0` -- `{ok, Charlist} | {error, Posix}`. Reference:
//!   `prim_file.erl` `get_cwd/0`. Routes through `fs_ops::cwd_raw()`.
//! - `prim_file:set_cwd/1` -- `ok | {error, Posix}`. Reference:
//!   `prim_file.erl` `set_cwd/1`.
//! - `erl_prim_loader:read_file/1` -- `{ok, Bin} | error`. Reference:
//!   `erts/preloaded/src/erl_prim_loader.erl` `read_file/1` (the gen_server
//!   query API; `error` is the bare-atom failure shape, not a posix tuple).
//!
//! ## v0.6 Chain F additions (write side)
//!
//! - `prim_file:write_file/2` -- `ok | {error, Posix}`. Whole-file write.
//! - `prim_file:write_file/3` -- `ok | {error, Posix}`. Whole-file write with mode list.
//! - `prim_file:delete/1` -- `ok | {error, Posix}`. Delete file.
//! - `prim_file:rename/2` -- `ok | {error, Posix}`. Rename / move.
//! - `prim_file:make_dir/1` -- `ok | {error, Posix}`. Create directory (single level).
//! - `prim_file:del_dir/1` -- `ok | {error, Posix}`. Remove empty directory.
//! - `prim_file:make_link/2` -- `ok | {error, Posix}`. Hard link.
//! - `prim_file:make_symlink/2` -- `ok | {error, Posix}`. Symbolic link.
//! - `prim_file:read_link/1` -- `{ok, Charlist} | {error, Posix}`. Read symlink target.
//! - `prim_file:read_link_info/1` -- `{ok, #file_info{}} | {error, Posix}`. lstat.
//! - `prim_file:read_link_info/2` -- `{ok, #file_info{}} | {error, Posix}`. lstat + opts.
//! - `prim_file:open/2` -- `{ok, #file_descriptor{}} | {error, Posix}`. Open for write/append.
//! - `prim_file:write/2` -- `ok | {error, Posix}`. Write to open handle.
//! - `prim_file:close/1` -- `ok | {error, Posix}`. Close open handle.
//! - `prim_file:write_file_info/{2,3}` -- `ok | {error, Posix | badarg}`.

use std::env;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::TimeZone as _;
use dreamvm_bif_traits::EnvOps;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_file::{FileTimeFormat, PosixError};
use erly_file_host_core::{fs_ops, posix::io_error_to_posix};

use crate::handles;
use crate::iolist::flatten_iolist;
use crate::path::extract_path;
use crate::reply::{
    InvalidName, VirtualFileInfo, error_atom, error_named_reason, error_posix,
    list_dir_invalid_name, ok_atom, ok_binary, ok_charlist, ok_dir_names,
    ok_dir_names_with_warning, ok_file_info, ok_virtual_file_info,
};

// Reduction costs are inlined into the #[bif(..., cost = N)] attributes and
// into the BIF_REGISTRY entries in dispatch.rs. No separate constants needed.

// ---------------------------------------------------------------------------
// file:native_name_encoding/0
// ---------------------------------------------------------------------------

/// `file:native_name_encoding() -> latin1 | utf8`.
///
/// OTP's `file:native_name_encoding/0` reports the encoding the runtime uses
/// for filenames at the BEAM/OS boundary. The body in `file.erl` is
/// `erlang:nif_error(undef)` -- the real value is `file_native_name_encoding_0`
/// in `erts/emulator/beam/erl_unicode.c`, which returns the encoding ERTS
/// resolved at boot (`erts_init_sys_common_misc`).
///
/// DREAM mirrors that: the boot path resolves the `+fnl`/`+fnu[wie]`/
/// `+fna[wie]` request and installs it via
/// [`crate::set_native_name_encoding`]. When no `+fn*` flag is given the
/// override stays unset and this BIF falls back to the locale probe (the OTP
/// auto / `+fna` path) -- `utf8` on a UTF-8 Linux locale, preserving today's
/// behaviour.
#[dreamvm_bif_macro::bif(module = "file", name = "native_name_encoding", arity = 0, cost = 1)]
pub fn bif_file_native_name_encoding_0() -> Result<Term, Exception> {
    let atom_name: &[u8] = match crate::encoding::resolve_native_name_encoding() {
        crate::NativeNameEncoding::Utf8 => b"utf8",
        crate::NativeNameEncoding::Latin1 => b"latin1",
    };
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(atom_name).expect("static atom"),
    ))
}

// ---------------------------------------------------------------------------
// prim_file:read_file/1
// ---------------------------------------------------------------------------

/// `prim_file:read_file(Filename) -> {ok, Binary} | {error, Posix}`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_file", arity = 1, cost = 10)]
pub fn bif_prim_file_read_file_1(filename: Term) -> Result<Term, Exception> {
    let Ok(path) = extract_path(&filename) else {
        return Ok(error_named_reason("badarg"));
    };
    match fs_ops::read_file(&path) {
        Ok(bytes) => Ok(ok_binary(bytes)),
        Err(p) => Ok(error_posix(p)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:read_file_info/1
// ---------------------------------------------------------------------------

/// `prim_file:read_file_info(Filename) -> {ok, #file_info{}} | {error, Posix}`.
///
/// OTP defaults to `{time, local}` (`prim_file.erl:648` -> `read_info_1(_, 1,
/// local)`); the three time fields come back as `{{Y,M,D},{H,M,S}}` in the
/// system's local timezone.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_file_info", arity = 1, cost = 5)]
pub fn bif_prim_file_read_file_info_1(filename: Term) -> Result<Term, Exception> {
    read_file_info_with_time_opt(&filename, TimeOpt::Known(FileTimeFormat::Local))
}

// ---------------------------------------------------------------------------
// prim_file:read_file_info/2
// ---------------------------------------------------------------------------

/// `prim_file:read_file_info(Filename, Opts) -> {ok, #file_info{}} | {error, Posix}`.
///
/// `Opts` carries `{time, posix | local | universal}` (default `local` per
/// OTP `prim_file.erl:650`). The `time` value selects the encoding of the
/// `atime` / `mtime` / `ctime` fields; other `Opts` entries are inert.
/// An unrecognised `{time, Atom}` yields `{error, badarg}` (stat runs first,
/// consistent with OTP's `from_posix_seconds/2` raising `function_clause` for an
/// unknown `TimeType` inside `read_info_1`'s `catch error:_ -> {error, badarg}`
/// handler at `prim_file.erl:658-664`).
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_file_info", arity = 2, cost = 5)]
pub fn bif_prim_file_read_file_info_2(filename: Term, opts: Term) -> Result<Term, Exception> {
    read_file_info_with_time_opt(&filename, time_opt_from_opts(&opts)?)
}

/// Stat an existing file and render the `#file_info{}` reply with the given
/// `TimeOpt`.
///
/// OTP stat-first ordering (`prim_file.erl:658-664`):
/// - The stat (`read_info_nif`) runs before `adjust_times`.
/// - A missing path returns `{error, enoent}` regardless of `time` option.
/// - `adjust_times(FileInfo, TimeType)` for any non-`posix` `TimeType` calls
///   `from_posix_seconds/2`, which has clauses only for `local` / `universal`
///   (`prim_file.erl:909-911`); an unrecognised `TimeType` raises
///   `function_clause`, caught by `read_info_1` as `{error, badarg}`.
///
/// DREAM delegates time rendering to `erly_file_host_core::fs_ops::read_file_info`
/// with the resolved `FileTimeFormat` rather than doing a chrono conversion
/// post-stat. This matches erly's `localtime_r`-backed local-time rendering
/// (chrono's `Local` may fall back to UTC on a missing `TZ`, diverging from
/// OTP; erly's implementation uses `localtime_r` directly as C BEAM does).
fn read_file_info_with_time_opt(filename: &Term, time_opt: TimeOpt) -> Result<Term, Exception> {
    // OTP source: `prim_file_nif.c::read_info_nif` returns `{error, badarg}`
    // for a non-path argument; callers that only pattern-match on `{error, _}`
    // (e.g. `filelib:do_is_file`) must not see a raised exception here.
    let Ok(path) = extract_path(filename) else {
        return Ok(error_named_reason("badarg"));
    };

    // Stat first.  If the path does not exist, return `{error, enoent}` (or
    // the appropriate posix code) regardless of `time_opt`.
    let fmt = match time_opt {
        TimeOpt::Known(f) => f,
        // Badarg: stat first, fail with badarg only if stat succeeds.
        // Pass `FileTimeFormat::Posix` to minimise work when we'll discard the result.
        TimeOpt::Badarg => {
            return match fs_ops::read_file_info(&path, FileTimeFormat::Posix) {
                Ok(_info) => Ok(error_named_reason("badarg")),
                Err(p) => Ok(error_posix(p)),
            };
        }
    };

    match fs_ops::read_file_info(&path, fmt) {
        Ok(info) => Ok(ok_file_info(info)),
        Err(p) => Ok(error_posix(p)),
    }
}

/// Render metadata for a path owned by an immutable virtual archive.
///
/// `info` is `None` when the path is below the archive's virtual root but has
/// no file or directory entry. Option parsing and error order match
/// `prim_file:read_file_info/{1,2}`: a malformed options list raises before the
/// stat result is considered, an unknown time value returns `badarg` only for
/// an existing path, and a missing path returns `enoent`.
pub fn virtual_read_file_info(
    info: Option<VirtualFileInfo>,
    opts: Option<&Term>,
) -> Result<Term, Exception> {
    let time_opt = match opts {
        Some(opts) => time_opt_from_opts(opts)?,
        None => TimeOpt::Known(FileTimeFormat::Local),
    };
    let Some(info) = info else {
        return Ok(error_named_reason("enoent"));
    };
    if matches!(time_opt, TimeOpt::Badarg) {
        return Ok(error_named_reason("badarg"));
    }
    Ok(ok_virtual_file_info(info))
}

/// The resolved `{time, _}` value from a `read_file_info/2` / `read_link_info/2`
/// opts proplist.
///
/// Mirrors `erly_file_host_core::request::TimeOption` but lives here to avoid
/// a cross-crate dep at this layer.
///
/// - `Known(fmt)` -- `posix`, `local`, or `universal`.
/// - `Badarg` -- the `{time, _}` entry is present but the value is not one of
///   the three recognised atoms. OTP's `adjust_times/2` routes any non-`posix`
///   `TimeType` to `from_posix_seconds/2`, which has no clause for an unknown
///   `TimeType`, so it raises `function_clause` which is caught by
///   `read_info_1`'s outer `catch error:_ -> {error, badarg}`.
///   (`erts/preloaded/src/prim_file.erl:684-691,909-911`)
pub(crate) enum TimeOpt {
    Known(FileTimeFormat),
    Badarg,
}

/// Resolve the `{time, _}` entry from `Opts`, defaulting to `local`.
///
/// OTP `read_file_info/2` (and `read_link_info/2`) evaluate
/// `proplist_get_value(time, Opts, local)` as a *call argument*, so it runs
/// before the body's `try`/`catch` and is NOT demoted to `{error, badarg}`.
/// `proplist_get_value/3` (`erts/preloaded/src/prim_file.erl:885-892`) is
/// defined only over `[]` and cons cells:
///
/// ```erlang
/// proplist_get_value(_Key, [], Default) -> Default;
/// proplist_get_value(Key, [{Key, Value} | _], _Default) -> Value;
/// proplist_get_value(Key, [Key | _], _Default) -> true;
/// proplist_get_value(Key, [_Other | Rest], Default) -> proplist_get_value(Key, Rest, Default).
/// ```
///
/// So a non-list `Opts` (atom, tuple, integer, ...) -- or an improper tail
/// reached mid-traversal -- matches no clause and raises `function_clause`.
/// A proper list whose entries do not match `{time, _}` falls through to the
/// `local` default.
///
/// An unrecognised time value (e.g. `{time, bogus}`) is returned as
/// `Ok(TimeOpt::Badarg)` -- the stat runs first, and only if it succeeds does
/// `adjust_times` raise `function_clause` → `{error, badarg}`.  A missing path
/// therefore surfaces `{error, enoent}` even when the time option is bogus
/// (stat-first ordering, `prim_file.erl:657-664`).
///
/// We mirror that exactly: `Err(function_clause)` for the no-clause cases,
/// `Ok(TimeOpt::Badarg)` for an unrecognised time atom,
/// `Ok(TimeOpt::Known(fmt))` otherwise.
pub(crate) fn time_opt_from_opts(opts: &Term) -> Result<TimeOpt, Exception> {
    let mut cur = opts;
    loop {
        match cur.view() {
            // proplist_get_value(_, [], Default) -> Default.
            ReprView::Nil => return Ok(TimeOpt::Known(FileTimeFormat::Local)),
            ReprView::Cons(pair_h, pair_t) => {
                // Match `{time, Value}` (the `[{Key, Value} | _]` clause).
                if let ReprView::Tuple(elems) = pair_h.view()
                    && elems.len() == 2
                    && let ReprView::Atom(key) = elems[0].view()
                    && key.atom().as_str() == "time"
                {
                    return Ok(match elems[1].view() {
                        ReprView::Atom(val) => match val.atom().as_str() {
                            "posix" => TimeOpt::Known(FileTimeFormat::Posix),
                            "universal" => TimeOpt::Known(FileTimeFormat::Universal),
                            "local" => TimeOpt::Known(FileTimeFormat::Local),
                            // Any other atom: badarg after stat succeeds.
                            _ => TimeOpt::Badarg,
                        },
                        // Non-atom time value: same badarg path as unknown atom.
                        _ => TimeOpt::Badarg,
                    });
                }
                // Any other head: recurse on the tail (`[_Other | Rest]`).
                cur = pair_t;
            }
            // Non-list `Opts`, or an improper tail: no clause matches.
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// prim_file:list_dir/1
// ---------------------------------------------------------------------------

/// `prim_file:list_dir(Dirname) -> {ok, [Charlist]} | {error, Posix}`.
///
/// OTP `prim_file.erl` `list_dir/1` -> `list_dir_1(Name, true)`
/// (`SkipInvalid=true`). `fs_ops::list_dir` returns the raw bytes of every
/// entry; [`ok_dir_names`] renders each through the boot-installed filename
/// encoding (`file:native_name_encoding/0`): under `+fnu` a valid-UTF-8 name is
/// a code-point charlist and an undecodable name is handled per the
/// `+fn{u,a}{w,i,e}` warning mode -- warned then dropped under
/// `+fnuw`/default ([`InvalidName::Warning`]), silently dropped under `+fnui`
/// ([`InvalidName::Skip`]), or the whole call failed with
/// `{error, {no_translation, RawName}}` under `+fnue`
/// ([`list_dir_invalid_name`] -> [`InvalidName::Error`]); under `+fnl` every
/// name is a per-byte latin-1 charlist. Differential-verified against OTP 29.0.1.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "list_dir",
    arity = 1,
    cost = 5,
    wants_env = true
)]
pub fn bif_prim_file_list_dir_1(env: &mut dyn EnvOps, dirname: Term) -> Result<Term, Exception> {
    list_dir_with_warning(dirname, |raw_name| send_filename_warning(env, raw_name))
}

fn list_dir_with_warning(dirname: Term, mut warn: impl FnMut(&[u8])) -> Result<Term, Exception> {
    let Ok(path) = extract_path(&dirname) else {
        return Ok(error_named_reason("badarg"));
    };
    match fs_ops::list_dir(&path) {
        Ok(names) => Ok(ok_dir_names_with_warning(
            names,
            list_dir_invalid_name(),
            |raw_name| warn(raw_name),
        )),
        Err(p) => Ok(error_posix(p)),
    }
}

/// Process-free adapter used by direct filesystem tests. It preserves every
/// return shape and filename policy; only the best-effort `+fnuw` logger send
/// is omitted because there is no executing BEAM process.
#[doc(hidden)]
pub fn list_dir_detached(dirname: Term) -> Result<Term, Exception> {
    list_dir_with_warning(dirname, |_| {})
}

/// Send the warning event emitted by OTP's `prim_file:list_dir_convert/3` for
/// an undecodable name under `+fnuw`. The send is deliberately best-effort:
/// OTP wraps it in `catch` because `logger` may not exist during early boot.
fn send_filename_warning(env: &mut dyn EnvOps, raw_name: &[u8]) {
    let atom = |name: &str| {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static atom"))
    };
    let charlist = |text: &str| {
        text.chars().rev().fold(Term::nil(), |tail, ch| {
            Term::cons(Term::int(ch as i64), tail)
        })
    };
    let time_us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_micros().min(i64::MAX as u128) as i64)
        .unwrap_or(0);
    let error_logger = Term::map_from_pairs(vec![(atom("tag"), atom("warning_msg"))]);
    let metadata = Term::map_from_pairs(vec![
        (
            atom("pid"),
            Term::from(dreamvm_term::Pid::new(env.self_pid())),
        ),
        (
            atom("gl"),
            Term::from(dreamvm_term::Pid::new(env.group_leader())),
        ),
        (atom("time"), Term::int(time_us)),
        (atom("error_logger"), error_logger),
    ]);
    let raw_names = Term::cons(Term::binary(raw_name.to_vec()), Term::nil());
    let event = Term::tuple(vec![
        atom("log"),
        atom("warning"),
        charlist("Non-unicode filename ~p ignored\n"),
        raw_names,
        metadata,
    ]);
    let _ = env.send(&atom("logger"), event);
}

// ---------------------------------------------------------------------------
// prim_file:list_dir_all/1
// ---------------------------------------------------------------------------

/// `prim_file:list_dir_all(Dirname) -> {ok, [Charlist | Binary]} | {error, Posix}`.
///
/// Like `list_dir/1` but `SkipInvalid=false`: OTP `prim_file.erl`
/// `list_dir_all/1` -> `list_dir_1(Name, false)` returns every entry, falling
/// back to the raw `binary()` name for entries that cannot be decoded
/// (`list_dir_convert/3`'s `SkipInvalid =:= false` clause).
///
/// [`ok_dir_names`] with [`InvalidName::KeepAsBinary`] renders each entry
/// through the boot-installed filename encoding: a valid name is a charlist
/// (code points under `+fnu`, per-byte under `+fnl`) and an undecodable name
/// under `+fnu` comes back as a raw `binary()` -- byte-identical to `list_dir/1`
/// on the UTF-8 common case, differing only on the rare undecodable name (raw
/// binary here, dropped there). Differential-verified against OTP 29.0.1.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "list_dir_all", arity = 1, cost = 5)]
pub fn bif_prim_file_list_dir_all_1(dirname: Term) -> Result<Term, Exception> {
    let Ok(path) = extract_path(&dirname) else {
        return Ok(error_named_reason("badarg"));
    };
    match fs_ops::list_dir(&path) {
        Ok(names) => Ok(ok_dir_names(names, InvalidName::KeepAsBinary)),
        Err(p) => Ok(error_posix(p)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:get_cwd/0
// ---------------------------------------------------------------------------

/// `prim_file:get_cwd() -> {ok, Charlist} | {error, Posix}`.
///
/// Routes through `erly_file_host_core::fs_ops::cwd_raw()`, the no-sandbox
/// escape hatch for callers without a configured `FileRoot`. Identical
/// behaviour to the OTP NIF, which calls `getcwd(3)` directly.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "get_cwd", arity = 0, cost = 1)]
pub fn bif_prim_file_get_cwd_0() -> Result<Term, Exception> {
    match fs_ops::cwd_raw() {
        Ok(p) => Ok(ok_charlist(p.as_os_str().as_encoded_bytes())),
        Err(e) => Ok(error_posix(io_error_to_posix(&e))),
    }
}

// ---------------------------------------------------------------------------
// prim_file:set_cwd/1
// ---------------------------------------------------------------------------

/// `prim_file:set_cwd(Dirname) -> ok | {error, Posix}`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "set_cwd", arity = 1, cost = 1)]
pub fn bif_prim_file_set_cwd_1(dirname: Term) -> Result<Term, Exception> {
    let Ok(path) = extract_path(&dirname) else {
        return Ok(error_named_reason("badarg"));
    };
    match env::set_current_dir(&path) {
        Ok(()) => Ok(ok_atom()),
        Err(e) => Ok(error_posix(io_error_to_posix(&e))),
    }
}

// ---------------------------------------------------------------------------
// erl_prim_loader:read_file/1
// ---------------------------------------------------------------------------

/// `erl_prim_loader:read_file(Filename) -> {ok, Bin} | error`.
///
/// The gen_server's external API. Delegates to `prim_file:read_file/1` and
/// downgrades any `{error, Posix}` to the bare `error` atom that
/// `erl_prim_loader.erl` returns to its callers (the `check_file_result`
/// wrapper collapses every failure into `error`).
#[dreamvm_bif_macro::bif(module = "erl_prim_loader", name = "read_file", arity = 1, cost = 10)]
pub fn bif_erl_prim_loader_read_file_1(filename: Term) -> Result<Term, Exception> {
    let path = extract_path(&filename)?;
    match fs_ops::read_file(&path) {
        Ok(bytes) => Ok(ok_binary(bytes)),
        Err(_) => Ok(error_atom()),
    }
}

// ---------------------------------------------------------------------------
// prim_file:write_file/2
// ---------------------------------------------------------------------------

/// `prim_file:write_file(Filename, Bytes) -> ok | {error, Posix}`.
///
/// Whole-file write: creates or overwrites the file at `Filename` with the
/// contents of the iolist `Bytes`.
///
/// OTP reference: `prim_file.erl:write_file/2` -> `open/2` + `write/2` +
/// `close/1`. DREAM shortcuts to `fs_ops::write_file` directly (the open +
/// write + close triple is equivalent; no intermediate fd is exposed).
#[dreamvm_bif_macro::bif(module = "prim_file", name = "write_file", arity = 2, cost = 10)]
pub fn bif_prim_file_write_file_2(filename: Term, bytes: Term) -> Result<Term, Exception> {
    let Ok(path) = extract_path(&filename) else {
        return Ok(error_named_reason("badarg"));
    };
    let data = flatten_iolist(&bytes).ok_or_else(Exception::badarg_no_interner)?;
    match fs_ops::write_file(&path, &data) {
        Ok(()) => Ok(ok_atom()),
        Err(p) => Ok(error_posix(p)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:write_file/3
// ---------------------------------------------------------------------------

/// `prim_file:write_file(Filename, Bytes, Modes) -> ok | {error, Posix}`.
///
/// Whole-file write with mode list. OTP's `prim_file:write_file/3` opens
/// with `[write, binary | Modes]` then writes the full iolist. The `Modes`
/// list can carry `append` (append instead of overwrite) and `exclusive`
/// (fail if file exists -- `O_EXCL`).
///
/// Reference: `prim_file.erl:write_file/3`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "write_file", arity = 3, cost = 10)]
pub fn bif_prim_file_write_file_3(
    filename: Term,
    bytes: Term,
    modes: Term,
) -> Result<Term, Exception> {
    let Ok(path) = extract_path(&filename) else {
        return Ok(error_named_reason("badarg"));
    };
    let data = flatten_iolist(&bytes).ok_or_else(Exception::badarg_no_interner)?;

    // Inspect mode list for `append` or `exclusive`. All other atoms are
    // inert (consistent with `build_fd_data`'s `_Ignored` arm in OTP).
    let (append_mode, exclusive_mode) = parse_write_modes(&modes)?;

    let result = if append_mode {
        // Append mode: open for append + write.
        use std::io::Write as _;
        match std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&path)
        {
            Ok(mut f) => f.write_all(&data).map_err(|e| io_error_to_posix(&e)),
            Err(e) => Err(io_error_to_posix(&e)),
        }
    } else if exclusive_mode {
        // Exclusive: O_EXCL semantics -- fail if the file exists.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                use std::io::Write as _;
                f.write_all(&data).map_err(|e| io_error_to_posix(&e))
            }
            Err(e) => Err(io_error_to_posix(&e)),
        }
    } else {
        fs_ops::write_file(&path, &data)
    };

    match result {
        Ok(()) => Ok(ok_atom()),
        Err(p) => Ok(error_posix(p)),
    }
}

/// Parse `append` and `exclusive` flags out of a write-mode proplist.
/// Returns `Err(badarg)` only for non-list shapes.
fn parse_write_modes(modes: &Term) -> Result<(bool, bool), Exception> {
    let mut append = false;
    let mut exclusive = false;
    let mut cur = modes;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Atom(a) = cell_h.view() {
                    match a.atom().as_str() {
                        "append" => append = true,
                        "exclusive" => exclusive = true,
                        _ => {}
                    }
                }
                cur = cell_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok((append, exclusive))
}

// ---------------------------------------------------------------------------
// prim_file:write_file_info/2
// ---------------------------------------------------------------------------

/// `prim_file:write_file_info(Filename, Info) -> ok | {error, Posix | badarg}`.
///
/// OTP defaults to `{time, local}` for the `#file_info{}` time fields.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "write_file_info", arity = 2, cost = 5)]
pub fn bif_prim_file_write_file_info_2(filename: Term, info: Term) -> Result<Term, Exception> {
    write_file_info_with_time_opt(&filename, &info, TimeOpt::Known(FileTimeFormat::Local))
}

// ---------------------------------------------------------------------------
// prim_file:write_file_info/3
// ---------------------------------------------------------------------------

/// `prim_file:write_file_info(Filename, Info, Opts) -> ok | {error, Posix | badarg}`.
///
/// `Opts` carries `{time, posix | local | universal}` and defaults to `local`.
/// A non-list `Opts` raises `function_clause`, matching the call-argument
/// `proplist_get_value/3` evaluation in `prim_file.erl`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "write_file_info", arity = 3, cost = 5)]
pub fn bif_prim_file_write_file_info_3(
    filename: Term,
    info: Term,
    opts: Term,
) -> Result<Term, Exception> {
    write_file_info_with_time_opt(&filename, &info, time_opt_from_opts(&opts)?)
}

/// Apply the writable pieces of `#file_info{}` to an existing path.
///
/// OTP `prim_file.erl` uses only `mode`, `uid`, `gid`, `atime`, `mtime`, and
/// `ctime` from the record. DREAM follows the same conversion order, then
/// applies owner, permissions, and timestamps in that order.
fn write_file_info_with_time_opt(
    filename: &Term,
    info: &Term,
    time_opt: TimeOpt,
) -> Result<Term, Exception> {
    let fields = parse_write_file_info_record(info)?;

    let fmt = match time_opt {
        TimeOpt::Known(fmt) => fmt,
        TimeOpt::Badarg => return Ok(error_named_reason("badarg")),
    };

    let update = match parse_write_file_info_fields(fields, fmt) {
        Some(update) => update,
        None => return Ok(error_named_reason("badarg")),
    };

    let Ok(path) = extract_path(filename) else {
        return Ok(error_named_reason("badarg"));
    };

    match apply_write_file_info(&path, update) {
        Ok(()) => Ok(ok_atom()),
        Err(posix) => Ok(error_posix(posix)),
    }
}

struct FileInfoFields<'a> {
    atime: &'a Term,
    mtime: &'a Term,
    ctime: &'a Term,
    mode: &'a Term,
    uid: &'a Term,
    gid: &'a Term,
}

struct FileInfoUpdate {
    atime: i64,
    mtime: i64,
    mode: Option<u32>,
    uid: Option<u32>,
    gid: Option<u32>,
}

fn parse_write_file_info_record(info: &Term) -> Result<FileInfoFields<'_>, Exception> {
    let ReprView::Tuple(elems) = info.view() else {
        return Err(Exception::badmatch_no_interner(info.clone()));
    };
    if elems.len() != 14 {
        return Err(Exception::badmatch_no_interner(info.clone()));
    }
    let ReprView::Atom(tag) = elems[0].view() else {
        return Err(Exception::badmatch_no_interner(info.clone()));
    };
    if tag.atom().as_str() != "file_info" {
        return Err(Exception::badmatch_no_interner(info.clone()));
    }
    Ok(FileInfoFields {
        atime: &elems[4],
        mtime: &elems[5],
        ctime: &elems[6],
        mode: &elems[7],
        uid: &elems[12],
        gid: &elems[13],
    })
}

fn parse_write_file_info_fields(
    fields: FileInfoFields<'_>,
    fmt: FileTimeFormat,
) -> Option<FileInfoUpdate> {
    let atime = file_info_convert_atime(fields.atime, fmt)?;
    let mtime = file_info_convert_mtime(fields.mtime, atime, fmt)?;
    let _ctime = file_info_convert_ctime(fields.ctime, mtime, fmt)?;
    Some(FileInfoUpdate {
        atime,
        mtime,
        mode: optional_u32_field(fields.mode)?,
        uid: optional_owner_field(fields.uid)?,
        gid: optional_owner_field(fields.gid)?,
    })
}

fn file_info_convert_atime(t: &Term, fmt: FileTimeFormat) -> Option<i64> {
    if is_undefined_atom(t) {
        return Some(current_posix_seconds());
    }
    time_field_to_posix_seconds(t, fmt)
}

fn file_info_convert_mtime(t: &Term, atime: i64, fmt: FileTimeFormat) -> Option<i64> {
    if is_undefined_atom(t) {
        return Some(atime);
    }
    time_field_to_posix_seconds(t, fmt)
}

fn file_info_convert_ctime(t: &Term, mtime: i64, fmt: FileTimeFormat) -> Option<i64> {
    if is_undefined_atom(t) {
        return Some(mtime);
    }
    time_field_to_posix_seconds(t, fmt)
}

fn time_field_to_posix_seconds(t: &Term, fmt: FileTimeFormat) -> Option<i64> {
    match fmt {
        FileTimeFormat::Posix => crate::signed_offset_arg(t),
        FileTimeFormat::Universal => {
            let (year, month, day, hour, minute, second) = calendar_tuple(t)?;
            chrono::Utc
                .with_ymd_and_hms(year, month, day, hour, minute, second)
                .single()
                .map(|dt| dt.timestamp())
        }
        FileTimeFormat::Local => {
            let (year, month, day, hour, minute, second) = calendar_tuple(t)?;
            chrono::Local
                .with_ymd_and_hms(year, month, day, hour, minute, second)
                .single()
                .map(|dt| dt.timestamp())
        }
    }
}

fn calendar_tuple(t: &Term) -> Option<(i32, u32, u32, u32, u32, u32)> {
    let ReprView::Tuple(datetime) = t.view() else {
        return None;
    };
    if datetime.len() != 2 {
        return None;
    }
    let ReprView::Tuple(date) = datetime[0].view() else {
        return None;
    };
    let ReprView::Tuple(time) = datetime[1].view() else {
        return None;
    };
    if date.len() != 3 || time.len() != 3 {
        return None;
    }
    Some((
        i32::try_from(integer_field(&date[0])?).ok()?,
        u32::try_from(integer_field(&date[1])?).ok()?,
        u32::try_from(integer_field(&date[2])?).ok()?,
        u32::try_from(integer_field(&time[0])?).ok()?,
        u32::try_from(integer_field(&time[1])?).ok()?,
        u32::try_from(integer_field(&time[2])?).ok()?,
    ))
}

fn optional_u32_field(t: &Term) -> Option<Option<u32>> {
    if is_undefined_atom(t) {
        return Some(None);
    }
    let n = integer_field(t)?;
    if n < 0 {
        return None;
    }
    Some(Some(u32::try_from(n).ok()?))
}

fn optional_owner_field(t: &Term) -> Option<Option<u32>> {
    if is_undefined_atom(t) {
        return Some(None);
    }
    let n = integer_field(t)?;
    if n == -1 {
        return Some(None);
    }
    if n < 0 {
        return None;
    }
    Some(Some(u32::try_from(n).ok()?))
}

fn integer_field(t: &Term) -> Option<i64> {
    crate::signed_offset_arg(t)
}

fn is_undefined_atom(t: &Term) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "undefined")
}

fn current_posix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
}

fn apply_write_file_info(path: &Path, update: FileInfoUpdate) -> Result<(), PosixError> {
    if update.uid.is_some() || update.gid.is_some() {
        let owner = update.uid.map(rustix::fs::Uid::from_raw);
        let group = update.gid.map(rustix::fs::Gid::from_raw);
        ignore_enotsup(rustix::fs::chown(path, owner, group).map_err(rustix_errno_to_posix))?;
    }

    if let Some(mode) = update.mode {
        ignore_enotsup(
            rustix::fs::chmod(path, rustix::fs::Mode::from_raw_mode(mode))
                .map_err(rustix_errno_to_posix),
        )?;
    }

    let timestamps = rustix::fs::Timestamps {
        last_access: rustix::fs::Timespec {
            tv_sec: update.atime,
            tv_nsec: 0,
        },
        last_modification: rustix::fs::Timespec {
            tv_sec: update.mtime,
            tv_nsec: 0,
        },
    };
    ignore_enotsup(
        rustix::fs::utimensat(
            rustix::fs::CWD,
            path,
            &timestamps,
            rustix::fs::AtFlags::empty(),
        )
        .map_err(rustix_errno_to_posix),
    )?;
    Ok(())
}

fn ignore_enotsup(result: Result<(), PosixError>) -> Result<(), PosixError> {
    match result {
        Ok(()) | Err(PosixError::Enotsup) => Ok(()),
        Err(posix) => Err(posix),
    }
}

fn rustix_errno_to_posix(errno: rustix::io::Errno) -> PosixError {
    match errno.raw_os_error() {
        95 => PosixError::Enotsup,
        code => io_error_to_posix(&std::io::Error::from_raw_os_error(code)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:delete/1
// ---------------------------------------------------------------------------

/// `prim_file:delete(Path) -> ok | {error, Posix}`.
///
/// OTP reference: `prim_file.erl:delete/1` -> `del_file_nif`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "delete", arity = 1, cost = 5)]
pub fn bif_prim_file_delete_1(path: Term) -> Result<Term, Exception> {
    let Ok(p) = extract_path(&path) else {
        return Ok(error_named_reason("badarg"));
    };
    match fs_ops::delete(&p) {
        Ok(()) => Ok(ok_atom()),
        Err(posix) => Ok(error_posix(posix)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:rename/2
// ---------------------------------------------------------------------------

/// `prim_file:rename(Source, Destination) -> ok | {error, Posix}`.
///
/// OTP reference: `prim_file.erl:rename/2` -> `rename_nif`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "rename", arity = 2, cost = 5)]
pub fn bif_prim_file_rename_2(src: Term, dst: Term) -> Result<Term, Exception> {
    let (Ok(from), Ok(to)) = (extract_path(&src), extract_path(&dst)) else {
        return Ok(error_named_reason("badarg"));
    };
    match fs_ops::rename(&from, &to) {
        Ok(()) => Ok(ok_atom()),
        Err(posix) => Ok(error_posix(posix)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:make_dir/1
// ---------------------------------------------------------------------------

/// `prim_file:make_dir(Path) -> ok | {error, Posix}`.
///
/// Single-level mkdir (not recursive). OTP reference: `prim_file.erl:make_dir/1`
/// -> `make_dir_nif`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "make_dir", arity = 1, cost = 5)]
pub fn bif_prim_file_make_dir_1(path: Term) -> Result<Term, Exception> {
    let Ok(p) = extract_path(&path) else {
        return Ok(error_named_reason("badarg"));
    };
    match fs_ops::make_dir(&p) {
        Ok(()) => Ok(ok_atom()),
        Err(posix) => Ok(error_posix(posix)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:del_dir/1
// ---------------------------------------------------------------------------

/// `prim_file:del_dir(Path) -> ok | {error, Posix}`.
///
/// Remove an empty directory. OTP reference: `prim_file.erl:del_dir/1`
/// -> `del_dir_nif`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "del_dir", arity = 1, cost = 5)]
pub fn bif_prim_file_del_dir_1(path: Term) -> Result<Term, Exception> {
    let Ok(p) = extract_path(&path) else {
        return Ok(error_named_reason("badarg"));
    };
    match fs_ops::del_dir(&p) {
        Ok(()) => Ok(ok_atom()),
        Err(posix) => Ok(error_posix(posix)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:make_link/2
// ---------------------------------------------------------------------------

/// `prim_file:make_link(Existing, New) -> ok | {error, Posix}`.
///
/// Create a hard link. OTP reference: `prim_file.erl:make_link/2`
/// -> `make_hard_link_nif`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "make_link", arity = 2, cost = 5)]
pub fn bif_prim_file_make_link_2(existing: Term, new: Term) -> Result<Term, Exception> {
    let (Ok(e_path), Ok(n_path)) = (extract_path(&existing), extract_path(&new)) else {
        return Ok(error_named_reason("badarg"));
    };
    match fs_ops::make_link(&e_path, &n_path) {
        Ok(()) => Ok(ok_atom()),
        Err(posix) => Ok(error_posix(posix)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:make_symlink/2
// ---------------------------------------------------------------------------

/// `prim_file:make_symlink(Existing, New) -> ok | {error, Posix}`.
///
/// Create a symbolic link. Unix-only (returns `{error, enotsup}` on non-Unix).
/// OTP reference: `prim_file.erl:make_symlink/2` -> `make_soft_link_nif`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "make_symlink", arity = 2, cost = 5)]
pub fn bif_prim_file_make_symlink_2(existing: Term, new: Term) -> Result<Term, Exception> {
    let (Ok(e_path), Ok(n_path)) = (extract_path(&existing), extract_path(&new)) else {
        return Ok(error_named_reason("badarg"));
    };
    match fs_ops::make_symlink(&e_path, &n_path) {
        Ok(()) => Ok(ok_atom()),
        Err(posix) => Ok(error_posix(posix)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:read_link/1
// ---------------------------------------------------------------------------

/// `prim_file:read_link(Path) -> {ok, Charlist} | {error, Posix}`.
///
/// Read the target of a symbolic link. Returns `{error, einval}` when `Path`
/// is not a symlink (consistent with OTP's `translate_raw_name` path when
/// `AcceptRawNames=false`).
///
/// OTP reference: `prim_file.erl:read_link/1` -> `read_link_1(Name, false)`
/// -> `read_link_nif`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_link", arity = 1, cost = 5)]
pub fn bif_prim_file_read_link_1(path: Term) -> Result<Term, Exception> {
    let Ok(p) = extract_path(&path) else {
        return Ok(error_named_reason("badarg"));
    };
    match fs_ops::read_link(&p) {
        Ok(bytes) => Ok(ok_charlist(&bytes)),
        Err(posix) => Ok(error_posix(posix)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:read_link_all/1
// ---------------------------------------------------------------------------

/// `prim_file:read_link_all(Path) -> {ok, Charlist | Binary} | {error, Posix}`.
///
/// Like `read_link/1` but accepts raw (non-UTF-8) names without converting to
/// `{error, einval}`. OTP reference: `prim_file.erl:read_link_all/1` ->
/// `read_link_1(Name, true)`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_link_all", arity = 1, cost = 5)]
pub fn bif_prim_file_read_link_all_1(path: Term) -> Result<Term, Exception> {
    let Ok(p) = extract_path(&path) else {
        return Ok(error_named_reason("badarg"));
    };
    match fs_ops::read_link(&p) {
        Ok(bytes) => {
            // AcceptRawNames=true: if bytes are valid UTF-8 return charlist,
            // otherwise return the raw bytes as a binary (OTP: `{ok, RawName}`
            // where RawName is a binary for non-decodable paths).
            let term = if std::str::from_utf8(&bytes).is_ok() {
                ok_charlist(&bytes)
            } else {
                ok_binary(bytes)
            };
            Ok(term)
        }
        Err(posix) => Ok(error_posix(posix)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:read_link_info/1
// ---------------------------------------------------------------------------

/// `prim_file:read_link_info(Path) -> {ok, #file_info{}} | {error, Posix}`.
///
/// lstat: does not follow symlinks. OTP reference: `prim_file.erl:read_link_info/1`
/// -> `read_info_nif(Path, 0)` (0 = lstat, 1 = stat).
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_link_info", arity = 1, cost = 5)]
pub fn bif_prim_file_read_link_info_1(filename: Term) -> Result<Term, Exception> {
    read_link_info_with_time_opt(&filename, TimeOpt::Known(FileTimeFormat::Local))
}

// ---------------------------------------------------------------------------
// prim_file:read_link_info/2
// ---------------------------------------------------------------------------

/// `prim_file:read_link_info(Path, Opts) -> {ok, #file_info{}} | {error, Posix}`.
///
/// lstat with optional `{time, posix | local | universal}`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_link_info", arity = 2, cost = 5)]
pub fn bif_prim_file_read_link_info_2(filename: Term, opts: Term) -> Result<Term, Exception> {
    read_link_info_with_time_opt(&filename, time_opt_from_opts(&opts)?)
}

/// Lstat an existing path and render the `#file_info{}` reply with the given
/// `TimeOpt`.
///
/// Same stat-first + badarg ordering as `read_file_info_with_time_opt`.
/// OTP reference: `prim_file.erl:652-664` `read_link_info/1,2` ->
/// `read_info_1(Name, 0, ...)` (0 = lstat, 1 = stat).
fn read_link_info_with_time_opt(filename: &Term, time_opt: TimeOpt) -> Result<Term, Exception> {
    let Ok(path) = extract_path(filename) else {
        return Ok(error_named_reason("badarg"));
    };

    let fmt = match time_opt {
        TimeOpt::Known(f) => f,
        TimeOpt::Badarg => {
            return match fs_ops::read_link_info(&path, FileTimeFormat::Posix) {
                Ok(_info) => Ok(error_named_reason("badarg")),
                Err(p) => Ok(error_posix(p)),
            };
        }
    };

    match fs_ops::read_link_info(&path, fmt) {
        Ok(info) => Ok(ok_file_info(info)),
        Err(p) => Ok(error_posix(p)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:open/2
// ---------------------------------------------------------------------------

/// `prim_file:open(Name, Modes) -> {ok, #file_descriptor{}} | {error, Posix}`.
///
/// Opens a file with the given mode list. Returns a DREAM-native
/// `#file_descriptor{module=prim_file, data=<Resource>}` tuple. The resource
/// wraps a `std::fs::File`; DREAM intercepts `prim_file:write/2` and
/// `prim_file:close/1` to operate on it.
///
/// OTP reference: `prim_file.erl:open/2` -> `open_nif/2` + `make_fd/2`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "open", arity = 2, cost = 10)]
pub fn bif_prim_file_open_2(name: Term, modes: Term) -> Result<Term, Exception> {
    let Ok(path) = extract_path(&name) else {
        return Ok(error_named_reason("badarg"));
    };
    handles::open(&path, &modes)
}

// ---------------------------------------------------------------------------
// prim_file:write/2
// ---------------------------------------------------------------------------

/// `prim_file:write(Fd, IOData) -> ok | {error, Posix}`.
///
/// Write `IOData` (iolist or binary) to the open file handle `Fd`. `Fd` must
/// be a `#file_descriptor{module=prim_file}` returned by `prim_file:open/2`.
///
/// OTP reference: `prim_file.erl:write/2` -> `write_nif/2`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "write", arity = 2, cost = 10)]
pub fn bif_prim_file_write_2(fd: Term, data: Term) -> Result<Term, Exception> {
    handles::write(&fd, &data)
}

// ---------------------------------------------------------------------------
// prim_file:close/1
// ---------------------------------------------------------------------------

/// `prim_file:close(Fd) -> ok | {error, Posix}`.
///
/// Close the open file handle `Fd`. Idempotent.
///
/// OTP reference: `prim_file.erl:close/1` -> `close_nif/1`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "close", arity = 1, cost = 5)]
pub fn bif_prim_file_close_1(fd: Term) -> Result<Term, Exception> {
    handles::close(&fd)
}

// ---------------------------------------------------------------------------
// prim_file:read/2
// ---------------------------------------------------------------------------

/// Shim for `prim_file:read/2`.
///
/// `prim_file:read(Fd, Size) -> eof | {ok, Binary} | {error, Reason}`.
/// OTP reference: `erts/preloaded/src/prim_file.erl:162`.
pub fn bif_prim_file_read_2_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 2 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::read_pos::read(&args[0], &args[1]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:position/2
// ---------------------------------------------------------------------------

/// Shim for `prim_file:position/2`.
///
/// `prim_file:position(Fd, Location) -> {ok, NewPos} | {error, Reason}`.
/// OTP reference: `erts/preloaded/src/prim_file.erl:306`.
pub fn bif_prim_file_position_2_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 2 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::read_pos::position(&args[0], &args[1]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:truncate/1
// ---------------------------------------------------------------------------

/// Shim for `prim_file:truncate/1`.
///
/// `prim_file:truncate(Fd) -> ok | {error, Reason}`.
/// OTP reference: `erts/preloaded/src/prim_file.erl:265`.
pub fn bif_prim_file_truncate_1_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 1 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::read_pos::truncate(&args[0]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:ipread_s32bu_p32bu/3
// ---------------------------------------------------------------------------

/// Shim for `prim_file:ipread_s32bu_p32bu/3`.
///
/// `prim_file:ipread_s32bu_p32bu(Fd, Offset, MaxSize) ->
///     {ok, {Size, Pointer, Data}} | eof | {error, Reason}`.
///
/// Indexed positioned read used by `dets_utils:ipread/3` on every slot
/// lookup / member / foldl / traverse operation.  Reads an 8-byte index
/// block at `Offset` then reads the data block it points to.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:461` wraps
/// `prim_file_nif.c:ipread_s32bu_p32bu_nif`.
pub fn bif_prim_file_ipread_s32bu_p32bu_3_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 3 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::pread_pwrite::ipread_s32bu_p32bu3(&args[0], &args[1], &args[2]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:pread/3
// ---------------------------------------------------------------------------

/// Shim for `prim_file:pread/3`.
///
/// `prim_file:pread(Fd, Offset, Size) -> eof | {ok, Binary} | {error, Reason}`.
/// OTP reference: `erts/preloaded/src/prim_file.erl:336`.
pub fn bif_prim_file_pread_3_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 3 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::pread_pwrite::pread3(&args[0], &args[1], &args[2]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:pread/2
// ---------------------------------------------------------------------------

/// Shim for `prim_file:pread/2`.
///
/// `prim_file:pread(Fd, LocNums) -> {ok, [eof | Binary]} | {error, Reason}`.
/// OTP reference: `erts/preloaded/src/prim_file.erl:344`.
pub fn bif_prim_file_pread_2_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 2 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::pread_pwrite::pread2(&args[0], &args[1]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:pwrite/3
// ---------------------------------------------------------------------------

/// Shim for `prim_file:pwrite/3`.
///
/// `prim_file:pwrite(Fd, Offset, IOData) -> ok | {error, Reason}`.
/// OTP reference: `erts/preloaded/src/prim_file.erl:370`.
pub fn bif_prim_file_pwrite_3_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 3 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::pread_pwrite::pwrite3(&args[0], &args[1], &args[2]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:pwrite/2
// ---------------------------------------------------------------------------

/// Shim for `prim_file:pwrite/2`.
///
/// `prim_file:pwrite(Fd, LocBytes) -> ok | {error, {N, Reason}}`.
/// OTP reference: `erts/preloaded/src/prim_file.erl:393`.
pub fn bif_prim_file_pwrite_2_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 2 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::pread_pwrite::pwrite2(&args[0], &args[1]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:sync/1
// ---------------------------------------------------------------------------

/// Shim for `prim_file:sync/1`.
///
/// `prim_file:sync(Fd) -> ok | {error, Reason}`.
/// OTP reference: `erts/preloaded/src/prim_file.erl:290`.
pub fn bif_prim_file_sync_1_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 1 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::sync_datasync::sync(&args[0]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:datasync/1
// ---------------------------------------------------------------------------

/// Shim for `prim_file:datasync/1`.
///
/// `prim_file:datasync(Fd) -> ok | {error, Reason}`.
/// OTP reference: `erts/preloaded/src/prim_file.erl:298`.
pub fn bif_prim_file_datasync_1_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 1 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::sync_datasync::datasync(&args[0]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:advise/4
// ---------------------------------------------------------------------------

/// Shim for `prim_file:advise/4`.
///
/// `prim_file:advise(Fd, Offset, Length, Advise) -> ok | {error, Reason}`.
/// OTP reference: `erts/preloaded/src/prim_file.erl:274`.
pub fn bif_prim_file_advise_4_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 4 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::advise_allocate::advise(&args[0], &args[1], &args[2], &args[3]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:allocate/3
// ---------------------------------------------------------------------------

/// Shim for `prim_file:allocate/3`.
///
/// `prim_file:allocate(Fd, Offset, Length) -> ok | {error, Reason}`.
/// OTP reference: `erts/preloaded/src/prim_file.erl:282`.
pub fn bif_prim_file_allocate_3_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 3 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::advise_allocate::allocate(&args[0], &args[1], &args[2]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:read_line/1
// ---------------------------------------------------------------------------

/// Shim for `prim_file:read_line/1`.
///
/// `prim_file:read_line(Fd) -> eof | {ok, Binary} | {error, Reason}`.
/// Reads bytes from the open handle up to and including the next `\n` (or EOF).
/// CRLF (`\r\n`) is normalised to `\n`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:206`.
pub fn bif_prim_file_read_line_1_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 1 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::read_line::read_line(&args[0]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:read_handle_info/1
// ---------------------------------------------------------------------------

/// Shim for `prim_file:read_handle_info/1`.
///
/// `prim_file:read_handle_info(Fd) -> {ok, #file_info{}} | {error, Posix}`.
/// fstat on the open handle, returning a `#file_info{}` with local times.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:667`.
pub fn bif_prim_file_read_handle_info_1_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 1 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::read_line::read_handle_info_1(&args[0]).map(NativeOutcome::Return) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:read_handle_info/2
// ---------------------------------------------------------------------------

/// Shim for `prim_file:read_handle_info/2`.
///
/// `prim_file:read_handle_info(Fd, Opts) -> {ok, #file_info{}} | {error, Posix}`.
/// fstat on the open handle with `{time, posix | local | universal}` option.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:669`.
pub fn bif_prim_file_read_handle_info_2_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 2 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::read_line::read_handle_info_2(&args[0], &args[1]).map(NativeOutcome::Return) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:altname/1
// ---------------------------------------------------------------------------

/// `prim_file:altname(Path) -> {ok, AltName} | {error, Posix}`.
///
/// Returns the Windows 8.3 short name (alternative filename) for `Path`.
/// On Linux and all non-Windows platforms the underlying NIF (`altname_nif/1`)
/// is not implemented and the kernel has no concept of 8.3 names; the correct
/// OTP-faithful return is `{error, enotsup}`.
///
/// OTP 29.0.1 probe:
///   `prim_file:altname("/etc/hostname") -> {error, enotsup}`
///   `prim_file:altname("/no/such/path") -> {error, enotsup}`
///
/// Reference: `erts/preloaded/src/prim_file.erl:842` `altname/1` ->
///   `altname_nif/1` -- on Linux the NIF is not compiled in and the
///   `erts/emulator/nifs/unix/unix_prim_file.c` does not implement
///   `efile_altname`; the NIF returns `ENOTSUP`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "altname", arity = 1, cost = 1)]
pub fn bif_prim_file_altname_1(_path: Term) -> Result<Term, Exception> {
    Ok(error_named_reason("enotsup"))
}

// ---------------------------------------------------------------------------
// prim_file:copy/3
// ---------------------------------------------------------------------------

/// `prim_file:copy(Source, Dest, Length) -> {ok, BytesCopied} | {error, Reason}`.
///
/// Copies at most `Length` bytes from the open file `Source` to the open file
/// `Dest`. `Length` is a non-negative integer or the atom `infinity` (copy to
/// EOF). Returns `{ok, BytesCopied}` or `{error, Reason}`.
///
/// Both `Source` and `Dest` must be `#file_descriptor{module=prim_file}`
/// handles returned by `prim_file:open/2`. The current seek position of each
/// handle is used and advanced as data flows, matching the behaviour of OTP's
/// `file:copy_opened_int/4` which calls `file:read/2` + `file:write/2` on the
/// live handles.
///
/// On Linux: tries `copy_file_range(2)` first (zero-copy kernel path); falls
/// back to a read/write loop on `ENOSYS` / `EXDEV`. On non-Linux: read/write
/// loop with 128 KB chunks.
///
/// OTP references:
/// - `erts/preloaded/src/prim_file.erl:124` `copy/3`.
/// - `lib/kernel/src/file.erl:2141` `copy_opened_int/4`.
pub fn bif_prim_file_copy_3_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 3 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::copy::copy(&args[0], &args[1], &args[2]) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// prim_file:sendfile/8
// ---------------------------------------------------------------------------

/// Shim for `prim_file:sendfile/8` (hand-written to avoid the clippy
/// `too_many_arguments` lint that the `#[bif]` macro cannot suppress on an
/// 8-arity function body).
///
/// Zero-copy file-to-socket transfer. On Linux uses `sendfile(2)` via
/// `rustix::fs::sendfile`; falls back to a chunked `pread` + `write` loop on
/// other platforms. Returns `{ok, BytesSent}` or `{error, Reason}`.
///
/// The supported OTP clause (`prim_file.erl:420`) requires `[], []` for
/// `Headers` and `Trailers`; any other value returns `{error, enotsup}`.
/// `Bytes = 0` means "send from Offset to EOF" (OTP `sendfile_1/4:767`).
///
/// OTP references:
/// - `erts/preloaded/src/prim_file.erl:420` `sendfile/8`.
/// - `erts/preloaded/src/prim_inet.erl:735` `sendfile/4`.
///
/// The shim signature matches `BifFn` (`fn(&[Term]) -> Result<NativeOutcome, Exception>`).
/// `dispatch.rs` registers this directly in `BIF_REGISTRY`.
pub fn bif_prim_file_sendfile_8_shim(args: &[Term]) -> NativeOutcome {
    if args.len() != 8 {
        return NativeOutcome::Except(Exception::badarg_no_interner());
    }
    match crate::sendfile::sendfile(
        &args[0], &args[1], &args[2], &args[3], &args[4], &args[5], &args[6], &args[7],
    ) {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}
