//! Register DREAM's native `prim_file` operations and translate between DREAM
//! terms and the typed filesystem results erly produces.
//!
//! ## Quick start
//!
//! The ordinary provider registers native file operations through the VM's
//! lexical BIF inventory. Loaded Erlang code can call the usual file API:
//!
//! ```erlang
//! file:read_file("notes.txt").
//! file:list_dir(".").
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
//! - The lexical BIF inventory supplies `prim_file`, `erl_prim_loader`, and
//!   `file` native leaves when their OTP modules load.
//! - [`set_native_name_encoding`] / [`set_filename_warning_mode`]: install the
//!   boot-resolved `+fn{l,u,a}{w,i,e}` filename policy a VM reports through
//!   `file:native_name_encoding/0`.
//! - [`VirtualFileInfo`]: metadata for a path owned by an immutable embedded
//!   application archive.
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
//! results and back. Raw descriptors publish OTP's Data map. Operations check
//! that map's current owner and use its current handle and optional read buffer.
//! The shared resource-owner registry closes the host descriptor when the
//! original opening process exits.

#![forbid(unsafe_code)]

mod classic_sendfile_selected;
pub mod core_file;
pub use core_file::core_bif_link_anchor;
mod encoding;
mod errno;
mod handle_info_selected;
mod handle_selected;
mod handles;
mod ipread_selected;
mod open_selected;
mod ops;
mod path_collector;
mod path_selected;
mod positioned_selected;
mod pread_pwrite;
mod reply;
mod trap;

pub use handles::{SelectedSendfileSourceFailure, duplicate_selected_sendfile_resource};

pub use encoding::{
    FilenameWarningMode, NativeNameEncoding, set_filename_warning_mode, set_native_name_encoding,
};
pub use reply::{VirtualFileInfo, VirtualFileType};

/// Retain canonical lexical file providers for inventory discovery.
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        ops::bif_file_native_name_encoding_0_selected_shim as *const (),
        positioned_selected::pread3_selected_shim as *const (),
        open_selected::prim_file_open_selected_shim as *const (),
        handle_selected::prim_file_close_selected_shim as *const (),
        handle_selected::prim_file_write_selected_shim as *const (),
        handle_selected::prim_file_read_selected_shim as *const (),
        handle_selected::prim_file_read_line_selected_shim as *const (),
        handle_selected::prim_file_position_selected_shim as *const (),
        handle_selected::prim_file_truncate_selected_shim as *const (),
        handle_selected::prim_file_sync_selected_shim as *const (),
        handle_selected::prim_file_datasync_selected_shim as *const (),
        handle_selected::prim_file_advise_selected_shim as *const (),
        handle_selected::prim_file_allocate_selected_shim as *const (),
        handle_info_selected::read_handle_info_selected_shim as *const (),
        ipread_selected::ipread_selected_shim as *const (),
        handle_selected::prim_file_get_handle_selected_shim as *const (),
        path_selected::prim_file_set_cwd_selected_shim as *const (),
        path_selected::prim_file_delete_selected_shim as *const (),
        path_selected::prim_file_make_dir_selected_shim as *const (),
        path_selected::prim_file_del_dir_selected_shim as *const (),
        path_selected::prim_file_rename_selected_shim as *const (),
        path_selected::prim_file_make_link_selected_shim as *const (),
        path_selected::prim_file_make_symlink_selected_shim as *const (),
        path_selected::prim_file_altname_selected_shim as *const (),
        path_selected::prim_file_read_link_selected_shim as *const (),
        path_selected::prim_file_read_link_all_selected_shim as *const (),
        path_selected::prim_file_read_file_selected_shim as *const (),
        path_selected::erl_prim_loader_read_file_selected_shim as *const (),
        path_selected::erl_prim_loader_list_dir_selected_shim as *const (),
        path_selected::erl_prim_loader_read_file_info_selected_shim as *const (),
        path_selected::prim_file_read_file_info1_selected_shim as *const (),
        path_selected::prim_file_read_link_info1_selected_shim as *const (),
        path_selected::prim_file_read_file_info2_selected_shim as *const (),
        path_selected::prim_file_read_link_info2_selected_shim as *const (),
    ];
    let count = core::hint::black_box(providers).len();
    #[cfg(unix)]
    {
        let unix_providers = [
            path_selected::prim_file_get_device_cwd_nif_selected_shim as *const (),
            path_selected::prim_file_internal_name2native_selected_shim as *const (),
            path_selected::prim_file_set_owner_nif_selected_shim as *const (),
            path_selected::prim_file_set_permissions_nif_selected_shim as *const (),
            path_selected::prim_file_set_time_nif_selected_shim as *const (),
        ];
        count + core::hint::black_box(unix_providers).len()
    }
    #[cfg(not(unix))]
    {
        count
    }
}
