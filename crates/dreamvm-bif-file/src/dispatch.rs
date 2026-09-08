//! The static BIF registry consumed by `dreamvm::build_bif_table`.
//!
//! Same registration shape as `dreamvm-bif-crypto` / `dreamvm-bif-lists` for
//! stateless entries: the `#[bif]` macro generates `{orig_name}_shim` for each
//! BIF body in `ops`; the registry exposes a `BifEntry` slice the canonical
//! builder merges in. `prim_file:list_dir/1` is process-aware so it can send
//! OTP's filename warning; its macro-generated Env registration lives in the
//! shared process-BIF inventory instead.

/// Local BIF function pointer alias. Re-exported from `dreamvm_error`; the
/// canonical builder in `dreamvm` casts entries to that pointer at merge
/// time, so the alias is structurally identical.
pub use dreamvm_error::BifFn;

use crate::ops::{
    bif_erl_prim_loader_get_cwd_0_shim, bif_erl_prim_loader_get_file_1_shim,
    bif_erl_prim_loader_list_dir_1_shim, bif_erl_prim_loader_read_file_1_shim,
    bif_erl_prim_loader_read_file_info_1_shim, bif_file_native_name_encoding_0_shim,
    bif_file_write_file_2_shim, bif_file_write_file_3_shim, bif_prim_file_advise_4_shim,
    bif_prim_file_allocate_3_shim, bif_prim_file_altname_1_shim, bif_prim_file_close_1_shim,
    bif_prim_file_copy_3_shim, bif_prim_file_datasync_1_shim, bif_prim_file_del_dir_1_shim,
    bif_prim_file_delete_1_shim, bif_prim_file_get_cwd_0_shim,
    bif_prim_file_ipread_s32bu_p32bu_3_shim, bif_prim_file_list_dir_all_1_shim,
    bif_prim_file_make_dir_1_shim, bif_prim_file_make_link_2_shim,
    bif_prim_file_make_symlink_2_shim, bif_prim_file_open_2_shim, bif_prim_file_position_2_shim,
    bif_prim_file_pread_2_shim, bif_prim_file_pread_3_shim, bif_prim_file_pwrite_2_shim,
    bif_prim_file_pwrite_3_shim, bif_prim_file_read_2_shim, bif_prim_file_read_file_1_shim,
    bif_prim_file_read_file_info_1_shim, bif_prim_file_read_file_info_2_shim,
    bif_prim_file_read_handle_info_1_shim, bif_prim_file_read_handle_info_2_shim,
    bif_prim_file_read_line_1_shim, bif_prim_file_read_link_1_shim,
    bif_prim_file_read_link_all_1_shim, bif_prim_file_read_link_info_1_shim,
    bif_prim_file_read_link_info_2_shim, bif_prim_file_rename_2_shim,
    bif_prim_file_sendfile_8_shim, bif_prim_file_set_cwd_1_shim, bif_prim_file_sync_1_shim,
    bif_prim_file_truncate_1_shim, bif_prim_file_write_2_shim, bif_prim_file_write_file_2_shim,
    bif_prim_file_write_file_3_shim, bif_prim_file_write_file_info_2_shim,
    bif_prim_file_write_file_info_3_shim,
};
use crate::sendfile::{
    bif_prim_file_get_handle_1_shim, bif_prim_file_internal_get_nif_resource_1_shim,
};

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry (same shape as
/// `dreamvm-bif-crypto::BifEntry`; the canonical builder consumes the fields
/// by name).
pub struct BifEntry {
    /// The Erlang module (`"prim_file"` or `"erl_prim_loader"`).
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The BIF body function pointer (macro-generated shim).
    pub func: BifFn,
}

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// BIF registry for `prim_file:*`, `erl_prim_loader:*`, and `file:*` BIFs.
///
/// Native file entries registered with DREAM's BIF table.
pub static BIF_REGISTRY: &[BifEntry] = &[
    // -----------------------------------------------------------------------
    // file -- public whole-file wrappers
    // -----------------------------------------------------------------------
    BifEntry {
        module: "file",
        function: "write_file",
        arity: 2,
        cost: 10,
        func: bif_file_write_file_2_shim,
    },
    BifEntry {
        module: "file",
        function: "write_file",
        arity: 3,
        cost: 10,
        func: bif_file_write_file_3_shim,
    },
    // -----------------------------------------------------------------------
    // prim_file -- read side
    // -----------------------------------------------------------------------
    BifEntry {
        module: "prim_file",
        function: "read_file",
        arity: 1,
        cost: 10,
        func: bif_prim_file_read_file_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "read_file_info",
        arity: 1,
        cost: 5,
        func: bif_prim_file_read_file_info_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "read_file_info",
        arity: 2,
        cost: 5,
        func: bif_prim_file_read_file_info_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "read_link_info",
        arity: 1,
        cost: 5,
        func: bif_prim_file_read_link_info_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "read_link_info",
        arity: 2,
        cost: 5,
        func: bif_prim_file_read_link_info_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "list_dir_all",
        arity: 1,
        cost: 5,
        func: bif_prim_file_list_dir_all_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "get_cwd",
        arity: 0,
        cost: 1,
        func: bif_prim_file_get_cwd_0_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "set_cwd",
        arity: 1,
        cost: 1,
        func: bif_prim_file_set_cwd_1_shim,
    },
    // -----------------------------------------------------------------------
    // prim_file -- write side
    // -----------------------------------------------------------------------
    BifEntry {
        module: "prim_file",
        function: "write_file",
        arity: 2,
        cost: 10,
        func: bif_prim_file_write_file_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "write_file",
        arity: 3,
        cost: 10,
        func: bif_prim_file_write_file_3_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "write_file_info",
        arity: 2,
        cost: 5,
        func: bif_prim_file_write_file_info_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "write_file_info",
        arity: 3,
        cost: 5,
        func: bif_prim_file_write_file_info_3_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "delete",
        arity: 1,
        cost: 5,
        func: bif_prim_file_delete_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "rename",
        arity: 2,
        cost: 5,
        func: bif_prim_file_rename_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "make_dir",
        arity: 1,
        cost: 5,
        func: bif_prim_file_make_dir_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "del_dir",
        arity: 1,
        cost: 5,
        func: bif_prim_file_del_dir_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "make_link",
        arity: 2,
        cost: 5,
        func: bif_prim_file_make_link_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "make_symlink",
        arity: 2,
        cost: 5,
        func: bif_prim_file_make_symlink_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "read_link",
        arity: 1,
        cost: 5,
        func: bif_prim_file_read_link_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "read_link_all",
        arity: 1,
        cost: 5,
        func: bif_prim_file_read_link_all_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "open",
        arity: 2,
        cost: 10,
        func: bif_prim_file_open_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "write",
        arity: 2,
        cost: 10,
        func: bif_prim_file_write_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "close",
        arity: 1,
        cost: 5,
        func: bif_prim_file_close_1_shim,
    },
    // -----------------------------------------------------------------------
    // prim_file -- stdlib sweep continuation (read_line, read_handle_info,
    //              altname)
    // -----------------------------------------------------------------------
    BifEntry {
        module: "prim_file",
        function: "read_line",
        arity: 1,
        cost: 10,
        func: bif_prim_file_read_line_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "read_handle_info",
        arity: 1,
        cost: 5,
        func: bif_prim_file_read_handle_info_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "read_handle_info",
        arity: 2,
        cost: 5,
        func: bif_prim_file_read_handle_info_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "altname",
        arity: 1,
        cost: 1,
        func: bif_prim_file_altname_1_shim,
    },
    // -----------------------------------------------------------------------
    // prim_file -- positioned and streaming I/O
    // -----------------------------------------------------------------------
    BifEntry {
        module: "prim_file",
        function: "ipread_s32bu_p32bu",
        arity: 3,
        cost: 10,
        func: bif_prim_file_ipread_s32bu_p32bu_3_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "read",
        arity: 2,
        cost: 10,
        func: bif_prim_file_read_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "position",
        arity: 2,
        cost: 5,
        func: bif_prim_file_position_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "truncate",
        arity: 1,
        cost: 5,
        func: bif_prim_file_truncate_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "pread",
        arity: 3,
        cost: 10,
        func: bif_prim_file_pread_3_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "pread",
        arity: 2,
        cost: 10,
        func: bif_prim_file_pread_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "pwrite",
        arity: 3,
        cost: 10,
        func: bif_prim_file_pwrite_3_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "pwrite",
        arity: 2,
        cost: 10,
        func: bif_prim_file_pwrite_2_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "sync",
        arity: 1,
        cost: 5,
        func: bif_prim_file_sync_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "datasync",
        arity: 1,
        cost: 5,
        func: bif_prim_file_datasync_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "advise",
        arity: 4,
        cost: 5,
        func: bif_prim_file_advise_4_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "allocate",
        arity: 3,
        cost: 10,
        func: bif_prim_file_allocate_3_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "copy",
        arity: 3,
        cost: 20,
        func: bif_prim_file_copy_3_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "sendfile",
        arity: 8,
        cost: 20,
        func: bif_prim_file_sendfile_8_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "internal_get_nif_resource",
        arity: 1,
        cost: 3,
        func: bif_prim_file_internal_get_nif_resource_1_shim,
    },
    BifEntry {
        module: "prim_file",
        function: "get_handle",
        arity: 1,
        cost: 3,
        func: bif_prim_file_get_handle_1_shim,
    },
    // -----------------------------------------------------------------------
    // erl_prim_loader
    // -----------------------------------------------------------------------
    BifEntry {
        module: "erl_prim_loader",
        function: "read_file",
        arity: 1,
        cost: 10,
        func: bif_erl_prim_loader_read_file_1_shim,
    },
    BifEntry {
        module: "erl_prim_loader",
        function: "get_file",
        arity: 1,
        cost: 10,
        func: bif_erl_prim_loader_get_file_1_shim,
    },
    BifEntry {
        module: "erl_prim_loader",
        function: "list_dir",
        arity: 1,
        cost: 5,
        func: bif_erl_prim_loader_list_dir_1_shim,
    },
    BifEntry {
        module: "erl_prim_loader",
        function: "read_file_info",
        arity: 1,
        cost: 5,
        func: bif_erl_prim_loader_read_file_info_1_shim,
    },
    BifEntry {
        module: "erl_prim_loader",
        function: "get_cwd",
        arity: 0,
        cost: 1,
        func: bif_erl_prim_loader_get_cwd_0_shim,
    },
    // -----------------------------------------------------------------------
    // file module
    // -----------------------------------------------------------------------
    BifEntry {
        module: "file",
        function: "native_name_encoding",
        arity: 0,
        cost: 1,
        func: bif_file_native_name_encoding_0_shim,
    },
];

/// File NIF rows reachable only from their loaded module's local stub.
///
/// These entries stay separate from [`BIF_REGISTRY`] so an explicit fallback
/// composition cannot accidentally publish them through ordinary MFA lookup.
/// The aggregate builder converts each row to a `PrivateNif` registration.
#[cfg(unix)]
pub static PRIVATE_NIF_REGISTRY: &[BifEntry] = &[BifEntry {
    module: "prim_file",
    function: "get_device_cwd_nif",
    arity: 1,
    cost: 1,
    func: crate::ops::bif_prim_file_get_device_cwd_nif_1_shim,
}];
