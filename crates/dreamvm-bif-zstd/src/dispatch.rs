//! BIF registry for `dreamvm-bif-zstd`.
//!
//! Mirrors `dreamvm-bif-crypto::dispatch`: a static [`BIF_REGISTRY`] slice the
//! top-level `dreamvm::build_bif_table` explicitly `extend()`s into the merged
//! dispatch table. The `#[bif]` macro also emits an `inventory::submit!` for
//! each BIF, so `BifTable::new()` picks them up when the crate is linked; the
//! explicit extend defeats linker dead-stripping (nothing else references this
//! crate) and is insert-or-skip, so the two mechanisms never double-register.
//!
//! ## Every entry is a `zstd.beam` `-nifs([...])` primitive
//!
//! DREAM does not intercept the high-level `zstd:compress`/`decompress`/... MFAs
//! -- those run as real `zstd.beam` bytecode. It registers only the leaf NIFs
//! the module declares in its `-nifs([...])` attribute, so the `-nifs`
//! local-call BIF intercept (`dreamvm-ir` lower pass) dispatches the module's
//! own local calls to these native bodies. See the crate-level docs.

use dreamvm_error::BifFn;

use crate::{
    compress_close_nif_shim, compress_reset_nif_shim, compress_stream_nif_shim,
    create_cdict_nif_shim, create_ddict_nif_shim, decompress_close_nif_shim,
    decompress_reset_nif_shim, decompress_stream_nif_shim, get_compress_parameter_nif_shim,
    get_decompress_parameter_nif_shim, get_dict_id_from_cdict_nif_shim,
    get_dict_id_from_ddict_nif_shim, get_dict_id_from_dict_nif_shim,
    get_dict_id_from_frame_nif_shim, get_frame_header_nif_shim, init_compress_nif_shim,
    init_decompress_nif_shim, load_compress_dictionary_nif_shim,
    load_decompress_dictionary_nif_shim, ref_compress_dictionary_nif_shim,
    ref_decompress_dictionary_nif_shim, set_compress_parameter_nif_shim,
    set_decompress_parameter_nif_shim, set_pledged_src_size_nif_shim,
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
    /// Reduction cost charged to the calling process for the BIF.
    pub cost: u32,
    /// The per-arity shim (`fn(&[Term]) -> NativeOutcome`).
    pub func: BifFn,
}

/// The `zstd:*` NIF registry -- the low-level `-nifs([...])` primitives OTP's
/// `zstd.beam` drives. Function names match `zstd.erl`'s `-nifs` attribute
/// exactly (including the mixed-case `getDictId_*` names).
pub static BIF_REGISTRY: &[BifEntry] = &[
    // --- compression context ---
    BifEntry {
        module: "zstd",
        function: "init_compress_nif",
        arity: 0,
        cost: 20,
        func: init_compress_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "compress_stream_nif",
        arity: 3,
        cost: 100,
        func: compress_stream_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "set_pledged_src_size_nif",
        arity: 2,
        cost: 20,
        func: set_pledged_src_size_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "set_compress_parameter_nif",
        arity: 3,
        cost: 20,
        func: set_compress_parameter_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "get_compress_parameter_nif",
        arity: 2,
        cost: 20,
        func: get_compress_parameter_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "load_compress_dictionary_nif",
        arity: 2,
        cost: 60,
        func: load_compress_dictionary_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "ref_compress_dictionary_nif",
        arity: 2,
        cost: 20,
        func: ref_compress_dictionary_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "compress_reset_nif",
        arity: 1,
        cost: 20,
        func: compress_reset_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "compress_close_nif",
        arity: 1,
        cost: 20,
        func: compress_close_nif_shim,
    },
    // --- decompression context ---
    BifEntry {
        module: "zstd",
        function: "init_decompress_nif",
        arity: 0,
        cost: 20,
        func: init_decompress_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "decompress_stream_nif",
        arity: 3,
        cost: 100,
        func: decompress_stream_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "set_decompress_parameter_nif",
        arity: 3,
        cost: 20,
        func: set_decompress_parameter_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "get_decompress_parameter_nif",
        arity: 2,
        cost: 20,
        func: get_decompress_parameter_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "load_decompress_dictionary_nif",
        arity: 2,
        cost: 60,
        func: load_decompress_dictionary_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "ref_decompress_dictionary_nif",
        arity: 2,
        cost: 20,
        func: ref_decompress_dictionary_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "decompress_reset_nif",
        arity: 1,
        cost: 20,
        func: decompress_reset_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "decompress_close_nif",
        arity: 1,
        cost: 20,
        func: decompress_close_nif_shim,
    },
    // --- dictionaries ---
    BifEntry {
        module: "zstd",
        function: "create_cdict_nif",
        arity: 2,
        cost: 100,
        func: create_cdict_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "create_ddict_nif",
        arity: 1,
        cost: 100,
        func: create_ddict_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "getDictId_fromCDict_nif",
        arity: 1,
        cost: 10,
        func: get_dict_id_from_cdict_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "getDictId_fromDDict_nif",
        arity: 1,
        cost: 10,
        func: get_dict_id_from_ddict_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "getDictId_fromDict_nif",
        arity: 1,
        cost: 10,
        func: get_dict_id_from_dict_nif_shim,
    },
    BifEntry {
        module: "zstd",
        function: "getDictId_fromFrame_nif",
        arity: 1,
        cost: 10,
        func: get_dict_id_from_frame_nif_shim,
    },
    // --- frame header ---
    BifEntry {
        module: "zstd",
        function: "get_frame_header_nif",
        arity: 1,
        cost: 10,
        func: get_frame_header_nif_shim,
    },
];
