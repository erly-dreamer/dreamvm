//! The static BIF registry consumed by `dreamvm::build_bif_table`.
//!
//! Same registration shape as `dreamvm-bif-crypto` / `dreamvm-bif-lists`:
//! the `#[bif]` macro (ADR 0003) generates `{orig_name}_shim` for each BIF
//! body in `ops`; the registry exposes a `BifEntry` slice the canonical
//! builder merges in.

use dreamvm_error::Exception;
use dreamvm_term::Term;

/// Local BIF function pointer alias. Mirrors `dreamvm_bif_erlang::BifFn`; the
/// canonical builder in `dreamvm` casts entries to that pointer at merge
/// time, so the alias is structurally identical.
pub type BifFn = fn(args: &[Term]) -> Result<Term, Exception>;

use crate::ops::{
    bif_erl_prim_loader_read_file_1_shim, bif_file_native_name_encoding_0_shim,
    bif_prim_file_get_cwd_0_shim, bif_prim_file_list_dir_1_shim, bif_prim_file_read_file_1_shim,
    bif_prim_file_read_file_info_1_shim, bif_prim_file_read_file_info_2_shim,
    bif_prim_file_set_cwd_1_shim,
};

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
    /// The BIF body function pointer (macro-generated shim).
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
        function: "list_dir",
        arity: 1,
        cost: 5,
        func: bif_prim_file_list_dir_1_shim,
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
    BifEntry {
        module: "erl_prim_loader",
        function: "read_file",
        arity: 1,
        cost: 10,
        func: bif_erl_prim_loader_read_file_1_shim,
    },
    BifEntry {
        module: "file",
        function: "native_name_encoding",
        arity: 0,
        cost: 1,
        func: bif_file_native_name_encoding_0_shim,
    },
];
