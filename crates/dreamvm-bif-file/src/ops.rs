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
//! - `prim_file:read_file/1`: `{ok, Binary} | {error, Posix}`.
//! - `prim_file:read_file_info/1`: `{ok, #file_info{}} | {error, Posix}`,
//!   posix-integer times.
//! - `prim_file:list_dir/1`: `{ok, [Charlist]} | {error, Posix}` with
//!   `SkipInvalid=true` (the OTP `+fnuw` default).
//! - `prim_file:get_cwd/0`: `{ok, Charlist} | {error, Posix}`, routed through
//!   `fs_ops::cwd_raw()`.
//! - `prim_file:get_device_cwd_nif/1`: `{error, enotsup}` on Unix for a drive
//!   index that fits C `int`; malformed indices raise `badarg`.
//! - `prim_file:set_cwd/1`: `ok | {error, Posix}`.
//! - `erl_prim_loader:read_file/1`: `{ok, Bin} | error`. The `error` is the
//!   bare-atom failure shape of the gen_server query API, not a posix tuple.
//!
//! Write side (each `ok | {error, Posix}` unless noted):
//!
//! - `prim_file:write_file/{2,3}`: whole-file write (`/3` honours `append` and
//!   `exclusive` modes).
//! - `prim_file:delete/1`, `rename/2`, `make_dir/1`, `del_dir/1`,
//!   `make_link/2`, `make_symlink/2`.
//! - `prim_file:read_link/1`: `{ok, Charlist} | {error, Posix}`.
//! - `prim_file:read_link_info/{1,2}`: `{ok, #file_info{}} | {error, Posix}`
//!   (lstat).
//! - `prim_file:open/2`: `{ok, #file_descriptor{}} | {error, Posix}`.
//! - `prim_file:write/2`, `close/1`: write to / close an open handle.
//! - `prim_file:write_file_info/{2,3}`: `ok | {error, Posix | badarg}`.

use std::env;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::TimeZone as _;
use dreamvm_bif_traits::EnvOps;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall};
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::cancel::CancelToken;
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

fn atom_term(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static atom"))
}

// Reduction costs are inlined into the #[bif(..., cost = N)] attributes and
// into the BIF_REGISTRY entries in dispatch.rs. No separate constants needed.

// ---------------------------------------------------------------------------
// file:native_name_encoding/0
// ---------------------------------------------------------------------------

/// `file:native_name_encoding() -> latin1 | utf8`.
///
/// OTP's `file:native_name_encoding/0` reports the encoding the runtime uses
/// for filenames at the BEAM/OS boundary. The Erlang body is
/// `erlang:nif_error(undef)`; the real value comes from
/// `file_native_name_encoding_0`, which returns the encoding ERTS resolved at
/// boot (`erts_init_sys_common_misc`).
///
/// DREAM mirrors that: the boot path resolves the `+fnl`/`+fnu[wie]`/
/// `+fna[wie]` request and installs it via
/// [`crate::set_native_name_encoding`]. When no `+fn*` flag is given the
/// override stays unset and this BIF falls back to the locale probe (the OTP
/// auto / `+fna` path): `utf8` on a UTF-8 Linux locale, preserving today's
/// behaviour.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

/// Selected lexical `file:native_name_encoding/0` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "file", name = "native_name_encoding", arity = 0, cost = 1)]
pub fn bif_file_native_name_encoding_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let atom = match crate::encoding::resolve_native_name_encoding() {
        crate::NativeNameEncoding::Utf8 => erly_symbols::Atom::known("utf8"),
        crate::NativeNameEncoding::Latin1 => erly_symbols::Atom::known("latin1"),
    };
    call.return_atom(args, atom).unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected filename-encoding return leaves the exception terminal available")
    })
}

// ---------------------------------------------------------------------------
// prim_file:read_file/1
// ---------------------------------------------------------------------------

/// `prim_file:read_file(Filename) -> {ok, Binary} | {error, Posix}`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_file", arity = 1, cost = 10)]
pub fn bif_prim_file_read_file_1(filename: Term) -> Result<NativeOutcome, Exception> {
    let Ok(path) = extract_path(&filename) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_read_file(&path, &token),
            |result| match result {
                BlockingIo::Ok(bytes) => ok_binary(bytes),
                BlockingIo::Posix(posix) => error_posix(posix),
                BlockingIo::Closed => error_named_reason("closed"),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_read_file(&path, &token),
            |result| match result {
                BlockingIo::Ok(bytes) => crate::reply::selected_ok_binary(bytes),
                BlockingIo::Posix(posix) => crate::reply::selected_error_posix(posix),
                BlockingIo::Closed => crate::reply::selected_error_named_reason("closed"),
            },
        )
    }
}

// ---------------------------------------------------------------------------
// prim_file:read_file_info/1
// ---------------------------------------------------------------------------

/// `prim_file:read_file_info(Filename) -> {ok, #file_info{}} | {error, Posix}`.
///
/// OTP defaults to `{time, local}`; the three time fields come back as
/// `{{Y,M,D},{H,M,S}}` in the system's local timezone.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_file_info", arity = 1, cost = 5)]
pub fn bif_prim_file_read_file_info_1(filename: Term) -> Result<NativeOutcome, Exception> {
    read_file_info_with_time_opt(&filename, TimeOpt::Known(FileTimeFormat::Local))
}

// ---------------------------------------------------------------------------
// prim_file:read_file_info/2
// ---------------------------------------------------------------------------

/// `prim_file:read_file_info(Filename, Opts) -> {ok, #file_info{}} | {error, Posix}`.
///
/// `Opts` carries `{time, posix | local | universal}` (default `local`). The
/// `time` value selects the encoding of the `atime` / `mtime` / `ctime`
/// fields; other `Opts` entries are inert. An unrecognised `{time, Atom}`
/// yields `{error, badarg}` (stat runs first, consistent with OTP's
/// `from_posix_seconds/2` raising `function_clause` for an unknown `TimeType`
/// inside `read_info_1`'s `catch error:_ -> {error, badarg}` handler).
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_file_info", arity = 2, cost = 5)]
pub fn bif_prim_file_read_file_info_2(
    filename: Term,
    opts: Term,
) -> Result<NativeOutcome, Exception> {
    read_file_info_with_time_opt(&filename, time_opt_from_opts(&opts)?)
}

/// Stat an existing file and render the `#file_info{}` reply with the given
/// `TimeOpt`.
///
/// OTP stat-first ordering:
/// - The stat (`read_info_nif`) runs before `adjust_times`.
/// - A missing path returns `{error, enoent}` regardless of `time` option.
/// - `adjust_times(FileInfo, TimeType)` for any non-`posix` `TimeType` calls
///   `from_posix_seconds/2`, which has clauses only for `local` / `universal`;
///   an unrecognised `TimeType` raises `function_clause`, caught by
///   `read_info_1` as `{error, badarg}`.
///
/// DREAM delegates time rendering to `erly_file_host_core::fs_ops::read_file_info`
/// with the resolved `FileTimeFormat` rather than doing a chrono conversion
/// post-stat. This matches erly's `localtime_r`-backed local-time rendering
/// (chrono's `Local` may fall back to UTC on a missing `TZ`, diverging from
/// OTP; erly's implementation uses `localtime_r` directly as C BEAM does).
fn read_file_info_with_time_opt(
    filename: &Term,
    time_opt: TimeOpt,
) -> Result<NativeOutcome, Exception> {
    // OTP source: `prim_file_nif.c::read_info_nif` returns `{error, badarg}`
    // for a non-path argument; callers that only pattern-match on `{error, _}`
    // (e.g. `filelib:do_is_file`) must not see a raised exception here.
    let Ok(path) = extract_path(filename) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };

    // Stat first.  If the path does not exist, return `{error, enoent}` (or
    // the appropriate posix code) regardless of `time_opt`.
    let (fmt, badarg_on_success) = match time_opt {
        TimeOpt::Known(f) => (f, false),
        // Badarg: stat first, fail with badarg only if stat succeeds.
        // Pass `FileTimeFormat::Posix` to minimise work when we'll discard the result.
        TimeOpt::Badarg => (FileTimeFormat::Posix, true),
    };

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| fs_ops::read_file_info(&path, fmt),
            move |result| match result {
                Ok(_) if badarg_on_success => error_named_reason("badarg"),
                Ok(info) => ok_file_info(info),
                Err(posix) => error_posix(posix),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| fs_ops::read_file_info(&path, fmt),
            move |result| match result {
                Ok(_) if badarg_on_success => crate::reply::selected_error_named_reason("badarg"),
                Ok(info) => crate::reply::selected_ok_file_info(info),
                Err(posix) => crate::reply::selected_error_posix(posix),
            },
        )
    }
}

/// Render metadata for a path owned by an immutable virtual archive.
///
/// `info` is `None` when the path is below the archive's virtual root but has
/// no file or directory entry. Option parsing and error order match
/// `prim_file:read_file_info/{1,2}`: a malformed options list raises before the
/// stat result is considered, an unknown time value returns `badarg` only for
/// an existing path, and a missing path returns `enoent`.
///
/// # Errors
///
/// Returns `Err(Exception::function_clause_no_interner())` when `opts` is
/// not a proper list (mirrors the `function_clause` OTP's
/// `prim_file:read_file_info/2` raises for a malformed `Opts` argument via
/// `time_opt_from_opts`). An unrecognised `{time, _}` value or a missing
/// path is reported through the `Ok` return (`{error, badarg}` /
/// `{error, enoent}`), not this error path.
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
/// - `Known(fmt)`: `posix`, `local`, or `universal`.
/// - `Badarg`: the `{time, _}` entry is present but the value is not one of
///   the three recognised atoms. OTP's `adjust_times/2` routes any non-`posix`
///   `TimeType` to `from_posix_seconds/2`, which has no clause for an unknown
///   `TimeType`, so it raises `function_clause` which is caught by
///   `read_info_1`'s outer `catch error:_ -> {error, badarg}`.
pub(crate) enum TimeOpt {
    Known(FileTimeFormat),
    Badarg,
}

/// Resolve the `{time, _}` entry from `Opts`, defaulting to `local`.
///
/// OTP `read_file_info/2` (and `read_link_info/2`) evaluate
/// `proplist_get_value(time, Opts, local)` as a *call argument*, so it runs
/// before the body's `try`/`catch` and is NOT demoted to `{error, badarg}`.
/// `proplist_get_value/3` is defined only over `[]` and cons cells:
///
/// ```erlang
/// proplist_get_value(_Key, [], Default) -> Default;
/// proplist_get_value(Key, [{Key, Value} | _], _Default) -> Value;
/// proplist_get_value(Key, [Key | _], _Default) -> true;
/// proplist_get_value(Key, [_Other | Rest], Default) -> proplist_get_value(Key, Rest, Default).
/// ```
///
/// So a non-list `Opts` (atom, tuple, integer, ...) or an improper tail
/// reached mid-traversal matches no clause and raises `function_clause`.
/// A proper list whose entries do not match `{time, _}` falls through to the
/// `local` default.
///
/// An unrecognised time value (e.g. `{time, bogus}`) is returned as
/// `Ok(TimeOpt::Badarg)`: the stat runs first, and only if it succeeds does
/// `adjust_times` raise `function_clause` and surface `{error, badarg}`. A
/// missing path therefore returns `{error, enoent}` even when the time option
/// is bogus (stat-first ordering).
///
/// A *bare* `time` atom in the list takes the same route: the third clause
/// resolves it to the flag value `true`, which is not a time type either, so
/// `[time]` and `[{time, bogus}]` land on the same `{error, badarg}`.
///
/// We mirror that exactly: `Err(function_clause)` for the no-clause cases,
/// `Ok(TimeOpt::Badarg)` for a bare `time` key or an unrecognised time value,
/// `Ok(TimeOpt::Known(fmt))` otherwise.
pub(crate) fn time_opt_from_opts(opts: &Term) -> Result<TimeOpt, Exception> {
    let mut cur = opts;
    loop {
        match cur.view() {
            // proplist_get_value(_, [], Default) -> Default.
            ReprView::Nil => return Ok(TimeOpt::Known(FileTimeFormat::Local)),
            ReprView::Cons(pair_h, pair_t) => {
                // Match a bare `time` key (the `[Key | _Rest] -> true` clause).
                // `true` is not a time type: `adjust_times/2` passes it to
                // `from_posix_seconds/2`, which has clauses only for `universal`
                // and `local` (`prim_file.erl:909-912`), so it raises
                // `function_clause` on the same path an unknown `{time, Atom}`
                // takes -- after the stat, per the ordering documented above.
                if let ReprView::Atom(key) = pair_h.view()
                    && key.atom().as_str() == "time"
                {
                    return Ok(TimeOpt::Badarg);
                }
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
/// OTP's `prim_file:list_dir/1` calls `list_dir_1(Name, true)`
/// (`SkipInvalid=true`). `fs_ops::list_dir` returns the raw bytes of every
/// entry; [`ok_dir_names`] renders each through the boot-installed filename
/// encoding (`file:native_name_encoding/0`): under `+fnu` a valid-UTF-8 name is
/// a code-point charlist and an undecodable name is handled per the
/// `+fn{u,a}{w,i,e}` warning mode. It is warned then dropped under
/// `+fnuw`/default ([`InvalidName::Warning`]), silently dropped under `+fnui`
/// ([`InvalidName::Skip`]), or the whole call fails with
/// `{error, {no_translation, RawName}}` under `+fnue`
/// ([`list_dir_invalid_name`] yields [`InvalidName::Error`]). Under `+fnl`
/// every name is a per-byte latin-1 charlist.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "list_dir",
    arity = 1,
    cost = 5,
    wants_env = true
)]
pub fn bif_prim_file_list_dir_1(
    env: &mut dyn EnvOps,
    dirname: Term,
) -> Result<NativeOutcome, Exception> {
    let Ok(path) = extract_path(&dirname) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };

    let caller = env.self_pid();
    let group_leader = env.group_leader();
    if dreamvm_resources::async_bif::owning_pid_attribution().is_none() {
        return Ok(NativeOutcome::Return(match fs_ops::list_dir(&path) {
            Ok(names) => ok_dir_names_with_warning(names, list_dir_invalid_name(), |raw_name| {
                send_filename_warning(env, raw_name)
            }),
            Err(posix) => error_posix(posix),
        }));
    }

    crate::trap::trap_io_cancellable_build(
        move |token| blocking_list_dir(&path, &token),
        move |result| match result {
            BlockingIo::Ok(names) => {
                ok_dir_names_with_warning(names, list_dir_invalid_name(), |raw_name| {
                    let event = filename_warning_event(&caller, &group_leader, raw_name);
                    let logger = atom_term("logger");
                    let _ = dreamvm_resources::native_trap::stage_resume_send(
                        caller.clone(),
                        logger,
                        event,
                    );
                })
            }
            BlockingIo::Posix(posix) => error_posix(posix),
            BlockingIo::Closed => error_named_reason("closed"),
        },
    )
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
    let event = filename_warning_event(&env.self_pid(), &env.group_leader(), raw_name);
    let _ = env.send(&atom_term("logger"), event);
}

fn filename_warning_event(
    caller: &dreamvm_term::Pid,
    group_leader: &dreamvm_term::Pid,
    raw_name: &[u8],
) -> Term {
    let charlist = |text: &str| {
        text.chars().rev().fold(Term::nil(), |tail, ch| {
            Term::cons(Term::int(ch as i64), tail)
        })
    };
    let time_us = filename_warning_time_us();
    let error_logger = Term::map_from_pairs(vec![(atom_term("tag"), atom_term("warning_msg"))]);
    let metadata = Term::map_from_pairs(vec![
        (atom_term("pid"), Term::from(caller.clone())),
        (atom_term("gl"), Term::from(group_leader.clone())),
        (atom_term("time"), Term::int(time_us)),
        (atom_term("error_logger"), error_logger),
    ]);
    let raw_names = Term::cons(Term::binary(raw_name.to_vec()), Term::nil());
    Term::tuple(vec![
        atom_term("log"),
        atom_term("warning"),
        charlist("Non-unicode filename ~p ignored\n"),
        raw_names,
        metadata,
    ])
}

fn filename_warning_time_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_micros().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// prim_file:list_dir_all/1
// ---------------------------------------------------------------------------

/// `prim_file:list_dir_all(Dirname) -> {ok, [Charlist | Binary]} | {error, Posix}`.
///
/// Like `list_dir/1` but `SkipInvalid=false`: OTP's `prim_file:list_dir_all/1`
/// calls `list_dir_1(Name, false)` and returns every entry, falling back to
/// the raw `binary()` name for entries that cannot be decoded (the
/// `SkipInvalid =:= false` clause of `list_dir_convert/3`).
///
/// [`ok_dir_names`] with [`InvalidName::KeepAsBinary`] renders each entry
/// through the boot-installed filename encoding: a valid name is a charlist
/// (code points under `+fnu`, per-byte under `+fnl`) and an undecodable name
/// under `+fnu` comes back as a raw `binary()`, byte-identical to `list_dir/1`
/// on the UTF-8 common case, differing only on the rare undecodable name (raw
/// binary here, dropped there).
#[dreamvm_bif_macro::bif(module = "prim_file", name = "list_dir_all", arity = 1, cost = 5)]
pub fn bif_prim_file_list_dir_all_1(dirname: Term) -> Result<NativeOutcome, Exception> {
    let Ok(path) = extract_path(&dirname) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_list_dir(&path, &token),
            |result| match result {
                BlockingIo::Ok(names) => ok_dir_names(names, InvalidName::KeepAsBinary),
                BlockingIo::Posix(posix) => error_posix(posix),
                BlockingIo::Closed => error_named_reason("closed"),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_list_dir(&path, &token),
            |result| match result {
                BlockingIo::Ok(names) => {
                    crate::reply::selected_ok_dir_names(names, InvalidName::KeepAsBinary)
                }
                BlockingIo::Posix(posix) => crate::reply::selected_error_posix(posix),
                BlockingIo::Closed => crate::reply::selected_error_named_reason("closed"),
            },
        )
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
pub fn bif_prim_file_get_cwd_0() -> Result<NativeOutcome, Exception> {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| fs_ops::cwd_raw().map_err(|error| io_error_to_posix(&error)),
            |result| match result {
                Ok(path) => ok_charlist(path.as_os_str().as_encoded_bytes()),
                Err(posix) => error_posix(posix),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| fs_ops::cwd_raw().map_err(|error| io_error_to_posix(&error)),
            |result| match result {
                Ok(path) => crate::reply::selected_ok_charlist(path.as_os_str().as_encoded_bytes()),
                Err(posix) => crate::reply::selected_error_posix(posix),
            },
        )
    }
}

// prim_file:get_device_cwd_nif/1

/// `prim_file:get_device_cwd_nif(Drive) -> {error, enotsup}` on Unix.
///
/// `prim_file:get_cwd/1` owns the public drive-string validation and converts
/// `[Letter, $:]` to the one-based integer accepted here. OTP's common NIF
/// wrapper uses `enif_get_int`, so an integer outside C `int` or any
/// non-integer raises `badarg` before the host implementation runs. The Unix
/// backend then reports `ENOTSUP` for every admitted drive index.
///
/// OTP's Windows backend implements per-drive current directories. This
/// entry is Unix-only because DREAM's file host boundary currently supports
/// Unix; it does not claim the Unix answer as Windows behavior.
#[cfg(unix)]
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "get_device_cwd_nif",
    arity = 1,
    cost = 1,
    visibility = "private_nif"
)]
pub fn bif_prim_file_get_device_cwd_nif_1(drive: Term) -> Result<Term, Exception> {
    let ReprView::Int(drive) = drive.view() else {
        return Err(Exception::badarg_no_interner());
    };
    std::ffi::c_int::try_from(drive).map_err(|_| Exception::badarg_no_interner())?;
    Ok(error_named_reason("enotsup"))
}

// ---------------------------------------------------------------------------
// prim_file:set_cwd/1
// ---------------------------------------------------------------------------

/// `prim_file:set_cwd(Dirname) -> ok | {error, Posix}`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "set_cwd", arity = 1, cost = 1)]
pub fn bif_prim_file_set_cwd_1(dirname: Term) -> Result<NativeOutcome, Exception> {
    let Ok(path) = extract_path(&dirname) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    trap_posix_unit(move || env::set_current_dir(&path).map_err(|e| io_error_to_posix(&e)))
}

// ---------------------------------------------------------------------------
// erl_prim_loader:read_file/1
// ---------------------------------------------------------------------------

/// `erl_prim_loader:read_file(Filename) -> {ok, Bin} | error`.
///
/// The gen_server's external API. Delegates to `prim_file:read_file/1` and
/// downgrades any `{error, Posix}` to the bare `error` atom that
/// `erl_prim_loader` returns to its callers (the `check_file_result`
/// wrapper collapses every failure into `error`).
///
/// A malformed filename takes the same route to `error` rather than raising:
/// `prim_file:read_file/1`'s `try ... catch error:badarg -> {error, badarg}`
/// (`prim_file.erl:564-570`) turns it into a value, which
/// `check_file_result(_, _, {error, _}) -> error`
/// (`erl_prim_loader.erl:470-471`) then collapses. Probed on OTP 29.0.5:
/// `erl_prim_loader:read_file([a,b])` -> `error`.
#[dreamvm_bif_macro::bif(module = "erl_prim_loader", name = "read_file", arity = 1, cost = 10)]
pub fn bif_erl_prim_loader_read_file_1(filename: Term) -> Result<NativeOutcome, Exception> {
    let Ok(path) = extract_path(&filename) else {
        return Ok(NativeOutcome::Return(error_atom()));
    };
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_read_file(&path, &token),
            |result| match result {
                BlockingIo::Ok(bytes) => ok_binary(bytes),
                BlockingIo::Posix(_) | BlockingIo::Closed => error_atom(),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_read_file(&path, &token),
            |result| match result {
                BlockingIo::Ok(bytes) => crate::reply::selected_ok_binary(bytes),
                BlockingIo::Posix(_) | BlockingIo::Closed => crate::reply::selected_error_atom(),
            },
        )
    }
}

/// `erl_prim_loader:get_file(Filename) -> {ok, Bin, FullName} | error`.
#[dreamvm_bif_macro::bif(module = "erl_prim_loader", name = "get_file", arity = 1, cost = 10)]
pub fn bif_erl_prim_loader_get_file_1(filename: Term) -> Result<NativeOutcome, Exception> {
    let Ok(path) = extract_path(&filename) else {
        return Ok(NativeOutcome::Return(error_atom()));
    };
    let full_name = path.as_os_str().as_encoded_bytes().to_vec();
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_read_file(&path, &token),
            move |result| match result {
                BlockingIo::Ok(bytes) => Term::tuple(vec![
                    atom_term("ok"),
                    Term::binary(bytes),
                    crate::reply::bytes_to_charlist(&full_name),
                ]),
                BlockingIo::Posix(_) | BlockingIo::Closed => error_atom(),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_read_file(&path, &token),
            move |result| match result {
                BlockingIo::Ok(bytes) => crate::trap::FileReply::tuple([
                    crate::trap::FileReply::ok(),
                    crate::trap::FileReply::binary(bytes),
                    crate::trap::FileReply::charlist(&full_name),
                ]),
                BlockingIo::Posix(_) | BlockingIo::Closed => crate::reply::selected_error_atom(),
            },
        )
    }
}

/// `erl_prim_loader:list_dir(Dirname) -> {ok, Names} | error`.
#[dreamvm_bif_macro::bif(module = "erl_prim_loader", name = "list_dir", arity = 1, cost = 5)]
pub fn bif_erl_prim_loader_list_dir_1(dirname: Term) -> Result<NativeOutcome, Exception> {
    let Ok(path) = extract_path(&dirname) else {
        return Ok(NativeOutcome::Return(error_atom()));
    };
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_list_dir(&path, &token),
            |result| match result {
                BlockingIo::Ok(names) => ok_dir_names(names, InvalidName::Skip),
                BlockingIo::Posix(_) | BlockingIo::Closed => error_atom(),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_list_dir(&path, &token),
            |result| match result {
                BlockingIo::Ok(names) => {
                    crate::reply::selected_ok_dir_names(names, InvalidName::Skip)
                }
                BlockingIo::Posix(_) | BlockingIo::Closed => crate::reply::selected_error_atom(),
            },
        )
    }
}

/// `erl_prim_loader:read_file_info(Filename) -> {ok, FileInfo} | error`.
#[dreamvm_bif_macro::bif(
    module = "erl_prim_loader",
    name = "read_file_info",
    arity = 1,
    cost = 5
)]
pub fn bif_erl_prim_loader_read_file_info_1(filename: Term) -> Result<NativeOutcome, Exception> {
    let Ok(path) = extract_path(&filename) else {
        return Ok(NativeOutcome::Return(error_atom()));
    };
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| fs_ops::read_file_info(&path, FileTimeFormat::Local),
            |result| match result {
                Ok(info) => ok_file_info(info),
                Err(_) => error_atom(),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| fs_ops::read_file_info(&path, FileTimeFormat::Local),
            |result| match result {
                Ok(info) => crate::reply::selected_ok_file_info(info),
                Err(_) => crate::reply::selected_error_atom(),
            },
        )
    }
}

/// `erl_prim_loader:get_cwd() -> {ok, Cwd} | error`.
#[dreamvm_bif_macro::bif(module = "erl_prim_loader", name = "get_cwd", arity = 0, cost = 1)]
pub fn bif_erl_prim_loader_get_cwd_0() -> Result<NativeOutcome, Exception> {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| fs_ops::cwd_raw().map_err(|error| io_error_to_posix(&error)),
            |result| match result {
                Ok(path) => ok_charlist(path.as_os_str().as_encoded_bytes()),
                Err(_) => error_atom(),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| fs_ops::cwd_raw().map_err(|error| io_error_to_posix(&error)),
            |result| match result {
                Ok(path) => crate::reply::selected_ok_charlist(path.as_os_str().as_encoded_bytes()),
                Err(_) => crate::reply::selected_error_atom(),
            },
        )
    }
}

// ---------------------------------------------------------------------------
// prim_file:write_file/2
// ---------------------------------------------------------------------------

/// `file:write_file(Filename, Bytes) -> ok | {error, Posix | badarg}`.
///
/// The public wrapper validates the filename and materializes `Bytes` before
/// opening. Keeping that work in this registered BIF makes validation,
/// allocation, and the write one accounted dispatch operation.
#[dreamvm_bif_macro::bif(module = "file", name = "write_file", arity = 2, cost = 10)]
pub fn bif_file_write_file_2(filename: Term, bytes: Term) -> Result<NativeOutcome, Exception> {
    let Ok(path) = extract_path(&filename) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    let Some(data) = flatten_iolist(&bytes) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    trap_whole_file_write(path, Some(data), false, false)
}

/// `file:write_file(Filename, Bytes, Modes) -> ok | {error, Posix | badarg}`.
///
/// OTP's guarded public clause rejects a non-list `Modes` before inspecting
/// `Bytes`. For a proper list it validates and materializes the iodata before
/// path conversion, mode parsing, or opening the target.
#[dreamvm_bif_macro::bif(module = "file", name = "write_file", arity = 3, cost = 10)]
pub fn bif_file_write_file_3(
    filename: Term,
    bytes: Term,
    modes: Term,
) -> Result<NativeOutcome, Exception> {
    if !is_proper_list(&modes) {
        return Err(Exception::function_clause_no_interner());
    }
    let Some(data) = flatten_iolist(&bytes) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    let Ok(path) = extract_path(&filename) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    let (append, exclusive) = parse_write_modes(&modes)?;
    trap_whole_file_write(path, Some(data), append, exclusive)
}

/// `prim_file:write_file(Filename, Bytes) -> ok | {error, Posix | badarg}`.
///
/// Whole-file write: creates or overwrites the file at `Filename` with the
/// contents of the iolist `Bytes`.
///
/// OTP opens (and therefore creates or truncates) the file before validating
/// `Bytes` in `write/2`. That ordering is observable for malformed iodata:
/// an unavailable path wins over `badarg`, while a writable path has already
/// been created or truncated when `badarg` is returned.
///
/// OTP reference: `prim_file:write_file/2` (open + write + close).
#[dreamvm_bif_macro::bif(module = "prim_file", name = "write_file", arity = 2, cost = 10)]
pub fn bif_prim_file_write_file_2(filename: Term, bytes: Term) -> Result<NativeOutcome, Exception> {
    prim_write_file_2(filename, bytes)
}

fn prim_write_file_2(filename: Term, bytes: Term) -> Result<NativeOutcome, Exception> {
    let Ok(path) = extract_path(&filename) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    let data = flatten_iolist(&bytes);
    trap_whole_file_write(path, data, false, false)
}

// ---------------------------------------------------------------------------
// prim_file:write_file/3
// ---------------------------------------------------------------------------

/// `prim_file:write_file(Filename, Bytes, Modes) -> ok | {error, Posix | badarg}`.
///
/// Whole-file write with mode list. OTP's `prim_file:write_file/3` opens
/// with `[write, binary | Modes]` then writes the full iolist. The `Modes`
/// list can carry `append` (append instead of overwrite) and `exclusive`
/// (fail if the file exists, `O_EXCL`).
///
/// This is the private helper behind exported `prim_file:write_file/2` in
/// pinned OTP. DREAM registers it because the `file:write_file/3` fast path
/// needs the mode-aware operation. It deliberately keeps the helper's
/// open-before-write ordering; the public `file:*` wrapper validates iodata
/// first.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "write_file", arity = 3, cost = 10)]
pub fn bif_prim_file_write_file_3(
    filename: Term,
    bytes: Term,
    modes: Term,
) -> Result<NativeOutcome, Exception> {
    prim_write_file_3(filename, bytes, modes)
}

fn prim_write_file_3(filename: Term, bytes: Term, modes: Term) -> Result<NativeOutcome, Exception> {
    let Ok(path) = extract_path(&filename) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };

    // Inspect mode list for `append` or `exclusive`. All other atoms are
    // inert (consistent with `build_fd_data`'s `_Ignored` arm in OTP).
    let (append_mode, exclusive_mode) = parse_write_modes(&modes)?;
    let data = flatten_iolist(&bytes);
    trap_whole_file_write(path, data, append_mode, exclusive_mode)
}

enum BlockingIo<T> {
    Ok(T),
    Posix(PosixError),
    Closed,
}

enum WholeFileWrite {
    Ok,
    Posix(PosixError),
    Badarg,
    Closed,
}

fn blocking_read_file(path: &Path, token: &CancelToken) -> BlockingIo<Vec<u8>> {
    if token.is_cancelled() {
        return BlockingIo::Closed;
    }
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) => return BlockingIo::Posix(io_error_to_posix(&error)),
    };
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        if token.is_cancelled() {
            return BlockingIo::Closed;
        }
        match file.read(&mut chunk) {
            Ok(0) => return BlockingIo::Ok(bytes),
            Ok(read) => bytes.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return BlockingIo::Posix(io_error_to_posix(&error)),
        }
    }
}

fn blocking_list_dir(path: &Path, token: &CancelToken) -> BlockingIo<Vec<Vec<u8>>> {
    if token.is_cancelled() {
        return BlockingIo::Closed;
    }
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) => return BlockingIo::Posix(io_error_to_posix(&error)),
    };
    let mut names = Vec::new();
    for entry in entries {
        if token.is_cancelled() {
            return BlockingIo::Closed;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => return BlockingIo::Posix(io_error_to_posix(&error)),
        };
        names.push(os_name_bytes(&entry.file_name()));
    }
    BlockingIo::Ok(names)
}

/// Complete one selected directory listing as a host-only resume terminal.
///
/// The worker retains only the canonical caller identity and raw filesystem
/// bytes. Filename warnings stay as purpose-specific descriptions until the
/// scheduler prepares their current group-leader and timestamp metadata.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn blocking_selected_list_dir(
    path: &Path,
    caller: &dreamvm_term::Pid,
    invalid_name: crate::reply::InvalidName,
    encoding: crate::NativeNameEncoding,
    token: &CancelToken,
) -> crate::trap::FileTrapTerminal {
    match blocking_list_dir(path, token) {
        BlockingIo::Ok(names) => {
            let result = crate::reply::selected_list_dir_reply_in_encoding(
                names,
                invalid_name,
                encoding,
                |raw_name| dreamvm_error::FilenameWarning::new(caller.clone(), raw_name),
            );
            crate::trap::FileTrapTerminal::PrimFileListDir {
                reply: result.reply,
                warnings: result.warnings,
            }
        }
        BlockingIo::Posix(posix) => {
            crate::trap::FileTrapTerminal::Return(crate::reply::selected_error_posix(posix))
        }
        BlockingIo::Closed => crate::trap::FileTrapTerminal::Return(
            crate::reply::selected_error_named_reason("closed"),
        ),
    }
}

#[cfg(unix)]
fn os_name_bytes(name: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    name.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_name_bytes(name: &std::ffi::OsStr) -> Vec<u8> {
    name.to_string_lossy().into_owned().into_bytes()
}

fn trap_whole_file_write(
    path: std::path::PathBuf,
    data: Option<Vec<u8>>,
    append: bool,
    exclusive: bool,
) -> Result<NativeOutcome, Exception> {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_whole_file_write(&path, data, append, exclusive, &token),
            |result| match result {
                WholeFileWrite::Ok => ok_atom(),
                WholeFileWrite::Posix(posix) => error_posix(posix),
                WholeFileWrite::Badarg => error_named_reason("badarg"),
                WholeFileWrite::Closed => error_named_reason("closed"),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |token| blocking_whole_file_write(&path, data, append, exclusive, &token),
            |result| match result {
                WholeFileWrite::Ok => crate::reply::selected_ok_atom(),
                WholeFileWrite::Posix(posix) => crate::reply::selected_error_posix(posix),
                WholeFileWrite::Badarg => crate::reply::selected_error_named_reason("badarg"),
                WholeFileWrite::Closed => crate::reply::selected_error_named_reason("closed"),
            },
        )
    }
}

fn blocking_whole_file_write(
    path: &Path,
    data: Option<Vec<u8>>,
    append: bool,
    exclusive: bool,
    token: &CancelToken,
) -> WholeFileWrite {
    if token.is_cancelled() {
        return WholeFileWrite::Closed;
    }
    let mut file = match handles::open_whole_file_for_write(path, append, exclusive) {
        Ok(file) => file,
        Err(posix) => return WholeFileWrite::Posix(posix),
    };
    if token.is_cancelled() {
        return WholeFileWrite::Closed;
    }
    let Some(mut remaining) = data.as_deref() else {
        return WholeFileWrite::Badarg;
    };
    while !remaining.is_empty() {
        if token.is_cancelled() {
            return WholeFileWrite::Closed;
        }
        match file.write(remaining) {
            Ok(0) => {
                let error = std::io::Error::from(ErrorKind::WriteZero);
                return WholeFileWrite::Posix(io_error_to_posix(&error));
            }
            Ok(written) => remaining = &remaining[written..],
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return WholeFileWrite::Posix(io_error_to_posix(&error)),
        }
    }
    WholeFileWrite::Ok
}

fn is_proper_list(term: &Term) -> bool {
    let mut current = term;
    loop {
        match current.view() {
            ReprView::Nil => return true,
            ReprView::Cons(_, tail) => current = tail,
            _ => return false,
        }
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
pub fn bif_prim_file_write_file_info_2(
    filename: Term,
    info: Term,
) -> Result<NativeOutcome, Exception> {
    write_file_info_with_time_opt(&filename, &info, TimeOpt::Known(FileTimeFormat::Local))
}

// ---------------------------------------------------------------------------
// prim_file:write_file_info/3
// ---------------------------------------------------------------------------

/// `prim_file:write_file_info(Filename, Info, Opts) -> ok | {error, Posix | badarg}`.
///
/// `Opts` carries `{time, posix | local | universal}` and defaults to `local`.
/// A non-list `Opts` raises `function_clause`, matching the call-argument
/// `proplist_get_value/3` evaluation in `prim_file`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "write_file_info", arity = 3, cost = 5)]
pub fn bif_prim_file_write_file_info_3(
    filename: Term,
    info: Term,
    opts: Term,
) -> Result<NativeOutcome, Exception> {
    write_file_info_with_time_opt(&filename, &info, time_opt_from_opts(&opts)?)
}

/// Apply the writable pieces of `#file_info{}` to an existing path.
///
/// OTP's `prim_file` uses only `mode`, `uid`, `gid`, `atime`, `mtime`, and
/// `ctime` from the record. DREAM follows the same conversion order, then
/// applies owner, permissions, and timestamps in that order.
fn write_file_info_with_time_opt(
    filename: &Term,
    info: &Term,
    time_opt: TimeOpt,
) -> Result<NativeOutcome, Exception> {
    let fields = parse_write_file_info_record(info)?;

    let fmt = match time_opt {
        TimeOpt::Known(fmt) => fmt,
        TimeOpt::Badarg => return Ok(NativeOutcome::Return(error_named_reason("badarg"))),
    };

    let update = match parse_write_file_info_fields(fields, fmt) {
        Some(update) => update,
        None => return Ok(NativeOutcome::Return(error_named_reason("badarg"))),
    };

    let Ok(path) = extract_path(filename) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };

    trap_posix_unit(move || apply_write_file_info(&path, update))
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

fn trap_posix_unit<F>(operation: F) -> Result<NativeOutcome, Exception>
where
    F: FnOnce() -> Result<(), PosixError> + Send + 'static,
{
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| operation(),
            |result| match result {
                Ok(()) => ok_atom(),
                Err(posix) => error_posix(posix),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| operation(),
            |result| match result {
                Ok(()) => crate::reply::selected_ok_atom(),
                Err(posix) => crate::reply::selected_error_posix(posix),
            },
        )
    }
}

// ---------------------------------------------------------------------------
// prim_file:delete/1
// ---------------------------------------------------------------------------

/// `prim_file:delete(Path) -> ok | {error, Posix}`.
///
/// OTP reference: `prim_file:delete/1`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "delete", arity = 1, cost = 5)]
pub fn bif_prim_file_delete_1(path: Term) -> Result<NativeOutcome, Exception> {
    let Ok(p) = extract_path(&path) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    trap_posix_unit(move || fs_ops::delete(&p))
}

// ---------------------------------------------------------------------------
// prim_file:rename/2
// ---------------------------------------------------------------------------

/// `prim_file:rename(Source, Destination) -> ok | {error, Posix}`.
///
/// OTP reference: `prim_file:rename/2`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "rename", arity = 2, cost = 5)]
pub fn bif_prim_file_rename_2(src: Term, dst: Term) -> Result<NativeOutcome, Exception> {
    let (Ok(from), Ok(to)) = (extract_path(&src), extract_path(&dst)) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    trap_posix_unit(move || fs_ops::rename(&from, &to))
}

// ---------------------------------------------------------------------------
// prim_file:make_dir/1
// ---------------------------------------------------------------------------

/// `prim_file:make_dir(Path) -> ok | {error, Posix}`.
///
/// Single-level mkdir (not recursive). OTP reference: `prim_file:make_dir/1`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "make_dir", arity = 1, cost = 5)]
pub fn bif_prim_file_make_dir_1(path: Term) -> Result<NativeOutcome, Exception> {
    let Ok(p) = extract_path(&path) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    trap_posix_unit(move || fs_ops::make_dir(&p))
}

// ---------------------------------------------------------------------------
// prim_file:del_dir/1
// ---------------------------------------------------------------------------

/// `prim_file:del_dir(Path) -> ok | {error, Posix}`.
///
/// Remove an empty directory. OTP reference: `prim_file:del_dir/1`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "del_dir", arity = 1, cost = 5)]
pub fn bif_prim_file_del_dir_1(path: Term) -> Result<NativeOutcome, Exception> {
    let Ok(p) = extract_path(&path) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    trap_posix_unit(move || fs_ops::del_dir(&p))
}

// ---------------------------------------------------------------------------
// prim_file:make_link/2
// ---------------------------------------------------------------------------

/// `prim_file:make_link(Existing, New) -> ok | {error, Posix}`.
///
/// Create a hard link. OTP reference: `prim_file:make_link/2`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "make_link", arity = 2, cost = 5)]
pub fn bif_prim_file_make_link_2(existing: Term, new: Term) -> Result<NativeOutcome, Exception> {
    let (Ok(e_path), Ok(n_path)) = (extract_path(&existing), extract_path(&new)) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    trap_posix_unit(move || fs_ops::make_link(&e_path, &n_path))
}

// ---------------------------------------------------------------------------
// prim_file:make_symlink/2
// ---------------------------------------------------------------------------

/// `prim_file:make_symlink(Existing, New) -> ok | {error, Posix}`.
///
/// Create a symbolic link. Unix-only (returns `{error, enotsup}` on non-Unix).
/// OTP reference: `prim_file:make_symlink/2`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "make_symlink", arity = 2, cost = 5)]
pub fn bif_prim_file_make_symlink_2(existing: Term, new: Term) -> Result<NativeOutcome, Exception> {
    let (Ok(e_path), Ok(n_path)) = (extract_path(&existing), extract_path(&new)) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    trap_posix_unit(move || fs_ops::make_symlink(&e_path, &n_path))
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
/// OTP reference: `prim_file:read_link/1` (`read_link_1(Name, false)`).
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_link", arity = 1, cost = 5)]
pub fn bif_prim_file_read_link_1(path: Term) -> Result<NativeOutcome, Exception> {
    let Ok(p) = extract_path(&path) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    read_link_trapped(p, false)
}

// ---------------------------------------------------------------------------
// prim_file:read_link_all/1
// ---------------------------------------------------------------------------

/// `prim_file:read_link_all(Path) -> {ok, Charlist | Binary} | {error, Posix}`.
///
/// Like `read_link/1` but accepts raw (non-UTF-8) names without converting to
/// `{error, einval}`. OTP reference: `prim_file:read_link_all/1`
/// (`read_link_1(Name, true)`).
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_link_all", arity = 1, cost = 5)]
pub fn bif_prim_file_read_link_all_1(path: Term) -> Result<NativeOutcome, Exception> {
    let Ok(p) = extract_path(&path) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    read_link_trapped(p, true)
}

fn read_link_trapped(
    path: std::path::PathBuf,
    accept_raw_names: bool,
) -> Result<NativeOutcome, Exception> {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| fs_ops::read_link(&path),
            move |result| match result {
                Ok(bytes) if accept_raw_names => {
                    if std::str::from_utf8(&bytes).is_ok() {
                        ok_charlist(&bytes)
                    } else {
                        ok_binary(bytes)
                    }
                }
                Ok(bytes) => ok_charlist(&bytes),
                Err(posix) => error_posix(posix),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| fs_ops::read_link(&path),
            move |result| match result {
                Ok(bytes) if accept_raw_names => {
                    if std::str::from_utf8(&bytes).is_ok() {
                        crate::reply::selected_ok_charlist(&bytes)
                    } else {
                        crate::reply::selected_ok_binary(bytes)
                    }
                }
                Ok(bytes) => crate::reply::selected_ok_charlist(&bytes),
                Err(posix) => crate::reply::selected_error_posix(posix),
            },
        )
    }
}

// ---------------------------------------------------------------------------
// prim_file:read_link_info/1
// ---------------------------------------------------------------------------

/// `prim_file:read_link_info(Path) -> {ok, #file_info{}} | {error, Posix}`.
///
/// lstat: does not follow symlinks. OTP reference: `prim_file:read_link_info/1`
/// (`read_info_nif(Path, 0)`, 0 = lstat, 1 = stat).
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_link_info", arity = 1, cost = 5)]
pub fn bif_prim_file_read_link_info_1(filename: Term) -> Result<NativeOutcome, Exception> {
    read_link_info_with_time_opt(&filename, TimeOpt::Known(FileTimeFormat::Local))
}

// ---------------------------------------------------------------------------
// prim_file:read_link_info/2
// ---------------------------------------------------------------------------

/// `prim_file:read_link_info(Path, Opts) -> {ok, #file_info{}} | {error, Posix}`.
///
/// lstat with optional `{time, posix | local | universal}`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "read_link_info", arity = 2, cost = 5)]
pub fn bif_prim_file_read_link_info_2(
    filename: Term,
    opts: Term,
) -> Result<NativeOutcome, Exception> {
    read_link_info_with_time_opt(&filename, time_opt_from_opts(&opts)?)
}

/// Lstat an existing path and render the `#file_info{}` reply with the given
/// `TimeOpt`.
///
/// Same stat-first + badarg ordering as `read_file_info_with_time_opt`.
/// OTP reference: `prim_file:read_link_info/1,2`
/// (`read_info_1(Name, 0, ...)`, 0 = lstat, 1 = stat).
fn read_link_info_with_time_opt(
    filename: &Term,
    time_opt: TimeOpt,
) -> Result<NativeOutcome, Exception> {
    let Ok(path) = extract_path(filename) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };

    let (fmt, badarg_on_success) = match time_opt {
        TimeOpt::Known(f) => (f, false),
        TimeOpt::Badarg => (FileTimeFormat::Posix, true),
    };

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| fs_ops::read_link_info(&path, fmt),
            move |result| match result {
                Ok(_) if badarg_on_success => error_named_reason("badarg"),
                Ok(info) => ok_file_info(info),
                Err(posix) => error_posix(posix),
            },
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| fs_ops::read_link_info(&path, fmt),
            move |result| match result {
                Ok(_) if badarg_on_success => crate::reply::selected_error_named_reason("badarg"),
                Ok(info) => crate::reply::selected_ok_file_info(info),
                Err(posix) => crate::reply::selected_error_posix(posix),
            },
        )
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
/// OTP reference: `prim_file:open/2` (`open_nif/2` + `make_fd/2`).
#[dreamvm_bif_macro::bif(module = "prim_file", name = "open", arity = 2, cost = 10)]
pub fn bif_prim_file_open_2(name: Term, modes: Term) -> Result<NativeOutcome, Exception> {
    let Ok(path) = extract_path(&name) else {
        return Ok(NativeOutcome::Return(error_named_reason("badarg")));
    };
    handles::open_trapped(path, &modes)
}

// ---------------------------------------------------------------------------
// prim_file:write/2
// ---------------------------------------------------------------------------

/// `prim_file:write(Fd, IOData) -> ok | {error, Posix}`.
///
/// Write `IOData` (iolist or binary) to the open file handle `Fd`. `Fd` must
/// be a `#file_descriptor{module=prim_file}` returned by `prim_file:open/2`.
///
/// OTP reference: `prim_file:write/2`.
#[dreamvm_bif_macro::bif(module = "prim_file", name = "write", arity = 2, cost = 10)]
pub fn bif_prim_file_write_2(fd: Term, data: Term) -> Result<NativeOutcome, Exception> {
    handles::write_trapped(&fd, &data)
}

// ---------------------------------------------------------------------------
// prim_file:close/1
// ---------------------------------------------------------------------------

/// `prim_file:close(Fd) -> ok | {error, Posix}`.
///
/// Close the open file handle `Fd`. Idempotent.
///
/// OTP reference: `prim_file:close/1`.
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
/// lookup / member / foldl / traverse operation. Reads an 8-byte index
/// block at `Offset` then reads the data block it points to.
///
/// OTP reference: `prim_file:ipread_s32bu_p32bu/3`.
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
/// OTP return is `{error, enotsup}` for any path.
///
/// OTP reference: `prim_file:altname/1`. On a non-Windows target the NIF is
/// not compiled in, so it returns `ENOTSUP`.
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
/// loop with chunks up to 128 KB, bounded by a smaller finite copy length.
///
/// OTP references: `prim_file:copy/3` and `file:copy_opened_int/4`.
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
/// The supported OTP clause of `prim_file:sendfile/8` requires `[], []` for
/// `Headers` and `Trailers`; any other value returns `{error, enotsup}`.
/// `Bytes = 0` means "send from Offset to EOF" (OTP's `sendfile_1/4` maps 0
/// to a whole-file sentinel).
///
/// OTP references: `prim_file:sendfile/8` and `prim_inet:sendfile/4`.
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
