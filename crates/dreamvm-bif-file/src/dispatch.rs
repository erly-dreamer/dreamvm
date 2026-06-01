//! The static BIF registry consumed by `dreamvm::build_bif_table`.
//!
//! Same registration shape as `dreamvm-bif-crypto` / `dreamvm-bif-lists`:
//! per-arity shims unwrap the `&[Term]` slice into the concrete BIF body
//! signature, and the registry exposes a `BifEntry` slice the canonical
//! builder merges in.

use dreamvm_error::Exception;
use dreamvm_term::Term;

/// Local BIF function pointer alias. Mirrors `dreamvm_bif_erlang::BifFn`; the
/// canonical builder in `dreamvm` casts entries to that pointer at merge
/// time, so the alias is structurally identical.
pub type BifFn = fn(args: &[Term]) -> Result<Term, Exception>;

use crate::ops::{
    ERL_PRIM_LOADER_READ_FILE_COST, FILE_NATIVE_NAME_ENCODING_COST, PRIM_FILE_GET_CWD_COST,
    PRIM_FILE_LIST_DIR_COST, PRIM_FILE_READ_FILE_COST, PRIM_FILE_READ_FILE_INFO_COST,
    PRIM_FILE_SET_CWD_COST, bif_erl_prim_loader_read_file_1, bif_file_native_name_encoding_0,
    bif_prim_file_get_cwd_0, bif_prim_file_list_dir_1, bif_prim_file_read_file_1,
    bif_prim_file_read_file_info_1, bif_prim_file_read_file_info_2, bif_prim_file_set_cwd_1,
};

// ---------------------------------------------------------------------------
// Per-arity shims
// ---------------------------------------------------------------------------

fn shim_prim_file_read_file_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_prim_file_read_file_1(args[0].clone())
}

fn shim_prim_file_read_file_info_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_prim_file_read_file_info_1(args[0].clone())
}

fn shim_prim_file_read_file_info_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_prim_file_read_file_info_2(args[0].clone(), args[1].clone())
}

fn shim_prim_file_list_dir_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_prim_file_list_dir_1(args[0].clone())
}

fn shim_prim_file_get_cwd_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    bif_prim_file_get_cwd_0()
}

fn shim_prim_file_set_cwd_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_prim_file_set_cwd_1(args[0].clone())
}

fn shim_erl_prim_loader_read_file_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_erl_prim_loader_read_file_1(args[0].clone())
}

fn shim_file_native_name_encoding_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    bif_file_native_name_encoding_0()
}

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry (same shape as
/// `dreamvm-bif-crypto::BifEntry` -- the canonical builder consumes the
/// fields by name).
pub struct BifEntry {
    /// The Erlang module (`"prim_file"` or `"erl_prim_loader"`).
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The BIF body function pointer (via per-arity shim).
    pub func: BifFn,
}

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// The v0.5 Phase 1 static registry for the boot-path file BIFs.
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "prim_file",
        function: "read_file",
        arity: 1,
        cost: PRIM_FILE_READ_FILE_COST,
        func: shim_prim_file_read_file_1,
    },
    BifEntry {
        module: "prim_file",
        function: "read_file_info",
        arity: 1,
        cost: PRIM_FILE_READ_FILE_INFO_COST,
        func: shim_prim_file_read_file_info_1,
    },
    BifEntry {
        module: "prim_file",
        function: "read_file_info",
        arity: 2,
        cost: PRIM_FILE_READ_FILE_INFO_COST,
        func: shim_prim_file_read_file_info_2,
    },
    BifEntry {
        module: "prim_file",
        function: "list_dir",
        arity: 1,
        cost: PRIM_FILE_LIST_DIR_COST,
        func: shim_prim_file_list_dir_1,
    },
    BifEntry {
        module: "prim_file",
        function: "get_cwd",
        arity: 0,
        cost: PRIM_FILE_GET_CWD_COST,
        func: shim_prim_file_get_cwd_0,
    },
    BifEntry {
        module: "prim_file",
        function: "set_cwd",
        arity: 1,
        cost: PRIM_FILE_SET_CWD_COST,
        func: shim_prim_file_set_cwd_1,
    },
    BifEntry {
        module: "erl_prim_loader",
        function: "read_file",
        arity: 1,
        cost: ERL_PRIM_LOADER_READ_FILE_COST,
        func: shim_erl_prim_loader_read_file_1,
    },
    BifEntry {
        module: "file",
        function: "native_name_encoding",
        arity: 0,
        cost: FILE_NATIVE_NAME_ENCODING_COST,
        func: shim_file_native_name_encoding_0,
    },
];
