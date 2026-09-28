//! Register DREAM's native `prim_file` operations and translate between DREAM
//! terms and the typed filesystem results erly produces.
//!
//! ## Quick start
//!
//! The default BIF registry is a static slice the canonical BIF-table builder
//! merges during VM startup. The selected term-boundary composition publishes
//! canonical macro inventory instead:
//!
//! ```no_run
//! # #[cfg(not(feature = "term-heap-kernel-migration"))]
//! # {
//! use dreamvm_bif_file::{BIF_REGISTRY, BifEntry};
//!
//! // Merged into the VM-local BIF table at boot; reached from Erlang as
//! // `file:read_file/1`, `prim_file:open/2`, and friends.
//! for entry in BIF_REGISTRY {
//!     let _ = (entry.module, entry.function, entry.arity);
//! }
//! # }
//! ```
//!
//! ## Background: the OTP file stack
//!
//! `prim_file` is OTP's lowest file surface. Each operation maps to a host
//! file descriptor (`open`, `read`, `write`, `stat`, `sendfile`, and so on).
//! The higher-level `file` module wraps `prim_file` with a process-based
//! device model: `file:open/2` spawns a process that holds the raw handle and
//! speaks the I/O protocol, and `file:read/2` / `file:write/2` are messages to
//! that process. DREAM mirrors that boundary: raw operations live here as BIFs,
//! and the process device model lives in `dreamvm-host-runtime`. A registered
//! `file_server_2` name owns the non-raw handles and one device process per
//! open file.
//!
//! On Unix, the native surface also provides the private
//! `prim_file:get_device_cwd_nif/1` boundary used by `file:get_cwd/1`.
//! Per-drive current directories are a Windows facility, so the Unix boundary
//! returns `{error, enotsup}` after OTP-compatible argument decoding. DREAM's
//! file host is currently Unix-only; this entry does not claim Windows
//! behavior. Like OTP, DREAM binds this helper only to the loaded `prim_file`
//! NIF stub. It is absent from `prim_file:module_info(exports)` and an external
//! call raises `undef`.
//!
//! ## Main entry points
//!
//! - `BIF_REGISTRY` / `BifEntry`: the default `prim_file`, `erl_prim_loader`,
//!   and `file` BIF registrations the daemon merges into its BIF table. The
//!   selected composition uses canonical macro inventory instead.
//! - [`set_native_name_encoding`] / [`set_filename_warning_mode`]: install the
//!   boot-resolved `+fn{l,u,a}{w,i,e}` filename policy a VM reports through
//!   `file:native_name_encoding/0`.
//! - [`virtual_read_file_info`] / [`VirtualFileInfo`]: render `#file_info{}`
//!   metadata for a path owned by an immutable embedded application archive.
//! - [`write_prim_file_fd`] / [`open_prim_file_fd_for_write`]: write directly to
//!   a prim_file fd tuple, used by `io:format/3` and cross-crate tests.
//! - [`list_dir_detached`]: process-free `prim_file:list_dir/1` adapter for
//!   direct filesystem tests.
//! - [`copy_paths`], [`sendfile_path`], and [`sendfile_handle`]: interpreter
//!   integration seams for scheduler-safe public file transfers.
//!
//! ## Related crates
//!
//! - `dreamvm-host-runtime` installs the `file_server_2` host and the per-open
//!   file device processes for non-raw `file:open/2` and the I/O protocol.
//! - `dreamvm-interp` provides selected `file:*` fast paths and the bridge from
//!   embedded application archives to the ordinary file API.
//! - `erly-file-host-core` and `erly-file` own the host filesystem operations
//!   and the typed `FileInfo` / `PosixError` results this crate wraps.
//! - `dreamvm-bif-erlang` is the sibling BIF family for the `erlang:` and
//!   related runtime modules.
//! - `dreamvm-native` is the facade most application code should depend on.
//!
//! ## Runtime stance
//!
//! Selected frequent raw-handle operations (`read`, `position`, and
//! `truncate`) run synchronously. Operations that may hold a thread for a long
//! time (whole-file reads and writes, `open`, handle `write`, path metadata,
//! mutation, directory, and link calls, cwd operations, file-info writes,
//! `read_line`, `pread`, `pwrite`, `sync`, `datasync`, `advise`, `allocate`,
//! filename and open-handle `copy`, and `sendfile`) trap to DREAM's dirty-I/O
//! path: the calling BEAM process parks, the work runs on a blocking pool, and
//! the scheduler keeps running other work. Tokio-backed drives use Tokio's
//! blocking pool; drives without Tokio share a bounded set of standard
//! workers, and saturation raises `error:system_limit` instead of spawning
//! unbounded host threads. Direct calls outside a scheduler slot remain
//! synchronous.
//!
//! This crate owns no process-table state. It maps terms to typed filesystem
//! results and back. Raw descriptors do retain the opening process's VM-scoped
//! identity: every handle extraction rejects a sibling with
//! `error:not_on_controlling_process`, and the shared resource-owner registry
//! closes the host descriptor when that process exits.

#![forbid(unsafe_code)]

#[cfg(not(feature = "term-heap-kernel-migration"))]
mod advise_allocate;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod copy;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod dispatch;
mod encoding;
mod errno;
mod handles;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod io_progress;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod iolist;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod ops;
#[cfg(feature = "term-heap-kernel-migration")]
#[path = "ops_selected.rs"]
mod ops;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod path;
mod pread_pwrite;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod read_line;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod read_pos;
mod reply;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod sendfile;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod sync_datasync;
mod trap;

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use copy::copy_paths;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dispatch::{BIF_REGISTRY, BifEntry};
pub use encoding::{
    FilenameWarningMode, NativeNameEncoding, set_filename_warning_mode, set_native_name_encoding,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use ops::{list_dir_detached, virtual_read_file_info};
pub use reply::{VirtualFileInfo, VirtualFileType};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use sendfile::{sendfile_handle, sendfile_path};

/// Retain both selected lexical file-provider modules for inventory discovery.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        ops::bif_file_native_name_encoding_0_selected_shim as *const (),
        selected::pread3_selected_shim as *const (),
        selected::prim_file_set_cwd_selected_shim as *const (),
        selected::prim_file_delete_selected_shim as *const (),
        selected::prim_file_make_dir_selected_shim as *const (),
        selected::prim_file_del_dir_selected_shim as *const (),
        selected::prim_file_rename_selected_shim as *const (),
        selected::prim_file_make_link_selected_shim as *const (),
        selected::prim_file_make_symlink_selected_shim as *const (),
        selected::prim_file_altname_selected_shim as *const (),
        selected::prim_file_read_link_selected_shim as *const (),
        selected::prim_file_read_link_all_selected_shim as *const (),
        selected::prim_file_read_file_selected_shim as *const (),
        selected::erl_prim_loader_read_file_selected_shim as *const (),
        selected::erl_prim_loader_list_dir_selected_shim as *const (),
        selected::erl_prim_loader_read_file_info_selected_shim as *const (),
        selected::prim_file_read_file_info1_selected_shim as *const (),
        selected::prim_file_read_link_info1_selected_shim as *const (),
        selected::prim_file_read_file_info2_selected_shim as *const (),
        selected::prim_file_read_link_info2_selected_shim as *const (),
    ];
    let count = core::hint::black_box(providers).len();
    #[cfg(unix)]
    {
        let unix_provider = selected::prim_file_get_device_cwd_nif_selected_shim as *const ();
        count + usize::from(!core::hint::black_box(unix_provider).is_null())
    }
    #[cfg(not(unix))]
    {
        count
    }
}

/// Extract a signed file offset (i64) from a `Location`/`Offset` argument,
/// accepting both the immediate small-int and the boxed-bignum representations.
///
/// An `i64` outside the immediate small-int range is stored as a boxed
/// `BigInt` (viewed as [`dreamvm_term::ReprView::BigInt`]), not
/// [`dreamvm_term::ReprView::Int`]; the small/big boundary is non-observable.
/// `prim_file:position/2` and the positioned-I/O offsets are plain integers in
/// OTP, so a large offset must remain valid. A bignum outside i64 range yields
/// `None` (the caller raises `badarg` or maps to the same out-of-range posix
/// error the syscall would surface).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn signed_offset_arg(t: &dreamvm_term::Term) -> Option<i64> {
    match t.view() {
        dreamvm_term::ReprView::Int(n) => Some(n),
        dreamvm_term::ReprView::BigInt(b) => num_traits::ToPrimitive::to_i64(b),
        _ => None,
    }
}

/// Extract a non-negative file offset (u64), accepting small-int and i64-fitting
/// bignum. Returns `None` for a negative value, a non-integer, or a bignum
/// outside i64 range. See [`signed_offset_arg`] for the rationale.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
/// OTP reference: `prim_file:write/2`.
///
/// # Errors
///
/// Raises `error:function_clause` when `fd_term` is not a
/// `{file_descriptor, prim_file, <Resource>}` tuple, matching what
/// `prim_file`'s own handle operations do with a non-descriptor argument. An
/// I/O failure is a value, not an error: the returned term is
/// `{error, Posix}`, and a successful write returns `ok`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
/// Exposed for use in cross-crate tests (for example `dreamvm-bif-erlang`
/// testing the `io:format` to prim_file fd write path without duplicating the
/// open/resource logic).
///
/// OTP reference: `prim_file:open/2`.
///
/// # Errors
///
/// Raises `error:badarg` when `path` cannot be encoded for the host, and also
/// when the open itself fails: this returns the fd term alone rather than
/// `prim_file:open/2`'s `{ok, Fd} | {error, Posix}` envelope, so there is no
/// slot for the posix reason and `{error, Posix}` collapses to `badarg`. The
/// BIF path keeps the reason; a caller that needs it wants
/// `prim_file:open/2`.
///
/// # Panics
///
/// Never in practice: builds the `write` mode atom via
/// [`erly_symbols::Atom::from_utf8`], which only fails on invalid UTF-8 or
/// a name over 255 characters, neither of which the `"write"` literal can
/// trigger.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
