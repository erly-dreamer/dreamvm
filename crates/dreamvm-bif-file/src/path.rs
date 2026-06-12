//! Path extraction from a `Term` argument.
//!
//! OTP's `prim_file:read_file/1` accepts a filename as one of:
//!
//! - A binary (`<<"foo">>`).
//! - A charlist (proper list of integer code points; the OTP `+fnu` UTF-8
//!   default applies on Linux).
//! - An atom (rare in modern code but historically valid -- OTP's
//!   `prim_file:encode_path/1` accepts it).
//!
//! For anything else, [`extract_path`] returns `Err(badarg)`. The caller (the
//! `prim_file:*` BIF body) must translate that into the OTP-visible
//! `{error, badarg}` return value -- it must NOT propagate the exception. Every
//! OTP `prim_file:*` entry point wraps its `encode_path/1` call in
//! `try ... catch error:badarg -> {error, badarg}`, so a non-path argument is
//! observed as a `{error, badarg}` tuple, never a raised exception
//! (`erts/preloaded/src/prim_file.erl:564-570,608-618,794-846`,
//! `read_info_1/3:656-664`). A BIF body that propagates the exception diverges
//! from C BEAM and crashes callers that only pattern-match the `{error, _}`
//! shape (e.g. `filelib:do_is_file/2`).
//!
//! Reference: `erts/preloaded/src/prim_file.erl` `encode_path/1` and the
//! per-operation `try`/`catch` wrappers around it.

use std::path::PathBuf;

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

/// Extract a filesystem path from a `Term` argument.
///
/// Returns `Err(badarg)` for a shape OTP would reject in
/// `prim_file:encode_path/1`.
pub(crate) fn extract_path(arg: &Term) -> Result<PathBuf, Exception> {
    let bytes = path_bytes(arg).ok_or_else(Exception::badarg_no_interner)?;
    // UTF-8 decode for the path; if the bytes are not valid UTF-8 we still
    // accept them via the `OsStr::from_bytes` Unix path (Phase 1 targets
    // Linux; non-UTF-8 paths are rare and the boot-path .app/sys.config/cert
    // reads all live under UTF-8 directories).
    match std::str::from_utf8(&bytes) {
        Ok(s) => Ok(PathBuf::from(s)),
        Err(_) => {
            #[cfg(unix)]
            {
                use std::ffi::OsStr;
                use std::os::unix::ffi::OsStrExt;
                Ok(PathBuf::from(OsStr::from_bytes(&bytes)))
            }
            #[cfg(not(unix))]
            {
                Err(Exception::badarg_no_interner())
            }
        }
    }
}

/// Collect the raw bytes of a filename argument.
///
/// Accepts:
///
/// - A binary -- bytes as-is.
/// - A charlist -- each integer is a code point; encoded as UTF-8 into the
///   output buffer.
/// - An atom -- atom name bytes (OTP encodes atoms as their text).
/// - The empty list `[]` -- empty path.
///
/// Returns `None` for an improper list, a non-integer / negative element, or
/// any other Term shape.
fn path_bytes(arg: &Term) -> Option<Vec<u8>> {
    match arg.view() {
        ReprView::Binary(bytes) => Some(bytes.to_vec()),
        ReprView::Atom(a) => Some(a.atom().as_str().as_bytes().to_vec()),
        ReprView::Nil => Some(Vec::new()),
        ReprView::Cons(_, _) => {
            let mut out = Vec::new();
            let mut buf = [0u8; 4];
            let mut cur = arg;
            loop {
                match cur.view() {
                    ReprView::Nil => return Some(out),
                    ReprView::Cons(cell_h, cell_t) => {
                        match cell_h.view() {
                            ReprView::Int(n) if (0..=0x10FFFF).contains(&n) => {
                                let c = char::from_u32(n as u32)?;
                                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                            }
                            _ => return None,
                        }
                        cur = cell_t;
                    }
                    _ => return None,
                }
            }
        }
        _ => None,
    }
}
