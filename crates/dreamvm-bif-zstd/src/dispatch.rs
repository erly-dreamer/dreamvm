//! BIF registry for `dreamvm-bif-zstd`.
//!
//! Mirrors `dreamvm-bif-crypto::dispatch`: a static [`BIF_REGISTRY`] slice the
//! top-level `dreamvm::build_bif_table` explicitly `extend()`s into the merged
//! dispatch table. The `#[bif]` macro also emits an `inventory::submit!` for
//! each BIF, so `BifTable::new()` picks them up when the crate is linked; the
//! explicit extend defeats linker dead-stripping (nothing else references this
//! crate) and is insert-or-skip, so the two mechanisms never double-register.

use dreamvm_error::BifFn;

use crate::{
    bif_compress_1_shim, bif_compress_2_shim, bif_decompress_1_shim, bif_decompress_2_shim,
};

/// One `zstd:*` BIF's MFA + cost + entry pointer. Matches the shape
/// `dreamvm-bif-crypto::BifEntry` uses so `build_bif_table` extends it
/// identically.
pub struct BifEntry {
    /// The Erlang module (`"zstd"`).
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process for the trap setup.
    pub cost: u32,
    /// The per-arity shim (`fn(&[Term]) -> NativeOutcome`).
    pub func: BifFn,
}

/// Reduction cost for a one-shot zstd codec BIF. The heavy work runs on the
/// blocking pool (dirty_cpu), so the in-scheduler cost is just the trap setup;
/// keep it modest but non-trivial.
const ZSTD_CODEC_COST: u32 = 100;

/// The first-surface `zstd:*` BIF registry: one-shot `compress/1` +
/// `decompress/1` (see the crate-level scope note).
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "zstd",
        function: "compress",
        arity: 1,
        cost: ZSTD_CODEC_COST,
        func: bif_compress_1_shim,
    },
    BifEntry {
        module: "zstd",
        function: "compress",
        arity: 2,
        cost: ZSTD_CODEC_COST,
        func: bif_compress_2_shim,
    },
    BifEntry {
        module: "zstd",
        function: "decompress",
        arity: 1,
        cost: ZSTD_CODEC_COST,
        func: bif_decompress_1_shim,
    },
    BifEntry {
        module: "zstd",
        function: "decompress",
        arity: 2,
        cost: ZSTD_CODEC_COST,
        func: bif_decompress_2_shim,
    },
];
