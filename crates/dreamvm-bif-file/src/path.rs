//! Path extraction from a `Term` argument.
//!
//! OTP's `prim_file:read_file/1` accepts a filename as one of:
//!
//! - A binary (`<<"foo">>`).
//! - A charlist (proper list of integer code points; the OTP `+fnu` UTF-8
//!   default applies on Linux).
//! - The empty list `[]`, which encodes as the empty path.
//!
//! DREAM's remaining owning-term extractor accepts a bare atom, which is a
//! **known divergence** from C BEAM. The selected `read_file/1` collector
//! rejects it. OTP's `prim_file` refuses an atom filename outright, in the
//! NIF entry point rather than in `encode_path/1`'s Erlang wrapper:
//!
//! ```c
//! /* Prim file explicitly does not allow atoms, although we could
//!    very well cope with it. ... */
//! if (is_atom(BIF_ARG_1)) {
//!     BIF_ERROR(BIF_P,BADARG);
//! }
//! ```
//!
//! (`erts/emulator/beam/erl_unicode.c:2641-2646`; probed on OTP 29.0.5,
//! `prim_file:read_file(foo)` -> `{error, badarg}`.) Atom filenames belong to
//! the `file` module instead: `file.erl`'s `file_name_1/2` normalises an atom
//! through `atom_to_list/1` before the name reaches `prim_file`
//! (`lib/kernel/src/file.erl:2984-2995`), so `file:read_file(foo)` reads the
//! file named `"foo"`.
//!
//! For the remaining callbacks, the atom arm cannot be removed here alone.
//! DREAM's interpreter intercepts public `file:*` calls and delegates them
//! straight to `prim_file` BIFs, so `file.erl`'s normalisation never runs.
//! The selected `read_file/1` collector rejects atoms; the public read-file
//! route must therefore enter OTP `file.beam` for atom input. Other routes
//! require the same normalization before their private providers can reject
//! bare atoms.
//!
//! For anything else, [`extract_path`] returns `Err(badarg)`. The caller (the
//! `prim_file:*` BIF body) must translate that into the OTP-visible
//! `{error, badarg}` return value: it must NOT propagate the exception. Every
//! OTP `prim_file:*` entry point wraps its `encode_path/1` call in
//! `try ... catch error:badarg -> {error, badarg}`, so a non-path argument is
//! observed as a `{error, badarg}` tuple, never a raised exception. A BIF body
//! that propagates the exception diverges from C BEAM and crashes callers that
//! only pattern-match the `{error, _}` shape (e.g. `filelib:do_is_file/2`).
//!
//! Reference: `prim_file:encode_path/1` and the per-operation `try`/`catch`
//! wrappers around it.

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
/// - A binary: bytes as-is.
/// - A charlist: each integer is a code point; encoded as UTF-8 into the
///   output buffer.
/// - An atom -- atom name bytes. See the module docs: this is a *known
///   divergence* from `prim_file`, retained because DREAM's `file:*` intercept
///   delegates straight to these BIFs without `file.erl`'s normalisation.
/// - The empty list `[]` -- empty path. Nil is a list, not an atom, so it
///   stays accepted independently of how the atom case is resolved.
///
/// Returns `None` for an improper list, a non-integer / negative element, or
/// any other Term shape. An atom nested *inside* the list is rejected by the
/// element match below, matching the final `else` in OTP's
/// `erts_native_filename_need`.
///
/// A name whose bytes contain a NUL is rejected too. C BEAM checks for it in
/// both encoders: the charlist walk bails out on a zero code point
/// (`erl_unicode.c:2313-2316`) and the binary path scans the bytes
/// (`erl_unicode.c:2667-2668`), both landing on `BADARG`. Probed on OTP 29.0.5,
/// `prim_file:read_file(<<"foo\0bar">>)`, `prim_file:read_file("foo\0bar")`,
/// `prim_file:list_dir("foo\0bar")` and `file:read_file_info("foo\0bar")` all
/// answer `{error, badarg}`, and `prim_file:internal_name2native("foo\0bar")`
/// raises `error:badarg`. Accepting the NUL instead would hand the kernel a
/// silently truncated name.
fn path_bytes(arg: &Term) -> Option<Vec<u8>> {
    let bytes = path_bytes_unchecked(arg)?;
    if bytes.contains(&0) {
        return None;
    }
    Some(bytes)
}

fn path_bytes_unchecked(arg: &Term) -> Option<Vec<u8>> {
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
