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
//! ## Surface
//!
//! The crate began as a v0.5 boot-path read subset (whose DoD was
//! `application:load/1` reading a real `.app` off disk without `undef`):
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
//! (`file:consult/1` is explicitly NOT on this path --
//! `application_controller.erl` even notes "We can't use file:consult/1 here.
//! Too bad.")
//!
//! v0.6 Chain F broadened it to the full prim_file write + streaming surface.
//! The registered surface today (see [`BIF_REGISTRY`] for the canonical list):
//!
//! - Read side: `prim_file:read_file/1`, `read_file_info/{1,2}`,
//!   `read_link_info/{1,2}`, `read_link/1`, `read_link_all/1`, `list_dir/1`,
//!   `get_cwd/0`, `set_cwd/1`, `erl_prim_loader:read_file/1`,
//!   `file:native_name_encoding/0`.
//! - Write side: `write_file/{2,3}`, `open/2`, `write/2`, `close/1`,
//!   `delete/1`, `rename/2`, `make_dir/1`, `del_dir/1`, `make_link/2`,
//!   `make_symlink/2`.
//! - Positioned / streaming I/O: `read/2`, `position/2`, `truncate/1`,
//!   `pread/{2,3}`, `pwrite/{2,3}`, `ipread_s32bu_p32bu/3`, `sync/1`,
//!   `datasync/1`, `copy/3`, `sendfile/8`.
//!
//! The `file_server_2` registered process and the Pid-based `file_io_server`
//! streaming device remain deferred -- see `docs/crates/dreamvm-bif-file.md`
//! for the deferral list and engineering reasons.
//!
//! ## Runtime stance
//!
//! Whole-file and stat operations run synchronously on the calling slot using
//! `std::fs` directly (per `docs/stewardship/resilience.md`: sync syscalls
//! wrapped in tokio types must not `block_on` the scheduler thread). The
//! potentially long-running positioned / streaming operations (`pread`,
//! `pwrite`, `sync`, `datasync`, `copy`, `sendfile`) offload their blocking
//! I/O to the tokio blocking pool and return `BifReturn::Trap` so the
//! scheduler thread is not wedged; an off-slot fallback drives the future
//! synchronously for unit tests.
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
//! `dreamvm-resources` (the async-BIF trap substrate), `dreamvm-bif-inet`
//! (same-layer, for `sendfile/8`'s socket-fd extraction), plus
//! `erly-file-host-core` / `erly-file` / `erly-symbols` (external erly tiers).
//! The streaming operations are tokio-backed and trap off the scheduler slot;
//! the `file_server_2` registered process remains deferred (no process-table
//! dependency here yet).

#![forbid(unsafe_code)]

mod copy;
mod dispatch;
mod handles;
mod iolist;
mod ops;
mod path;
mod pread_pwrite;
mod read_line;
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
    let data_term = dreamvm_term::Term(dreamvm_term::Repr::Binary(Box::new(bytes.to_vec())));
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
