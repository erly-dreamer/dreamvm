//! Native `prim_file` operations for DREAM.
//!
//! ## What this crate is
//!
//! This crate registers DREAM's `prim_file` BIFs and translates between DREAM
//! terms and the typed filesystem results provided by `erly-file-host-core`.
//! Erly owns the host operations and POSIX error mapping. This crate owns BIF
//! registration, argument decoding, OTP reply envelopes, filename policy, and
//! raw file-descriptor resources.
//!
//! ## Surface
//!
//! [`BIF_REGISTRY`] carries the stateless entries. Process-aware entries such
//! as `prim_file:list_dir/1` register through the shared Env-BIF inventory. The
//! combined surface includes:
//!
//! - Read side: `prim_file:read_file/1`, `read_file_info/{1,2}`,
//!   `read_link_info/{1,2}`, `read_link/1`, `read_link_all/1`,
//!   `list_dir/1`, `list_dir_all/1`, `get_cwd/0`, `set_cwd/1`,
//!   `erl_prim_loader:read_file/1`, `file:native_name_encoding/0`.
//! - Write side: `write_file/{2,3}`, `open/2`, `write/2`, `close/1`,
//!   `write_file_info/{2,3}`, `delete/1`, `rename/2`, `make_dir/1`,
//!   `del_dir/1`, `make_link/2`, `make_symlink/2`.
//! - Positioned and bulk I/O: `read/2`, `position/2`, `truncate/1`,
//!   `pread/{2,3}`, `pwrite/{2,3}`, `ipread_s32bu_p32bu/3`, `sync/1`,
//!   `datasync/1`, `advise/4`, `allocate/3`, `copy/3`, and `sendfile/8`.
//!
//! `dreamvm-host-runtime` owns the registered `file_server_2` host and its
//! per-open device processes. `dreamvm-interp` owns selected `file:*` fast paths
//! and the embedded-archive bridge. Keeping those concerns out of this crate
//! preserves its process-table-free layer boundary.
//!
//! ## Runtime stance
//!
//! Short path calls and frequent handle operations run synchronously using
//! `std::fs` and `rustix`; they never call `Handle::block_on` on a scheduler
//! thread. Operations that may block for a long time, including `pread`,
//! `pwrite`, `sync`, `datasync`, `advise`, `allocate`, `copy`, and `sendfile`,
//! use the dirty-I/O trap path. Tokio-backed drives use Tokio's blocking pool;
//! drives without Tokio share a bounded set of standard workers. The scheduler
//! parks the calling BEAM process and continues running other work. If every
//! fallback worker and queue slot is occupied, admission raises
//! `error:system_limit` instead of creating another host thread.
//!
//! ## Layer
//!
//! Layer 6 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `dreamvm-term` (4), `dreamvm-error` (5), `dreamvm-bif-traits` (5),
//! `dreamvm-bif-macro` (build-time proc-macro), `dreamvm-atom-table` (5),
//! `dreamvm-resources` (the async-BIF trap substrate), `dreamvm-bif-inet`
//! (same-layer, for `sendfile/8`'s socket-fd extraction), plus
//! `erly-file-host-core` / `erly-file` / `erly-symbols` (external erly tiers).
//! Longer file operations trap and run off the scheduler slot. This crate has
//! no process-table dependency.

#![forbid(unsafe_code)]

mod advise_allocate;
mod copy;
mod dispatch;
mod encoding;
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
mod trap;

pub use dispatch::{BIF_REGISTRY, BifEntry};
pub use encoding::{
    FilenameWarningMode, NativeNameEncoding, set_filename_warning_mode, set_native_name_encoding,
};
pub use ops::{list_dir_detached, virtual_read_file_info};
pub use reply::{VirtualFileInfo, VirtualFileType};

/// Extract a signed file offset (i64) from a `Location`/`Offset` argument,
/// accepting both the immediate small-int and the boxed-bignum representations.
///
/// After the narrow-Term flip (ADR 0013) an `i64` outside the `i61` immediate
/// range is stored as a boxed `BigInt` (viewed as [`dreamvm_term::ReprView::BigInt`]),
/// not [`dreamvm_term::ReprView::Int`]; the small/big boundary is non-observable.
/// `prim_file:position/2` and the positioned-I/O offsets are plain integers in
/// OTP -- probed on OTP 29.0.1, `file:position(Fd, 1 bsl 61)` returns
/// `{ok, 2305843009213693952}`, not `badarg`. Matching only `ReprView::Int`
/// therefore wrongly rejected a large offset. A bignum outside i64 range yields
/// `None` (caller raises `badarg` / maps to the same out-of-range posix error
/// the syscall would surface).
pub(crate) fn signed_offset_arg(t: &dreamvm_term::Term) -> Option<i64> {
    match t.view() {
        dreamvm_term::ReprView::Int(n) => Some(n),
        dreamvm_term::ReprView::BigInt(b) => num_traits::ToPrimitive::to_i64(b),
        _ => None,
    }
}

/// Extract a non-negative file offset (u64), accepting small-int and i64-fitting
/// bignum. Returns `None` for a negative value, a non-integer, or a bignum
/// outside i64 range. See [`signed_offset_arg`] for the ADR-0013 rationale.
pub(crate) fn unsigned_offset_arg(t: &dreamvm_term::Term) -> Option<u64> {
    match signed_offset_arg(t) {
        Some(n) if n >= 0 => Some(n as u64),
        _ => None,
    }
}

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
    let data_term = dreamvm_term::Term::binary(bytes.to_vec());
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
    use dreamvm_term::{ReprView, Term};
    // Build modes list: [write]
    let write_atom = Term::atom(erly_symbols::Atom::from_utf8(b"write").expect("static atom"));
    let modes = Term::cons(write_atom, Term::nil());
    let result = handles::open(path, &modes)?;
    // handles::open returns {ok, Fd} or {error, Posix}; unwrap the ok tuple.
    match result.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            if let ReprView::Atom(tag) = elems[0].view()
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
