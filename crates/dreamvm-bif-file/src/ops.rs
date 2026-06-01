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
//!   `prim_file.erl` `get_cwd/0`.
//! - `prim_file:set_cwd/1` -- `ok | {error, Posix}`. Reference:
//!   `prim_file.erl` `set_cwd/1`.
//! - `erl_prim_loader:read_file/1` -- `{ok, Bin} | error`. Reference:
//!   `erts/preloaded/src/erl_prim_loader.erl` `read_file/1` (the gen_server
//!   query API; `error` is the bare-atom failure shape, not a posix tuple).

use std::env;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use erly_file_host_core::{fs_ops, posix::io_error_to_posix};

use crate::path::extract_path;
use crate::reply::{
    TimeFormat, error_atom, error_posix, ok_atom, ok_binary, ok_charlist, ok_charlist_list,
    ok_file_info,
};

// ---------------------------------------------------------------------------
// Reduction costs
// ---------------------------------------------------------------------------

/// Reduction cost for `prim_file:read_file/1`.
///
/// File I/O is dominated by the OS; the BIF dispatch cost is a flat 10 to
/// account for the marshalling. The trap/resume convention can refine this
/// in a later milestone if a workload makes it measurable.
pub const PRIM_FILE_READ_FILE_COST: u32 = 10;
/// Reduction cost for `prim_file:read_file_info/1`.
pub const PRIM_FILE_READ_FILE_INFO_COST: u32 = 5;
/// Reduction cost for `prim_file:list_dir/1`.
pub const PRIM_FILE_LIST_DIR_COST: u32 = 5;
/// Reduction cost for `prim_file:get_cwd/0`.
pub const PRIM_FILE_GET_CWD_COST: u32 = 1;
/// Reduction cost for `prim_file:set_cwd/1`.
pub const PRIM_FILE_SET_CWD_COST: u32 = 1;
/// Reduction cost for `erl_prim_loader:read_file/1`.
pub const ERL_PRIM_LOADER_READ_FILE_COST: u32 = 10;
/// Reduction cost for `file:native_name_encoding/0`. Constant return; cheapest BIF.
pub const FILE_NATIVE_NAME_ENCODING_COST: u32 = 1;

// ---------------------------------------------------------------------------
// file:native_name_encoding/0
// ---------------------------------------------------------------------------

/// `file:native_name_encoding() -> latin1 | utf8`.
///
/// OTP's `file:native_name_encoding/0` reports the encoding the runtime
/// uses for filenames at the BEAM/OS boundary. The body in `file.erl` is
/// `erlang:nif_error(undef)` -- the real value is supplied by the BEAM
/// emulator after parsing the `+fnu`/`+fnl` boot flag (modern Linux,
/// macOS, and Windows default to `utf8` since OTP 17).
///
/// DREAM hardcodes `utf8`: the v0.5 acceptance target is a Linux host
/// with a UTF-8 locale, and erly-file-host's filename handling is
/// UTF-8 on every supported platform. When DREAM grows a CLI flag for
/// filename encoding (post-v0.5 if a user asks), thread the value
/// through here instead of returning a literal.
pub fn bif_file_native_name_encoding_0() -> Result<Term, Exception> {
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(b"utf8").expect("ascii atom"),
    ))
}

// ---------------------------------------------------------------------------
// prim_file:read_file/1
// ---------------------------------------------------------------------------

/// `prim_file:read_file(Filename) -> {ok, Binary} | {error, Posix}`.
pub fn bif_prim_file_read_file_1(filename: Term) -> Result<Term, Exception> {
    let path = extract_path(&filename)?;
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
pub fn bif_prim_file_read_file_info_1(filename: Term) -> Result<Term, Exception> {
    read_file_info_with_time(&filename, TimeFormat::Local)
}

// ---------------------------------------------------------------------------
// prim_file:read_file_info/2
// ---------------------------------------------------------------------------

/// `prim_file:read_file_info(Filename, Opts) -> {ok, #file_info{}} | {error, Posix}`.
///
/// `Opts` carries `{time, posix | local | universal}` (default `local` per
/// OTP `prim_file.erl:650`). The `time` value selects the encoding of the
/// `atime` / `mtime` / `ctime` fields (`prim_file.erl:909-912`); other
/// `Opts` entries are inert (`raw` is accepted but does not affect the
/// reply shape -- it is purely a transport hint on the BEAM-side).
pub fn bif_prim_file_read_file_info_2(filename: Term, opts: Term) -> Result<Term, Exception> {
    read_file_info_with_time(&filename, time_format_from_opts(&opts))
}

fn read_file_info_with_time(filename: &Term, time: TimeFormat) -> Result<Term, Exception> {
    let path = extract_path(filename)?;
    match fs_ops::read_file_info(&path) {
        Ok(info) => Ok(ok_file_info(info, time)),
        Err(p) => Ok(error_posix(p)),
    }
}

/// Parse the `{time, _}` entry from a proplist, defaulting to `local`.
///
/// OTP `prim_file.erl:650` reads `proplist_get_value(time, Opts, local)`;
/// unknown atoms fall through to the default. Anything that isn't a
/// proper list (improper list, atom, anything else) reads as the default
/// -- there is no badarg path for malformed Opts here, because OTP's
/// `proplist_get_value` is itself tolerant.
fn time_format_from_opts(opts: &Term) -> TimeFormat {
    let mut cur = opts.clone();
    loop {
        let Repr::Cons(pair) = &cur.0 else {
            return TimeFormat::Local;
        };
        if let Repr::Tuple(elems) = &pair.0.0
            && elems.len() == 2
            && let Repr::Atom(key) = &elems[0].0
            && key.atom().as_str() == "time"
            && let Repr::Atom(val) = &elems[1].0
        {
            match val.atom().as_str() {
                "posix" => return TimeFormat::Posix,
                "universal" => return TimeFormat::Universal,
                "local" => return TimeFormat::Local,
                _ => return TimeFormat::Local,
            }
        }
        cur = pair.1.clone();
    }
}

// ---------------------------------------------------------------------------
// prim_file:list_dir/1
// ---------------------------------------------------------------------------

/// `prim_file:list_dir(Dirname) -> {ok, [Charlist]} | {error, Posix}`.
///
/// `SkipInvalid=true` is enforced inside `fs_ops::list_dir`, matching OTP's
/// default `+fnuw` behaviour.
pub fn bif_prim_file_list_dir_1(dirname: Term) -> Result<Term, Exception> {
    let path = extract_path(&dirname)?;
    match fs_ops::list_dir(&path) {
        Ok(names) => Ok(ok_charlist_list(names)),
        Err(p) => Ok(error_posix(p)),
    }
}

// ---------------------------------------------------------------------------
// prim_file:get_cwd/0
// ---------------------------------------------------------------------------

/// `prim_file:get_cwd() -> {ok, Charlist} | {error, Posix}`.
///
/// `fs_ops` exposes `get_cwd` only via the `FileRoot` of an instantiated
/// `FileHost`; without one we resolve via `std::env::current_dir()`, mapping
/// `std::io::Error` through the shared posix mapping. Identical behaviour
/// to the OTP NIF, which calls `getcwd(3)` directly.
pub fn bif_prim_file_get_cwd_0() -> Result<Term, Exception> {
    match env::current_dir() {
        Ok(p) => Ok(ok_charlist(p.as_os_str().as_encoded_bytes())),
        Err(e) => Ok(error_posix(io_error_to_posix(&e))),
    }
}

// ---------------------------------------------------------------------------
// prim_file:set_cwd/1
// ---------------------------------------------------------------------------

/// `prim_file:set_cwd(Dirname) -> ok | {error, Posix}`.
pub fn bif_prim_file_set_cwd_1(dirname: Term) -> Result<Term, Exception> {
    let path = extract_path(&dirname)?;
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
pub fn bif_erl_prim_loader_read_file_1(filename: Term) -> Result<Term, Exception> {
    let path = extract_path(&filename)?;
    match fs_ops::read_file(&path) {
        Ok(bytes) => Ok(ok_binary(bytes)),
        Err(_) => Ok(error_atom()),
    }
}
