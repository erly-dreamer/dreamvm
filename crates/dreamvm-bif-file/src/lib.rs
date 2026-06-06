//! `dreamvm-bif-file`: `prim_file:*` + `erl_prim_loader:read_file/1` BIFs.
//!
//! ## What this crate is
//!
//! The DREAM-side BIF surface for the boot-path file primitives, consuming
//! `erly-file-host-core`'s `std::fs` handler set (`fs_ops`) and the
//! `std::io::Error -> PosixError` mapping (`posix::io_error_to_posix`).
//! erly owns the semantics; DREAM owns only the registration / Term marshalling
//! layer between the interpreter and erly's handlers.
//!
//! ## v0.5 Phase 1 scope
//!
//! Phase 1's DoD is `application:load/1` reading a real `.app` off disk
//! without `undef`. The OTP boot path for `application:load/1` is:
//!
//! ```text
//! application:load/1
//!   -> application_controller:load_application/1
//!   -> application_controller:make_appl/1
//!   -> application_controller:prim_consult/1
//!   -> erl_prim_loader:read_file/1
//!   -> prim_file:read_file/1     (whole-file read, no file_server_2)
//! ```
//!
//! Plus `erl_scan` + `erl_parse` (interpreted Erlang) on the resulting binary
//! to produce the `{application, Name, Keys}` term. **`file:consult/1` is
//! explicitly NOT on this path** -- `application_controller.erl` even has the
//! comment "We can't use file:consult/1 here. Too bad." (line 2008).
//!
//! So the v0.5 Phase 1 surface registered here is:
//!
//! - `prim_file:read_file/1` -- `{ok, Binary} | {error, Posix}`.
//! - `prim_file:read_file_info/1` -- `{ok, #file_info{}} | {error, Posix}`,
//!   posix-integer times (the NIF boundary shape, `prim_file_nif.c`).
//! - `prim_file:list_dir/1` -- `{ok, [Charlist]} | {error, Posix}`, UTF-8
//!   decoded names with a latin-1 byte-per-char fallback.
//! - `prim_file:get_cwd/0` -- `{ok, Charlist} | {error, Posix}`.
//! - `prim_file:set_cwd/1` -- `ok | {error, Posix}`.
//! - `erl_prim_loader:read_file/1` -- `{ok, Bin} | error`. The gen_server's
//!   external API: any `{error, _}` from `prim_file` downgrades to bare
//!   `error`, matching `erl_prim_loader.erl`'s contract.
//!
//! Everything else in the prim_file / file / file_server_2 surface is deferred
//! to the empirical Phase 3-5 boot loop -- see `docs/crates/dreamvm-bif-file.md`
//! for the full deferral list and engineering reasons.
//!
//! ## Why intercept at this level (not load `prim_file.beam`)
//!
//! `prim_file.erl` is a thin Erlang wrapper over the `read_file_nif/1` etc.
//! NIF surface. Intercepting `prim_file:read_file/1` directly (instead of
//! loading `prim_file.beam` and intercepting at the NIF boundary) matches
//! the DREAM pattern already used for `code:*` -- the runtime owns the
//! semantics, the interpreter never sees the .beam shim, and the boot path
//! does not depend on having a working preloaded-module mechanism at Phase 1.
//! When the empirical boot loop later wants the full `prim_file.beam` /
//! `erl_prim_loader.beam` round-trip, the intercept can be relaxed to the
//! NIF-only surface.
//!
//! ## Layer
//!
//! Layer 6 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `dreamvm-term` (4), `dreamvm-error` (5), `dreamvm-bif-traits` (5),
//! `dreamvm-bif-macro` (build-time proc-macro), `dreamvm-atom-table` (5),
//! `erly-file-host-core` (erly host tier, external), `erly-file` (erly
//! foundation, external), `erly-symbols` (erly identity, external). No async,
//! no scheduler dependency, no process-table dependency -- the file_server_2
//! registered process is Phase 3-5 work.

#![forbid(unsafe_code)]

mod copy;
mod dispatch;
mod handles;
mod iolist;
mod ops;
mod path;
mod pread_pwrite;
mod read_pos;
mod reply;
mod sendfile;
mod sync_datasync;

pub use dispatch::{BIF_REGISTRY, BifEntry};

/// Write `bytes` to a `{file_descriptor, prim_file, <Resource>}` fd term.
///
/// This is the write path used by `io:format/3` when the device argument is a
/// prim_file fd tuple: formatted output is routed directly to the underlying
/// `std::fs::File` via the `PrimFileHandle` resource, bypassing the I/O server
/// protocol entirely.
///
/// Returns `ok` on success, `{error, Posix}` on I/O failure, or
/// `error:badarg` if `fd_term` is not a valid prim_file fd tuple.
///
/// OTP source: `erts/preloaded/src/prim_file.erl::write/2` (NIF stub);
/// `erts/emulator/nifs/common/prim_file_nif.c::write_nif`.
pub fn write_prim_file_fd(
    fd_term: &dreamvm_term::Term,
    bytes: &[u8],
) -> Result<dreamvm_term::Term, dreamvm_error::Exception> {
    let data_term = dreamvm_term::Term(dreamvm_term::Repr::Binary(bytes.to_vec()));
    handles::write(fd_term, &data_term)
}

/// Open a file at `path` for writing, returning the
/// `{file_descriptor, prim_file, <Resource>}` fd term (unwrapped from the
/// `{ok, Fd}` envelope).
///
/// Exposed for use in cross-crate tests (e.g. `dreamvm-bif-erlang` testing
/// the `io:format` -> prim_file fd write path without duplicating the
/// open/resource logic).
///
/// Returns `Err(badarg)` on path-encoding failure; propagates I/O errors
/// as `{error, Posix}` terms (following the same convention as the BIF).
///
/// OTP source: `erts/preloaded/src/prim_file.erl::open/2` (NIF stub).
pub fn open_prim_file_fd_for_write(
    path: &std::path::Path,
) -> Result<dreamvm_term::Term, dreamvm_error::Exception> {
    use dreamvm_term::{Repr, Term};
    // Build modes list: [write]
    let write_atom = Term::atom(erly_symbols::Atom::from_utf8(b"write").expect("static atom"));
    let modes = Term(Repr::Cons(Box::new((write_atom, Term(Repr::Nil)))));
    let result = handles::open(path, &modes)?;
    // handles::open returns {ok, Fd} or {error, Posix}; unwrap the ok tuple.
    match result.0 {
        Repr::Tuple(ref elems) if elems.len() == 2 => {
            if let Repr::Atom(tag) = &elems[0].0
                && tag.atom().as_str() == "ok"
            {
                Ok(elems[1].clone())
            } else {
                // {error, Posix} -- propagate as badarg (open failure).
                Err(dreamvm_error::Exception::badarg_no_interner())
            }
        }
        _ => Err(dreamvm_error::Exception::badarg_no_interner()),
    }
}
