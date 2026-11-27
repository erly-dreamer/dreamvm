//! Static-function-pointer `CoreBifRegistry` (`#![forbid(unsafe_code)]`, zero `dyn`)
//! covering hot OTP 29 BIFs across `erlang:*`, `lists:*`, `maps:*`, `binary:*`, and `ets:*`,
//! returning single-register `BifRet<'call>` (`8 B` in `rax`, `ERR_SENTINEL_TAG = 0x7D`).

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, OnceLock};

use crate::sandbox::{BifVisibilityMask, SandboxSurface, TRUSTED_BIF_VISIBILITY_MASK};
use crate::{BifCtx, BifErr, BifRet, BifVal, bif_element, bif_hd, bif_tl};
use dreamvm_core_heap::bigint::from_u64;
use dreamvm_core_heap::binary::{
    alloc_binary_raw, binary_byte_size_raw, binary_part_signed_raw, read_binary,
    read_binary_bytes_any_offset,
};
use dreamvm_core_heap::bs_create::MAX_BS_CREATE_BYTES;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::etf_wire::{
    ETF_VERSION_MAGIC, EtfDecodeErr, EtfDecodeOpts, EtfEncodeErr, EtfEncodeOpts, ResolveLocalFunFn,
    VmIdentity, decode_etf_v131_to_heap, encode_etf_v131_with_funs,
};
use dreamvm_core_heap::ets::{ETS_TID_REF_FLAG, EtsRegistry};
use dreamvm_core_heap::ets_full::{CounterOp, EtsTableType};
use dreamvm_core_heap::flatmap::{
    alloc_flatmap_keys, alloc_flatmap_sharing_keys, alloc_flatmap_with_descriptor_raw,
};
use dreamvm_core_heap::hamt::{
    alloc_hamt_from_pairs_with_atoms, hamt_head_size, hamt_remove_raw_with_atoms,
    map_put_raw_with_atoms,
};
use dreamvm_core_heap::match_spec::{CompiledMatchSpec, LocalProcess};
use dreamvm_core_heap::persistent_term::CorePersistentTermTable;
use dreamvm_core_heap::region::{HeapErr, TurnRead, compute_flatmap_flags};
use dreamvm_core_heap::term_cmp::{
    collect_map_pairs, map_get_general_with_atoms, map_key_cmp, term_eq_arith,
    term_eq_exact_with_atoms,
};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, ATOM_UNDEFINED, AtomTable, CLOSURE_FLAG_EXT_FUN,
    EMPTY_TUPLE_RAW, HDR_FLATMAP, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_REFC_BIN,
    HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK,
    TAG_OVERFLOW, TAG_TUPLE,
};

static FALLBACK_ETS: LazyLock<EtsRegistry> = LazyLock::new(EtsRegistry::new);
static FALLBACK_RESOURCES: LazyLock<SharedColdResourceTable> =
    LazyLock::new(SharedColdResourceTable::new);
static FALLBACK_PERSISTENT_TERMS: LazyLock<CorePersistentTermTable> =
    LazyLock::new(CorePersistentTermTable::new);

#[inline]
#[must_use]
pub fn fallback_ets_registry() -> &'static EtsRegistry {
    &FALLBACK_ETS
}

#[inline]
#[must_use]
pub fn fallback_resource_table() -> &'static SharedColdResourceTable {
    &FALLBACK_RESOURCES
}

#[inline]
#[must_use]
pub fn fallback_persistent_term_table() -> &'static CorePersistentTermTable {
    &FALLBACK_PERSISTENT_TERMS
}

/// Execution environment passed to every static `CoreBifFn` entry in `CoreBifRegistry`.
pub struct CoreBifEnv<'ctx, 'call, 'vm> {
    pub ctx: &'ctx mut BifCtx<'call>,
    pub self_pid: RawWord,
    pub atoms: &'vm AtomTable,
    pub ets: &'vm EtsRegistry,
    pub resources: &'vm SharedColdResourceTable,
    pub persistent_terms: &'vm CorePersistentTermTable,
    /// The VM's scheduler count (OTP `erts_no_schedulers`).
    pub schedulers: usize,
    /// Active capability surface for the VM instance.
    pub sandbox_surface: SandboxSurface,
    /// Per-VM `128 B` `CoreBifRegistry` visibility bitmap.
    pub bif_visibility: &'vm BifVisibilityMask,
    /// Stashes the offending `Map` or `Key` word when returning `BifErr::BadMap` / `BifErr::BadKey`.
    pub bad_culprit: RawWord,
}

impl<'ctx, 'call, 'vm> CoreBifEnv<'ctx, 'call, 'vm> {
    #[inline]
    pub fn with_defaults(
        ctx: &'ctx mut BifCtx<'call>,
        self_pid: RawWord,
        atoms: &'vm AtomTable,
        ets: &'vm EtsRegistry,
    ) -> Self {
        Self {
            ctx,
            self_pid,
            atoms,
            ets,
            resources: fallback_resource_table(),
            persistent_terms: fallback_persistent_term_table(),
            schedulers: 1,
            sandbox_surface: SandboxSurface::TrustedNode,
            bif_visibility: &TRUSTED_BIF_VISIBILITY_MASK,
            bad_culprit: RawWord::nil(),
        }
    }

    #[inline(always)]
    pub fn turn_read<'a>(&'a self) -> TurnRead<'a, 'call> {
        let young_ro = &self.ctx.heap.young[..self.ctx.heap.young_top];
        let old_ro = self.ctx.heap.old;
        let lit_ro = self.ctx.heap.lit;
        TurnRead::new([young_ro, old_ro, lit_ro, &[]], self.ctx.heap.bins)
    }

    /// Returns the calling actor's live remaining reduction budget for the current turn.
    #[inline(always)]
    #[must_use]
    pub fn reductions_remaining(&self) -> u32 {
        self.ctx.reductions_remaining
    }

    /// Downcasts the active per-VM filesystem subsystem handle attached to `self.ctx`.
    #[inline(always)]
    #[must_use]
    pub fn file_subsystem<T: 'static + Send + Sync>(&self) -> Option<Arc<T>> {
        let sub = self.ctx.file_subsystem.as_ref()?;
        Arc::downcast::<T>(Arc::clone(sub)).ok()
    }

    /// Downcasts the active per-VM socket subsystem handle attached to `self.ctx`.
    #[inline(always)]
    #[must_use]
    pub fn socket_subsystem<T: 'static + Send + Sync>(&self) -> Option<Arc<T>> {
        let sub = self.ctx.socket_subsystem.as_ref()?;
        Arc::downcast::<T>(Arc::clone(sub)).ok()
    }
}

/// Zero-`dyn` static BIF function pointer returning `BifRet<'call>` in `rax`.
pub type CoreBifFn = for<'ctx, 'call, 'vm> fn(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call>;

#[derive(Clone, Copy)]
pub struct CoreBifEntry {
    pub module: &'static str,
    pub name: &'static str,
    pub arity: u8,
    pub func: CoreBifFn,
}

/// Link-time `inventory` descriptor for direct v2 and compat-v1 `#[bif]` functions
/// returning single-register `BifRet<'call>` (`8 B` in `%rax`).
#[derive(Clone, Copy)]
pub struct CoreBifRegistration {
    /// BEAM module name.
    pub module: &'static str,
    /// BEAM function name.
    pub function: &'static str,
    /// BEAM arity.
    pub arity: u32,
    /// Declared base reduction cost (`1` when defaulted).
    pub base_cost: u32,
    /// Optional capability introspection tag (`None` for untagged BIFs),
    /// exposed via `dreamvm mcp`; runtime BIF visibility is enforced by MFA
    /// through `SandboxSurface` / `BifVisibilityMask` (while `#[bif]` still
    /// enforces its compile-time stateless-callback check).
    pub capability: Option<&'static str>,
    /// Whether BEAM resolves this through external MFA lookup (`true`) or private NIF stub (`false`).
    pub is_public: bool,
    /// Whether this registration declares process-context access (`wants_process = true`).
    pub wants_process: bool,
    /// Static `CoreBifFn` entry point (`env: &mut CoreBifEnv, args: &[BifVal] -> BifRet`).
    pub func: CoreBifFn,
    /// Declaring Cargo package name.
    pub native_impl: &'static str,
    /// Declaring Rust module path.
    pub origin: &'static str,
}

inventory::collect!(CoreBifRegistration);

/// Static `&'static [CoreBifEntry]` slice contributed by an upper-layer crate
/// (such as `dreamvm-bif-stdlib`).
#[derive(Clone, Copy)]
pub struct CoreBifTableContribution {
    /// Deterministic merge order (`0` before `1`, etc.).
    pub priority: u8,
    /// Static BIF entry slice.
    pub entries: &'static [CoreBifEntry],
}

inventory::collect!(CoreBifTableContribution);

/// Compression callback signature for [`EtfZlibCodec`].
pub type EtfZlibCompressFn = fn(input: &[u8], level: u8) -> Option<Vec<u8>>;
/// Decompression callback signature for [`EtfZlibCodec`].
pub type EtfZlibDecompressFn =
    fn(input: &[u8], expected_uncompressed_len: usize) -> Option<(Vec<u8>, usize)>;

/// Optional zlib codec hook for `term_to_binary/2 [compressed]` and compressed `binary_to_term/1,2`,
/// registered by `dreamvm-bif-stdlib`.
#[derive(Clone, Copy)]
pub struct EtfZlibCodec {
    /// Compresses `input` at `level` (`1..=9`) with zlib framing.
    pub compress: EtfZlibCompressFn,
    /// Decompresses `input` into a buffer starting with `ETF_VERSION_MAGIC`, verifying exact
    /// `expected_uncompressed_len`, returning `(decompressed_with_magic, bytes_consumed)`.
    pub decompress: EtfZlibDecompressFn,
}

static ETF_ZLIB_CODEC: OnceLock<EtfZlibCodec> = OnceLock::new();

/// Registers the process-wide zlib codec used by `term_to_binary/2` / `binary_to_term/1,2`.
pub fn register_etf_zlib_codec(codec: EtfZlibCodec) {
    let _ = ETF_ZLIB_CODEC.set(codec);
}

/// Optional yielding-BIF hooks registered by `dreamvm-bif-stdlib` for large
/// `erlang:iolist_to_binary/1`, `lists:reverse/2`, and `maps:merge/2` inputs.
#[derive(Clone, Copy)]
pub struct CoreYieldingHooks {
    pub is_whole_byte_bitstring: fn(&dreamvm_core_heap::region::HeapMut<'_>, RawWord) -> bool,
    pub list_to_binary: for<'call> fn(&mut BifCtx<'call>, RawWord) -> BifRet<'call>,
    pub lists_reverse: for<'call> fn(&mut BifCtx<'call>, RawWord, RawWord) -> BifRet<'call>,
    pub maps_merge_builds_in_slices:
        fn(&dreamvm_core_heap::region::HeapMut<'_>, RawWord, RawWord) -> bool,
    pub maps_merge_start:
        for<'call> fn(&mut BifCtx<'call>, &AtomTable, RawWord, RawWord) -> BifRet<'call>,
}

static CORE_YIELDING_HOOKS: OnceLock<CoreYieldingHooks> = OnceLock::new();

/// Registers cooperative yielding implementations for `iolist_to_binary/1`, `lists:reverse/2`,
/// and `maps:merge/2`.
pub fn register_core_yielding_hooks(hooks: CoreYieldingHooks) {
    let _ = CORE_YIELDING_HOOKS.set(hooks);
}

static CONTRIB_CORE_BIFS: LazyLock<Vec<CoreBifEntry>> = LazyLock::new(|| {
    let mut contribs: Vec<&CoreBifTableContribution> = inventory::iter::<CoreBifTableContribution>
        .into_iter()
        .collect();
    contribs.sort_by_key(|c| (c.priority, c.entries.first().map_or("", |e| e.module)));
    let mut out = Vec::new();
    for c in contribs {
        out.extend_from_slice(c.entries);
    }
    out
});

pub static CORE_BIF_TABLE: &[CoreBifEntry] = &[
    // --- `erlang:*` ---
    CoreBifEntry {
        module: "erlang",
        name: "hd",
        arity: 1,
        func: cbif_erlang_hd,
    },
    CoreBifEntry {
        module: "erlang",
        name: "tl",
        arity: 1,
        func: cbif_erlang_tl,
    },
    CoreBifEntry {
        module: "erlang",
        name: "element",
        arity: 2,
        func: cbif_erlang_element,
    },
    CoreBifEntry {
        module: "erlang",
        name: "setelement",
        arity: 3,
        func: cbif_erlang_setelement,
    },
    CoreBifEntry {
        module: "erlang",
        name: "tuple_size",
        arity: 1,
        func: cbif_erlang_tuple_size,
    },
    CoreBifEntry {
        module: "erlang",
        name: "map_size",
        arity: 1,
        func: cbif_erlang_map_size,
    },
    CoreBifEntry {
        module: "erlang",
        name: "byte_size",
        arity: 1,
        func: cbif_erlang_byte_size,
    },
    CoreBifEntry {
        module: "erlang",
        name: "bit_size",
        arity: 1,
        func: cbif_erlang_bit_size,
    },
    CoreBifEntry {
        module: "erlang",
        name: "length",
        arity: 1,
        func: cbif_erlang_length,
    },
    CoreBifEntry {
        module: "erlang",
        name: "self",
        arity: 0,
        func: cbif_erlang_self,
    },
    CoreBifEntry {
        module: "erlang",
        name: "make_ref",
        arity: 0,
        func: cbif_erlang_make_ref,
    },
    CoreBifEntry {
        module: "erlang",
        name: "make_fun",
        arity: 3,
        func: cbif_erlang_make_fun_3,
    },
    CoreBifEntry {
        module: "erlang",
        name: "pid_to_list",
        arity: 1,
        func: cbif_erlang_pid_to_list_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "list_to_pid",
        arity: 1,
        func: cbif_erlang_list_to_pid_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "ref_to_list",
        arity: 1,
        func: cbif_erlang_ref_to_list_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "port_to_list",
        arity: 1,
        func: cbif_erlang_port_to_list_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "phash",
        arity: 2,
        func: cbif_erlang_phash_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "phash2",
        arity: 1,
        func: cbif_erlang_phash2_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "phash2",
        arity: 2,
        func: cbif_erlang_phash2_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "iolist_to_binary",
        arity: 1,
        func: cbif_erlang_iolist_to_binary,
    },
    CoreBifEntry {
        module: "erlang",
        name: "map_get",
        arity: 2,
        func: cbif_maps_get_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "is_map_key",
        arity: 2,
        func: cbif_erlang_is_map_key,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_part",
        arity: 2,
        func: cbif_binary_part_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_part",
        arity: 3,
        func: cbif_binary_part_3,
    },
    CoreBifEntry {
        module: "erlang",
        name: "term_to_binary",
        arity: 1,
        func: cbif_erlang_term_to_binary_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "term_to_binary",
        arity: 2,
        func: cbif_erlang_term_to_binary_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_to_term",
        arity: 1,
        func: cbif_erlang_binary_to_term_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_to_term",
        arity: 2,
        func: cbif_erlang_binary_to_term_2,
    },
    // --- `lists:*` ---
    CoreBifEntry {
        module: "lists",
        name: "reverse",
        arity: 2,
        func: cbif_lists_reverse_2,
    },
    CoreBifEntry {
        module: "lists",
        name: "member",
        arity: 2,
        func: cbif_lists_member,
    },
    CoreBifEntry {
        module: "lists",
        name: "keyfind",
        arity: 3,
        func: cbif_lists_keyfind,
    },
    // --- `maps:*` ---
    CoreBifEntry {
        module: "maps",
        name: "get",
        arity: 2,
        func: cbif_maps_get_2,
    },
    // `maps_is_key_2` (erl_map.c), which `erlang:is_map_key/2` calls.
    CoreBifEntry {
        module: "maps",
        name: "is_key",
        arity: 2,
        func: cbif_erlang_is_map_key,
    },
    CoreBifEntry {
        module: "maps",
        name: "get",
        arity: 3,
        func: cbif_maps_get_3,
    },
    CoreBifEntry {
        module: "maps",
        name: "put",
        arity: 3,
        func: cbif_maps_put,
    },
    CoreBifEntry {
        module: "maps",
        name: "find",
        arity: 2,
        func: cbif_maps_find,
    },
    CoreBifEntry {
        module: "maps",
        name: "remove",
        arity: 2,
        func: cbif_maps_remove,
    },
    CoreBifEntry {
        module: "maps",
        name: "merge",
        arity: 2,
        func: cbif_maps_merge,
    },
    // --- `binary:*` ---
    CoreBifEntry {
        module: "binary",
        name: "part",
        arity: 2,
        func: cbif_binary_part_2,
    },
    CoreBifEntry {
        module: "binary",
        name: "part",
        arity: 3,
        func: cbif_binary_part_3,
    },
    CoreBifEntry {
        module: "binary",
        name: "copy",
        arity: 1,
        func: cbif_binary_copy_1,
    },
    CoreBifEntry {
        module: "binary",
        name: "copy",
        arity: 2,
        func: cbif_binary_copy_2,
    },
    // --- `ets:*` (4-mode `ets_full::EtsTable` + `DirectMatchSpec`) ---
    CoreBifEntry {
        module: "ets",
        name: "new",
        arity: 2,
        func: cbif_ets_new,
    },
    CoreBifEntry {
        module: "ets",
        name: "insert",
        arity: 2,
        func: cbif_ets_insert,
    },
    CoreBifEntry {
        module: "ets",
        name: "insert_new",
        arity: 2,
        func: cbif_ets_insert_new,
    },
    CoreBifEntry {
        module: "ets",
        name: "lookup",
        arity: 2,
        func: cbif_ets_lookup,
    },
    CoreBifEntry {
        module: "ets",
        name: "lookup_element",
        arity: 3,
        func: cbif_ets_lookup_element,
    },
    CoreBifEntry {
        module: "ets",
        name: "lookup_element",
        arity: 4,
        func: cbif_ets_lookup_element_4,
    },
    CoreBifEntry {
        module: "ets",
        name: "delete",
        arity: 1,
        func: cbif_ets_delete_1,
    },
    CoreBifEntry {
        module: "ets",
        name: "delete",
        arity: 2,
        func: cbif_ets_delete_2,
    },
    CoreBifEntry {
        module: "ets",
        name: "delete_object",
        arity: 2,
        func: cbif_ets_delete_object,
    },
    CoreBifEntry {
        module: "ets",
        name: "delete_all_objects",
        arity: 1,
        func: cbif_ets_delete_all_objects,
    },
    CoreBifEntry {
        module: "ets",
        name: "member",
        arity: 2,
        func: cbif_ets_member,
    },
    CoreBifEntry {
        module: "ets",
        name: "take",
        arity: 2,
        func: cbif_ets_take,
    },
    CoreBifEntry {
        module: "ets",
        name: "tab2list",
        arity: 1,
        func: cbif_ets_tab2list,
    },
    CoreBifEntry {
        module: "ets",
        name: "whereis",
        arity: 1,
        func: cbif_ets_whereis,
    },
    CoreBifEntry {
        module: "ets",
        name: "all",
        arity: 0,
        func: cbif_ets_all,
    },
    CoreBifEntry {
        module: "ets",
        name: "first",
        arity: 1,
        func: cbif_ets_first,
    },
    CoreBifEntry {
        module: "ets",
        name: "last",
        arity: 1,
        func: cbif_ets_last,
    },
    CoreBifEntry {
        module: "ets",
        name: "next",
        arity: 2,
        func: cbif_ets_next,
    },
    CoreBifEntry {
        module: "ets",
        name: "prev",
        arity: 2,
        func: cbif_ets_prev,
    },
    CoreBifEntry {
        module: "ets",
        name: "slot",
        arity: 2,
        func: cbif_ets_slot,
    },
    CoreBifEntry {
        module: "ets",
        name: "update_counter",
        arity: 3,
        func: cbif_ets_update_counter_3,
    },
    CoreBifEntry {
        module: "ets",
        name: "update_counter",
        arity: 4,
        func: cbif_ets_update_counter_4,
    },
    CoreBifEntry {
        module: "ets",
        name: "update_element",
        arity: 3,
        func: cbif_ets_update_element,
    },
    CoreBifEntry {
        module: "ets",
        name: "select",
        arity: 2,
        func: cbif_ets_select,
    },
    CoreBifEntry {
        module: "ets",
        name: "select_count",
        arity: 2,
        func: cbif_ets_select_count,
    },
    CoreBifEntry {
        module: "ets",
        name: "select_delete",
        arity: 2,
        func: cbif_ets_select_delete,
    },
    CoreBifEntry {
        module: "ets",
        name: "match_object",
        arity: 2,
        func: cbif_ets_match_object,
    },
    CoreBifEntry {
        module: "ets",
        name: "match",
        arity: 2,
        func: cbif_ets_match,
    },
    CoreBifEntry {
        module: "ets",
        name: "match_delete",
        arity: 2,
        func: cbif_ets_match_delete,
    },
    CoreBifEntry {
        module: "ets",
        name: "info",
        arity: 1,
        func: cbif_ets_info_1,
    },
    CoreBifEntry {
        module: "ets",
        name: "info",
        arity: 2,
        func: cbif_ets_info_2,
    },
    CoreBifEntry {
        module: "ets",
        name: "safe_fixtable",
        arity: 2,
        func: cbif_ets_safe_fixtable,
    },
    CoreBifEntry {
        module: "ets",
        name: "first_lookup",
        arity: 1,
        func: cbif_ets_first_lookup,
    },
    CoreBifEntry {
        module: "ets",
        name: "last_lookup",
        arity: 1,
        func: cbif_ets_last_lookup,
    },
    CoreBifEntry {
        module: "ets",
        name: "next_lookup",
        arity: 2,
        func: cbif_ets_next_lookup,
    },
    CoreBifEntry {
        module: "ets",
        name: "prev_lookup",
        arity: 2,
        func: cbif_ets_prev_lookup,
    },
    CoreBifEntry {
        module: "erlang",
        name: "++",
        arity: 2,
        func: cbif_erlang_plusplus,
    },
];

pub const EXT_PROVIDER_BASE: usize = 0x4000_0000;

/// Optional external BIF provider hook (used by `dreamvm-bif-traits::v2_bridge` for long-tail
/// stateless/yielding/sync-trap v1 `BifRegistration`s).
#[derive(Clone, Copy)]
pub struct ExternalBifProvider {
    pub resolve: fn(module: &str, name: &str, arity: u8, include_private: bool) -> Option<u32>,
    pub call: for<'ctx, 'call, 'vm> fn(
        ext_idx: u32,
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call>,
    pub has_module: fn(module: &str) -> bool,
}

static INVENTORY_CORE_BIFS: LazyLock<Vec<&'static CoreBifRegistration>> = LazyLock::new(|| {
    let mut list: Vec<&'static CoreBifRegistration> =
        inventory::iter::<CoreBifRegistration>.into_iter().collect();
    list.sort_by_key(|e| (e.module, e.function, e.arity, !e.is_public));
    list
});

fn build_core_bif_index(include_private: bool) -> HashMap<(&'static str, &'static str, u8), usize> {
    let base1 = CORE_BIF_TABLE.len();
    let base2 = base1 + CONTRIB_CORE_BIFS.len();
    let total = base2 + INVENTORY_CORE_BIFS.len();
    let mut map = HashMap::with_capacity(total);
    for (pos, e) in INVENTORY_CORE_BIFS.iter().enumerate() {
        if (include_private || e.is_public)
            && e.module == "ets"
            && let Ok(ar) = u8::try_from(e.arity)
        {
            map.entry((e.module, e.function, ar)).or_insert(base2 + pos);
        }
    }
    for (pos, e) in CORE_BIF_TABLE.iter().enumerate() {
        map.entry((e.module, e.name, e.arity)).or_insert(pos);
    }
    for (pos, e) in CONTRIB_CORE_BIFS.iter().enumerate() {
        map.entry((e.module, e.name, e.arity))
            .or_insert(base1 + pos);
    }
    for (pos, e) in INVENTORY_CORE_BIFS.iter().enumerate() {
        if (include_private || e.is_public)
            && let Ok(ar) = u8::try_from(e.arity)
        {
            map.entry((e.module, e.function, ar)).or_insert(base2 + pos);
        }
    }
    map
}

static PUBLIC_CORE_BIF_INDEX: LazyLock<HashMap<(&'static str, &'static str, u8), usize>> =
    LazyLock::new(|| build_core_bif_index(false));

static ALL_CORE_BIF_INDEX: LazyLock<HashMap<(&'static str, &'static str, u8), usize>> =
    LazyLock::new(|| build_core_bif_index(true));

static EXTERNAL_BIF_PROVIDER: OnceLock<ExternalBifProvider> = OnceLock::new();

/// Slot base reserved for dynamically added `dreamvm dev` `#[bif]` / `#[rustler::nif]` entries
/// (`ADR 0066`). Kept disjoint from static tables and `EXT_PROVIDER_BASE` (`1 << 24`).
const DEV_DYNAMIC_BIF_BASE: usize = 1 << 22;

#[derive(Clone, Copy)]
struct DevBifEntry {
    module: &'static str,
    function: &'static str,
    arity: u8,
    is_public: bool,
    func: CoreBifFn,
    crate_name: &'static str,
    dylib_gen: u32,
}

#[derive(Default)]
struct DevBifTable {
    slot_overrides: HashMap<usize, DevBifEntry>,
    dynamic_entries: Vec<DevBifEntry>,
    dynamic_adaptive: Vec<Arc<AdaptiveBifSlot>>,
    public_index: HashMap<(&'static str, &'static str, u8), usize>,
    all_index: HashMap<(&'static str, &'static str, u8), usize>,
    crate_generations: HashMap<&'static str, u32>,
}

/// Target hardware CPU nanoseconds corresponding to one BEAM reduction (`~0.6 ms` per `4,000` reds).
pub const TARGET_NS_PER_RED: u64 = 150;
/// Turn-boundary slice-overrun threshold (`2 ms`) forcing immediate yield on `RealDriver`.
pub const SLICE_OVERRUN_THRESHOLD_NS: u64 = 2_000_000;
/// EWMA CPU threshold (`1 ms = 1,000 us`) for hysteresis-gated fairness warnings.
pub const FAIRNESS_WARN_CPU_US: u32 = 1_000;
/// Minimum slice overruns required before emitting a routine-unfairness warning.
pub const FAIRNESS_WARN_OVERRUNS: u32 = 3;
/// Maximum adaptive reductions billed by a single synchronous `CoreBifRegistry` call.
pub const MAX_ADAPTIVE_BIF_REDS: u32 = 4_000;
/// Terminal `warmup_stage` (`8`) after exponential cold-start calibration (`1..256`).
pub const WARMUP_STAGE_WARMED: u8 = 8;

const WARMUP_MASKS: [u32; 8] = [0, 1, 3, 7, 15, 31, 63, 255];

/// Read-only snapshot of live hardware-calibrated reduction statistics for a `CoreBifRegistry` slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdaptiveBifStats {
    pub slot: usize,
    pub module: &'static str,
    pub function: &'static str,
    pub arity: u8,
    pub is_rustler_nif: bool,
    pub base_cost: u16,
    pub per_kb_cost: u16,
    pub warmup_stage: u8,
    pub overrun_count: u32,
    pub ewma_cpu_us: u32,
    pub max_cpu_us: u32,
    pub fairness_warnings: u32,
}

/// Hysteresis-gated fairness warning emitted when a warm synchronous native function
/// routinely exceeds a `1 ms` scheduler slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FairnessWarningNotice {
    pub slot: usize,
    pub module: &'static str,
    pub function: &'static str,
    pub arity: u8,
    pub is_rustler_nif: bool,
    pub dylib_gen: u32,
    pub base_cost: u16,
    pub per_kb_cost: u16,
    pub ewma_cpu_us: u32,
    pub max_cpu_us: u32,
    pub overrun_count: u32,
}

/// Cache-line-isolated (`64 B`) adaptive reduction state per BIF slot.
///
/// Once `warmup_stage == 8`, unsampled calls perform a single `Relaxed` load from a permanently
/// `Shared` L1d cache line with zero atomic writes across all `+S` schedulers.
#[repr(align(64))]
pub struct AdaptiveBifSlot {
    packed_cost: AtomicU32,
    warmup_stage: AtomicU8,
    is_rustler_nif: AtomicBool,
    is_user_native: AtomicBool,
    _pad0: [u8; 1],
    overrun_count: AtomicU32,
    ewma_cpu_ns: AtomicU64,
    max_cpu_ns: AtomicU64,
    pending_base_jump: AtomicU16,
    pending_kb_jump: AtomicU16,
    dylib_gen: AtomicU32,
    warned_dev_gen: AtomicU32,
    next_warn_overrun: AtomicU32,
    fairness_warnings: AtomicU32,
}

const _: () = assert!(core::mem::size_of::<AdaptiveBifSlot>() == 64);

impl AdaptiveBifSlot {
    #[inline]
    const fn new(
        initial_base: u16,
        is_rustler_nif: bool,
        is_user_native: bool,
        dylib_gen: u32,
    ) -> Self {
        let clamped = if initial_base == 0 {
            1
        } else if initial_base > MAX_ADAPTIVE_BIF_REDS as u16 {
            MAX_ADAPTIVE_BIF_REDS as u16
        } else {
            initial_base
        };
        Self {
            packed_cost: AtomicU32::new(clamped as u32),
            warmup_stage: AtomicU8::new(0),
            is_rustler_nif: AtomicBool::new(is_rustler_nif),
            is_user_native: AtomicBool::new(is_user_native),
            _pad0: [0; 1],
            overrun_count: AtomicU32::new(0),
            ewma_cpu_ns: AtomicU64::new(0),
            max_cpu_ns: AtomicU64::new(0),
            pending_base_jump: AtomicU16::new(0),
            pending_kb_jump: AtomicU16::new(0),
            dylib_gen: AtomicU32::new(dylib_gen),
            warned_dev_gen: AtomicU32::new(0),
            next_warn_overrun: AtomicU32::new(FAIRNESS_WARN_OVERRUNS),
            fairness_warnings: AtomicU32::new(0),
        }
    }

    #[inline(always)]
    fn unpack_cost(packed: u32) -> (u16, u16) {
        (((packed & 0xFFFF) as u16).max(1), (packed >> 16) as u16)
    }

    #[inline(always)]
    const fn pack_cost(base_cost: u16, per_kb_cost: u16) -> u32 {
        (base_cost as u32) | ((per_kb_cost as u32) << 16)
    }

    #[inline]
    fn ewma_step(old: u16, sample: u16, min_floor: u16) -> u16 {
        let next = if sample > old {
            (((old as u32) * 3 + (sample as u32) + 3) >> 2) as u16
        } else {
            (((old as u32) * 3 + (sample as u32)) >> 2) as u16
        };
        next.clamp(min_floor, MAX_ADAPTIVE_BIF_REDS as u16)
    }

    fn reset_for_reload(
        &self,
        initial_base: u16,
        is_rustler_nif: bool,
        is_user_native: bool,
        dylib_gen: u32,
    ) {
        self.packed_cost.store(
            Self::pack_cost(initial_base.clamp(1, MAX_ADAPTIVE_BIF_REDS as u16), 0),
            Ordering::Relaxed,
        );
        self.warmup_stage.store(0, Ordering::Relaxed);
        self.is_rustler_nif.store(is_rustler_nif, Ordering::Relaxed);
        self.is_user_native.store(is_user_native, Ordering::Relaxed);
        self.overrun_count.store(0, Ordering::Relaxed);
        self.ewma_cpu_ns.store(0, Ordering::Relaxed);
        self.max_cpu_ns.store(0, Ordering::Relaxed);
        self.pending_base_jump.store(0, Ordering::Relaxed);
        self.pending_kb_jump.store(0, Ordering::Relaxed);
        self.dylib_gen.store(dylib_gen, Ordering::Relaxed);
        self.next_warn_overrun
            .store(FAIRNESS_WARN_OVERRUNS, Ordering::Relaxed);
    }

    fn snapshot(&self, slot: usize, mfa: (&'static str, &'static str, u8)) -> AdaptiveBifStats {
        let (base_cost, per_kb_cost) = Self::unpack_cost(self.packed_cost.load(Ordering::Relaxed));
        let ewma_ns = self.ewma_cpu_ns.load(Ordering::Relaxed);
        let max_ns = self.max_cpu_ns.load(Ordering::Relaxed);
        AdaptiveBifStats {
            slot,
            module: mfa.0,
            function: mfa.1,
            arity: mfa.2,
            is_rustler_nif: self.is_rustler_nif.load(Ordering::Relaxed),
            base_cost,
            per_kb_cost,
            warmup_stage: self.warmup_stage.load(Ordering::Relaxed),
            overrun_count: self.overrun_count.load(Ordering::Relaxed),
            ewma_cpu_us: (ewma_ns / 1_000).min(u64::from(u32::MAX)) as u32,
            max_cpu_us: (max_ns / 1_000).min(u64::from(u32::MAX)) as u32,
            fairness_warnings: self.fairness_warnings.load(Ordering::Relaxed),
        }
    }

    fn maybe_latch_warning(
        &self,
        slot: usize,
        stage: u8,
        overruns: u32,
        ewma_ns: u64,
        max_ns: u64,
        (base_cost, per_kb_cost): (u16, u16),
    ) -> Option<FairnessWarningNotice> {
        if !self.is_user_native.load(Ordering::Relaxed) {
            return None;
        }
        let ewma_cpu_us = (ewma_ns / 1_000).min(u64::from(u32::MAX)) as u32;
        if stage < WARMUP_STAGE_WARMED
            || overruns < FAIRNESS_WARN_OVERRUNS
            || ewma_cpu_us < FAIRNESS_WARN_CPU_US
        {
            return None;
        }
        let dylib_gen = self.dylib_gen.load(Ordering::Relaxed);
        if dylib_gen > 0 {
            if self.warned_dev_gen.load(Ordering::Relaxed) == dylib_gen
                || self.warned_dev_gen.swap(dylib_gen, Ordering::Relaxed) == dylib_gen
            {
                return None;
            }
        } else {
            let next_warn = self.next_warn_overrun.load(Ordering::Relaxed);
            if next_warn == 0 || overruns < next_warn {
                return None;
            }
            let doubled = if next_warn == u32::MAX {
                0
            } else {
                next_warn.saturating_mul(2).max(next_warn.saturating_add(1))
            };
            if self
                .next_warn_overrun
                .compare_exchange(next_warn, doubled, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
            {
                return None;
            }
        }
        self.fairness_warnings.fetch_add(1, Ordering::Relaxed);
        let mfa = CoreBifRegistry::slot_mfa(slot).unwrap_or(("<unknown>", "<unknown>", 0));
        let max_cpu_us = (max_ns / 1_000).min(u64::from(u32::MAX)) as u32;
        Some(FairnessWarningNotice {
            slot,
            module: mfa.0,
            function: mfa.1,
            arity: mfa.2,
            is_rustler_nif: self.is_rustler_nif.load(Ordering::Relaxed),
            dylib_gen,
            base_cost,
            per_kb_cost,
            ewma_cpu_us,
            max_cpu_us,
            overrun_count: overruns,
        })
    }

    /// Atomically updates either `base_cost` (`is_base = true`) or `per_kb_cost`
    /// (`is_base = false`) in `packed_cost` while preserving the live sibling component.
    #[inline]
    fn merge_packed_cost(&self, is_base: bool, updated: u16) -> (u16, u16) {
        let mut merged_pair = Self::unpack_cost(self.packed_cost.load(Ordering::Relaxed));
        let _ = self
            .packed_cost
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                let (cur_base, cur_kb) = Self::unpack_cost(cur);
                let (next_base, next_kb) = if is_base {
                    (updated, cur_kb)
                } else {
                    (cur_base, updated)
                };
                merged_pair = (next_base, next_kb);
                let merged = Self::pack_cost(next_base, next_kb);
                (merged != cur).then_some(merged)
            });
        merged_pair
    }

    #[inline]
    fn saturating_inc_overruns(&self) -> u32 {
        match self
            .overrun_count
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                cur.checked_add(1)
            }) {
            Ok(prev) => prev + 1,
            Err(cur) => cur,
        }
    }

    #[cfg(test)]
    #[cold]
    #[inline(never)]
    fn record_sample(
        &self,
        slot: usize,
        w_bytes: u64,
        elapsed_ns: u64,
    ) -> (u16, u16, bool, Option<FairnessWarningNotice>) {
        self.record_sample_with_metered(slot, w_bytes, elapsed_ns, 0)
    }

    #[cold]
    #[inline(never)]
    fn record_sample_with_metered(
        &self,
        slot: usize,
        w_bytes: u64,
        elapsed_ns: u64,
        metered_reds: u32,
    ) -> (u16, u16, bool, Option<FairnessWarningNotice>) {
        let cur_stage = self.warmup_stage.load(Ordering::Relaxed);
        let mut new_ewma = elapsed_ns;
        let _ = self
            .ewma_cpu_ns
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |prev_ewma| {
                let next = if prev_ewma == 0 {
                    elapsed_ns
                } else {
                    (prev_ewma.saturating_mul(3).saturating_add(elapsed_ns)) >> 2
                };
                new_ewma = next;
                if prev_ewma == 0
                    || cur_stage < WARMUP_STAGE_WARMED
                    || next.abs_diff(prev_ewma) > (prev_ewma >> 3)
                {
                    Some(next)
                } else {
                    None
                }
            });
        let prev_max = self.max_cpu_ns.load(Ordering::Relaxed);
        let max_ns = if elapsed_ns > prev_max {
            self.max_cpu_ns
                .fetch_max(elapsed_ns, Ordering::Relaxed)
                .max(elapsed_ns)
        } else {
            prev_max
        };

        let unmetered_ns =
            elapsed_ns.saturating_sub(u64::from(metered_reds).saturating_mul(TARGET_NS_PER_RED));
        let raw_reds = unmetered_ns / TARGET_NS_PER_RED;
        let packed = self.packed_cost.load(Ordering::Relaxed);
        let (old_base, old_kb) = Self::unpack_cost(packed);

        let is_base_sample = w_bytes < 512;
        let (mut new_base, mut new_kb, sample_exceeds_deadband) = if is_base_sample {
            let sample_base = raw_reds.clamp(1, MAX_ADAPTIVE_BIF_REDS as u64) as u16;
            let updated_base = if u32::from(sample_base) > u32::from(old_base) * 4 {
                let prev_jump = self.pending_base_jump.load(Ordering::Relaxed);
                if prev_jump == 0 {
                    self.pending_base_jump.store(sample_base, Ordering::Relaxed);
                    old_base
                } else {
                    self.pending_base_jump.store(0, Ordering::Relaxed);
                    Self::ewma_step(old_base, sample_base, 1)
                }
            } else {
                if self.pending_base_jump.load(Ordering::Relaxed) != 0 {
                    self.pending_base_jump.store(0, Ordering::Relaxed);
                }
                Self::ewma_step(old_base, sample_base, 1)
            };
            (
                updated_base,
                old_kb,
                sample_base.abs_diff(old_base) > (old_base >> 3),
            )
        } else {
            let sample_kb = ((raw_reds.saturating_sub(u64::from(old_base)))
                .saturating_mul(1024)
                .saturating_add(w_bytes >> 1)
                / w_bytes)
                .min(MAX_ADAPTIVE_BIF_REDS as u64) as u16;
            let jump_gate = u32::from(old_kb.max(1)) * 4;
            let updated_kb = if u32::from(sample_kb) > jump_gate {
                let prev_jump = self.pending_kb_jump.load(Ordering::Relaxed);
                if prev_jump == 0 {
                    self.pending_kb_jump.store(sample_kb, Ordering::Relaxed);
                    old_kb
                } else {
                    self.pending_kb_jump.store(0, Ordering::Relaxed);
                    Self::ewma_step(old_kb, sample_kb, 0)
                }
            } else {
                if self.pending_kb_jump.load(Ordering::Relaxed) != 0 {
                    self.pending_kb_jump.store(0, Ordering::Relaxed);
                }
                Self::ewma_step(old_kb, sample_kb, 0)
            };
            (
                old_base,
                updated_kb,
                sample_kb.abs_diff(old_kb) > (old_kb >> 3),
            )
        };

        let next_stage = if cur_stage < WARMUP_STAGE_WARMED {
            let ns = cur_stage + 1;
            let _ = self.warmup_stage.compare_exchange(
                cur_stage,
                ns,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            ns
        } else {
            cur_stage
        };

        if cur_stage < WARMUP_STAGE_WARMED || sample_exceeds_deadband {
            let updated = if is_base_sample { new_base } else { new_kb };
            (new_base, new_kb) = self.merge_packed_cost(is_base_sample, updated);
        }

        let counted_overrun = elapsed_ns >= 1_000_000;
        let overruns = if counted_overrun {
            self.saturating_inc_overruns()
        } else {
            self.overrun_count.load(Ordering::Relaxed)
        };
        let warn = self.maybe_latch_warning(
            slot,
            next_stage,
            overruns,
            new_ewma,
            max_ns,
            (new_base, new_kb),
        );
        (new_base, new_kb, counted_overrun, warn)
    }
}

/// Computes `O(1)` shallow input byte-weight `W` from argument `RawWord` headers without
/// deep heap traversal (`0` for immediates/cons; exact `byte_len` for binaries; `arity * 16`
/// for `Tuple`, `FlatMap`, and `HAMT`).
#[inline(always)]
pub fn shallow_args_byte_weight(heap: &dreamvm_core_heap::HeapMut<'_>, args: &[BifVal<'_>]) -> u64 {
    let mut total: u64 = 0;
    for arg in args {
        let w = arg.raw();
        let tag = w.0 & TAG_MASK;
        if tag != TAG_BOXED && tag != TAG_TUPLE && tag != TAG_OVERFLOW {
            continue;
        }
        if w.0 == EMPTY_TUPLE_RAW {
            continue;
        }
        if tag == TAG_TUPLE || w.as_overflow_ref().is_some_and(|(t, _)| t == TAG_TUPLE) {
            if let Some(tail) = heap.object_tail(w, TAG_TUPLE)
                && let Some(&hdr) = tail.first()
                && (hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
            {
                total = total
                    .saturating_add((RawWord::header_payload(hdr.0) as u64).saturating_mul(16));
            }
            continue;
        }
        if let Some(tail) = heap.object_tail(w, TAG_BOXED)
            && let Some(&hdr) = tail.first()
        {
            match hdr.0 & HDR_SUBTAG_MASK {
                HDR_HEAP_BIN | HDR_REFC_BIN => {
                    total = total.saturating_add(RawWord::header_payload(hdr.0) as u64);
                }
                HDR_SUB_BIN => {
                    if let Some(&bytes_w) = tail.get(3) {
                        total = total.saturating_add(bytes_w.0);
                    }
                }
                HDR_FLATMAP => {
                    total = total
                        .saturating_add((RawWord::header_payload(hdr.0) as u64).saturating_mul(16));
                }
                HDR_HAMT_NODE => {
                    total = total.saturating_add(
                        (hamt_head_size(tail).unwrap_or(0) as u64).saturating_mul(16),
                    );
                }
                _ => {}
            }
        }
    }
    total
}

/// Overflow-safe `u64` adaptive reduction formula with nearest-KiB rounding (`+ 512 >> 10`)
/// clamped to `MAX_ADAPTIVE_BIF_REDS` (`4,000`).
#[inline(always)]
#[must_use]
pub const fn compute_adaptive_reds(base_cost: u16, per_kb_cost: u16, w_bytes: u64) -> u32 {
    let var_reds = (w_bytes
        .saturating_mul(per_kb_cost as u64)
        .saturating_add(512))
        >> 10;
    let reds = (base_cost as u64).saturating_add(var_reds);
    if reds > MAX_ADAPTIVE_BIF_REDS as u64 {
        MAX_ADAPTIVE_BIF_REDS
    } else {
        reds as u32
    }
}

static STATIC_ADAPTIVE_SLOTS: LazyLock<Box<[AdaptiveBifSlot]>> = LazyLock::new(|| {
    let base1 = CORE_BIF_TABLE.len();
    let base2 = base1 + CONTRIB_CORE_BIFS.len();
    let total = base2 + INVENTORY_CORE_BIFS.len();
    let mut vec = Vec::with_capacity(total);
    for _ in 0..base2 {
        vec.push(AdaptiveBifSlot::new(1, false, false, 0));
    }
    for inv in INVENTORY_CORE_BIFS.iter() {
        let is_user_native = !inv.native_impl.starts_with("dreamvm-");
        let is_rustler = !inv.is_public && inv.wants_process && is_user_native;
        let base = inv.base_cost.clamp(1, MAX_ADAPTIVE_BIF_REDS) as u16;
        vec.push(AdaptiveBifSlot::new(base, is_rustler, is_user_native, 0));
    }
    vec.into_boxed_slice()
});

static EXT_ADAPTIVE_SLOTS: LazyLock<std::sync::RwLock<HashMap<u32, Arc<AdaptiveBifSlot>>>> =
    LazyLock::new(|| std::sync::RwLock::new(HashMap::new()));

static HAS_DEV_BIF_OVERRIDES: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static DEV_BIF_TABLE: LazyLock<std::sync::RwLock<DevBifTable>> =
    LazyLock::new(|| std::sync::RwLock::new(DevBifTable::default()));

/// Snapshot of a dev-reloaded native crate recorded in [`CoreBifRegistry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevCrateBifSummary {
    pub crate_name: &'static str,
    pub dylib_gen: u32,
    pub bif_count: usize,
}

pub struct CoreBifRegistry;

impl CoreBifRegistry {
    /// Installs an optional fallback BIF provider (idempotent after first installation).
    pub fn register_external_provider(provider: ExternalBifProvider) {
        let _ = EXTERNAL_BIF_PROVIDER.set(provider);
    }

    /// Atomically installs or updates a `#[bif]` / `#[rustler::nif]` entry from a `dreamvm dev`
    /// `cdylib` generation (`ADR 0066`), returning its stable dispatch `slot`.
    pub fn upsert_dev_bif(
        reg: &CoreBifRegistration,
        crate_name: &'static str,
        dylib_gen: u32,
    ) -> Option<usize> {
        let arity = u8::try_from(reg.arity).ok()?;
        let entry = DevBifEntry {
            module: reg.module,
            function: reg.function,
            arity,
            is_public: reg.is_public,
            func: reg.func,
            crate_name,
            dylib_gen,
        };
        let is_user_native = !crate_name.starts_with("dreamvm-");
        let is_rustler = !reg.is_public && reg.wants_process && is_user_native;
        let init_base = reg.base_cost.clamp(1, MAX_ADAPTIVE_BIF_REDS) as u16;
        let static_slot = ALL_CORE_BIF_INDEX
            .get(&(reg.module, reg.function, arity))
            .copied();
        let mut table = DEV_BIF_TABLE.write().unwrap_or_else(|e| e.into_inner());
        table.crate_generations.insert(crate_name, dylib_gen);
        let slot = if let Some(slot) = static_slot {
            table.slot_overrides.insert(slot, entry);
            if let Some(adaptive) = STATIC_ADAPTIVE_SLOTS.get(slot) {
                adaptive.reset_for_reload(init_base, is_rustler, is_user_native, dylib_gen);
            }
            if reg.is_public {
                table
                    .public_index
                    .insert((reg.module, reg.function, arity), slot);
            } else {
                table
                    .public_index
                    .remove(&(reg.module, reg.function, arity));
            }
            table
                .all_index
                .insert((reg.module, reg.function, arity), slot);
            slot
        } else if let Some(&existing_slot) = table.all_index.get(&(reg.module, reg.function, arity))
        {
            let dyn_idx = existing_slot - DEV_DYNAMIC_BIF_BASE;
            if let Some(dst) = table.dynamic_entries.get_mut(dyn_idx) {
                *dst = entry;
            }
            if let Some(adaptive) = table.dynamic_adaptive.get(dyn_idx) {
                adaptive.reset_for_reload(init_base, is_rustler, is_user_native, dylib_gen);
            }
            if reg.is_public {
                table
                    .public_index
                    .insert((reg.module, reg.function, arity), existing_slot);
            } else {
                table
                    .public_index
                    .remove(&(reg.module, reg.function, arity));
            }
            existing_slot
        } else {
            let dyn_idx = table.dynamic_entries.len();
            let new_slot = DEV_DYNAMIC_BIF_BASE + dyn_idx;
            table.dynamic_entries.push(entry);
            table.dynamic_adaptive.push(Arc::new(AdaptiveBifSlot::new(
                init_base,
                is_rustler,
                is_user_native,
                dylib_gen,
            )));
            table
                .all_index
                .insert((reg.module, reg.function, arity), new_slot);
            if reg.is_public {
                table
                    .public_index
                    .insert((reg.module, reg.function, arity), new_slot);
            }
            new_slot
        };
        HAS_DEV_BIF_OVERRIDES.store(true, core::sync::atomic::Ordering::Release);
        Some(slot)
    }

    /// Fast relaxed/acquire check returning `true` iff at least one `dreamvm dev` BIF/NIF override is active.
    #[inline(always)]
    #[must_use]
    pub fn has_dev_overrides() -> bool {
        HAS_DEV_BIF_OVERRIDES.load(core::sync::atomic::Ordering::Acquire)
    }

    /// Returns summaries of all dev-reloaded native crates registered in this process.
    #[must_use]
    pub fn dev_crate_generations() -> Vec<DevCrateBifSummary> {
        if !HAS_DEV_BIF_OVERRIDES.load(core::sync::atomic::Ordering::Acquire) {
            return Vec::new();
        }
        let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<DevCrateBifSummary> = table
            .crate_generations
            .iter()
            .map(|(&crate_name, &dylib_gen)| {
                let count = table
                    .slot_overrides
                    .values()
                    .chain(table.dynamic_entries.iter())
                    .filter(|e| e.crate_name == crate_name && e.dylib_gen <= dylib_gen)
                    .count();
                DevCrateBifSummary {
                    crate_name,
                    dylib_gen,
                    bif_count: count,
                }
            })
            .collect();
        out.sort_by_key(|s| s.crate_name);
        out
    }

    #[inline]
    fn resolve_internal(
        module: &str,
        name: &str,
        arity: u8,
        include_private: bool,
    ) -> Option<usize> {
        let idx_map = if include_private {
            &*ALL_CORE_BIF_INDEX
        } else {
            &*PUBLIC_CORE_BIF_INDEX
        };
        if let Some(&slot) = idx_map.get(&(module, name, arity)) {
            if !include_private && HAS_DEV_BIF_OVERRIDES.load(core::sync::atomic::Ordering::Acquire)
            {
                let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
                if table
                    .slot_overrides
                    .get(&slot)
                    .is_some_and(|ov| !ov.is_public)
                {
                    return None;
                }
            }
            return Some(slot);
        }
        if HAS_DEV_BIF_OVERRIDES.load(core::sync::atomic::Ordering::Acquire) {
            let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
            let dev_map = if include_private {
                &table.all_index
            } else {
                &table.public_index
            };
            if let Some(&slot) = dev_map.get(&(module, name, arity)) {
                return Some(slot);
            }
        }
        if let Some(ext) = EXTERNAL_BIF_PROVIDER.get()
            && let Some(ext_idx) = (ext.resolve)(module, name, arity, include_private)
        {
            return Some(EXT_PROVIDER_BASE + ext_idx as usize);
        }
        None
    }

    #[inline]
    pub fn resolve_by_names(module: &str, name: &str, arity: u8) -> Option<usize> {
        Self::resolve_internal(module, name, arity, false)
    }

    #[inline]
    pub fn resolve_nif_stub_by_names(module: &str, name: &str, arity: u8) -> Option<usize> {
        Self::resolve_internal(module, name, arity, true)
    }

    pub fn resolve_atoms(
        atoms: &AtomTable,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> Option<usize> {
        atoms
            .with_pair_str(mod_atom, fun_atom, |m, f| {
                Self::resolve_by_names(m, f, arity)
            })
            .flatten()
    }

    /// Whether a native fast path declines some arguments (`decline_call`) to its
    /// module's Erlang definition, which must then keep its own entry instruction.
    #[must_use]
    pub fn declines_to_erlang(module: &str, function: &str, arity: u8) -> bool {
        matches!(
            (module, function, arity),
            ("lists", "seq", 2 | 3)
                | ("lists", "reverse", 1)
                | ("counters", "add" | "sub" | "put", 3)
                | ("counters", "get", 2)
        )
    }

    pub fn resolve_nif_stub_atoms(
        atoms: &AtomTable,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> Option<usize> {
        atoms
            .with_pair_str(mod_atom, fun_atom, |m, f| {
                Self::resolve_nif_stub_by_names(m, f, arity)
            })
            .flatten()
    }

    /// Returns the static table entries contributed by companion BIF crates.
    #[must_use]
    pub fn contrib_bif_entries() -> &'static [CoreBifEntry] {
        &CONTRIB_CORE_BIFS
    }

    /// Collects all unique public `(function, arity)` entries registered for `module`.
    pub fn public_exports_for_module(module: &str) -> Vec<(&'static str, u8)> {
        let mut out = Vec::new();
        for e in CORE_BIF_TABLE.iter().chain(CONTRIB_CORE_BIFS.iter()) {
            if e.module == module && !out.contains(&(e.name, e.arity)) {
                out.push((e.name, e.arity));
            }
        }
        for e in INVENTORY_CORE_BIFS.iter() {
            if e.is_public
                && e.module == module
                && let Ok(ar) = u8::try_from(e.arity)
                && !out.contains(&(e.function, ar))
            {
                out.push((e.function, ar));
            }
        }
        if HAS_DEV_BIF_OVERRIDES.load(core::sync::atomic::Ordering::Acquire) {
            let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
            for e in table.slot_overrides.values() {
                if e.module == module {
                    if e.is_public {
                        if !out.contains(&(e.function, e.arity)) {
                            out.push((e.function, e.arity));
                        }
                    } else {
                        out.retain(|&pair| pair != (e.function, e.arity));
                    }
                }
            }
            for e in &table.dynamic_entries {
                if e.is_public && e.module == module && !out.contains(&(e.function, e.arity)) {
                    out.push((e.function, e.arity));
                }
            }
        }
        out
    }

    #[must_use]
    pub fn has_module_nifs(module: &str) -> bool {
        INVENTORY_CORE_BIFS.iter().any(|e| e.module == module)
            || (HAS_DEV_BIF_OVERRIDES.load(core::sync::atomic::Ordering::Acquire) && {
                let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
                table
                    .slot_overrides
                    .values()
                    .chain(table.dynamic_entries.iter())
                    .any(|e| e.module == module)
            })
            || EXTERNAL_BIF_PROVIDER
                .get()
                .is_some_and(|ext| (ext.has_module)(module))
    }

    /// Total number of static slots across `CORE_BIF_TABLE`, `CONTRIB_CORE_BIFS`, and
    /// `INVENTORY_CORE_BIFS`.
    #[must_use]
    pub fn static_slot_count() -> usize {
        CORE_BIF_TABLE.len() + CONTRIB_CORE_BIFS.len() + INVENTORY_CORE_BIFS.len()
    }

    /// Collects every static slot index matching `module:name/arity` (including both public
    /// and private registrations so mask overrides apply uniformly).
    #[must_use]
    pub fn matching_static_slots(module: &str, name: &str, arity: u8) -> Vec<usize> {
        let mut out = Vec::new();
        let base1 = CORE_BIF_TABLE.len();
        let base2 = base1 + CONTRIB_CORE_BIFS.len();
        for (pos, e) in CORE_BIF_TABLE.iter().enumerate() {
            if e.arity == arity && e.module == module && e.name == name {
                out.push(pos);
            }
        }
        for (pos, e) in CONTRIB_CORE_BIFS.iter().enumerate() {
            if e.arity == arity && e.module == module && e.name == name {
                out.push(base1 + pos);
            }
        }
        for (pos, e) in INVENTORY_CORE_BIFS.iter().enumerate() {
            if e.arity == u32::from(arity) && e.module == module && e.function == name {
                out.push(base2 + pos);
            }
        }
        out
    }

    /// Resolves `(module, function, arity)` metadata for `slot`.
    #[must_use]
    pub fn slot_mfa(slot: usize) -> Option<(&'static str, &'static str, u8)> {
        if (DEV_DYNAMIC_BIF_BASE..EXT_PROVIDER_BASE).contains(&slot) {
            let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
            let e = table.dynamic_entries.get(slot - DEV_DYNAMIC_BIF_BASE)?;
            return Some((e.module, e.function, e.arity));
        }
        if slot >= EXT_PROVIDER_BASE {
            EXTERNAL_BIF_PROVIDER.get()?;
            let _ = u32::try_from(slot - EXT_PROVIDER_BASE).ok()?;
            return Some(("<external>", "<bif>", 0));
        }
        if let Some(e) = CORE_BIF_TABLE.get(slot) {
            return Some((e.module, e.name, e.arity));
        }
        let contrib_idx = slot - CORE_BIF_TABLE.len();
        if let Some(e) = CONTRIB_CORE_BIFS.get(contrib_idx) {
            return Some((e.module, e.name, e.arity));
        }
        let inv_idx = contrib_idx - CONTRIB_CORE_BIFS.len();
        let inv = INVENTORY_CORE_BIFS.get(inv_idx)?;
        let arity = u8::try_from(inv.arity).unwrap_or(u8::MAX);
        Some((inv.module, inv.function, arity))
    }

    fn with_adaptive_slot<R>(slot: usize, f: impl FnOnce(&AdaptiveBifSlot) -> R) -> Option<R> {
        if let Some(s) = STATIC_ADAPTIVE_SLOTS.get(slot) {
            return Some(f(s));
        }
        if (DEV_DYNAMIC_BIF_BASE..EXT_PROVIDER_BASE).contains(&slot) {
            let arc = {
                let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
                table
                    .dynamic_adaptive
                    .get(slot - DEV_DYNAMIC_BIF_BASE)?
                    .clone()
            };
            return Some(f(&arc));
        }
        if slot >= EXT_PROVIDER_BASE {
            EXTERNAL_BIF_PROVIDER.get()?;
            let ext_idx = u32::try_from(slot - EXT_PROVIDER_BASE).ok()?;
            if let Some(arc) = EXT_ADAPTIVE_SLOTS
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&ext_idx)
                .cloned()
            {
                return Some(f(&arc));
            }
            let arc = EXT_ADAPTIVE_SLOTS
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .entry(ext_idx)
                .or_insert_with(|| Arc::new(AdaptiveBifSlot::new(1, false, true, 0)))
                .clone();
            return Some(f(&arc));
        }
        None
    }

    /// Returns a read-only snapshot of live adaptive reduction telemetry for `slot`.
    #[must_use]
    pub fn adaptive_stats(slot: usize) -> Option<AdaptiveBifStats> {
        let mfa = Self::slot_mfa(slot)?;
        Self::with_adaptive_slot(slot, |s| s.snapshot(slot, mfa))
    }

    /// Returns snapshots of adaptive reduction telemetry across all registered BIF slots.
    #[must_use]
    pub fn all_adaptive_stats() -> Vec<AdaptiveBifStats> {
        let mut out = Vec::with_capacity(STATIC_ADAPTIVE_SLOTS.len());
        for (slot, s) in STATIC_ADAPTIVE_SLOTS.iter().enumerate() {
            if let Some(mfa) = Self::slot_mfa(slot) {
                out.push(s.snapshot(slot, mfa));
            }
        }
        if HAS_DEV_BIF_OVERRIDES.load(Ordering::Acquire) {
            let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
            for (idx, (entry, adaptive)) in table
                .dynamic_entries
                .iter()
                .zip(table.dynamic_adaptive.iter())
                .enumerate()
            {
                out.push(adaptive.snapshot(
                    DEV_DYNAMIC_BIF_BASE + idx,
                    (entry.module, entry.function, entry.arity),
                ));
            }
        }
        out
    }

    /// Overrides whether `slot` is reported as a `#[rustler::nif]` callback in fairness hints.
    pub fn mark_slot_rustler_nif(slot: usize, is_rustler_nif: bool) {
        let _ = Self::with_adaptive_slot(slot, |s| {
            s.is_rustler_nif.store(is_rustler_nif, Ordering::Relaxed);
            if is_rustler_nif {
                s.is_user_native.store(true, Ordering::Relaxed);
            }
        });
    }

    /// Resets `slot`'s adaptive state back to cold uncalibrated defaults (`base_cost = 1`).
    pub fn reset_slot_adaptive_state(slot: usize) {
        let _ = Self::with_adaptive_slot(slot, |s| {
            let is_rustler = s.is_rustler_nif.load(Ordering::Relaxed);
            let is_user_native = s.is_user_native.load(Ordering::Relaxed);
            let dylib_gen = s.dylib_gen.load(Ordering::Relaxed);
            s.reset_for_reload(1, is_rustler, is_user_native, dylib_gen);
        });
    }

    /// Records a turn-boundary `SliceOverrun` (`> 2 ms`) against `slot`, optionally resetting
    /// `warmup_stage = 0` when the turn had unbilled reductions remaining (`actor.hot.reds > 0`),
    /// and returning any newly latched fairness warning.
    pub fn record_turn_slice_overrun(
        slot: usize,
        turn_elapsed_ns: u64,
        reset_warmup: bool,
        count_overrun: bool,
    ) -> Option<FairnessWarningNotice> {
        Self::with_adaptive_slot(slot, |s| {
            let prev_max = s.max_cpu_ns.fetch_max(turn_elapsed_ns, Ordering::Relaxed);
            let max_ns = prev_max.max(turn_elapsed_ns);
            let ewma_ns = {
                let mut observed = turn_elapsed_ns;
                let _ = s
                    .ewma_cpu_ns
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |prev| {
                        if prev == 0 {
                            observed = turn_elapsed_ns;
                            Some(turn_elapsed_ns)
                        } else if count_overrun {
                            let next =
                                (prev.saturating_mul(3).saturating_add(turn_elapsed_ns)) >> 2;
                            observed = next;
                            Some(next)
                        } else {
                            observed = prev;
                            None
                        }
                    });
                observed
            };
            let overruns = if count_overrun {
                s.saturating_inc_overruns()
            } else {
                s.overrun_count.load(Ordering::Relaxed)
            };
            let stage = s.warmup_stage.load(Ordering::Relaxed);
            let costs = AdaptiveBifSlot::unpack_cost(s.packed_cost.load(Ordering::Relaxed));
            let warn = s.maybe_latch_warning(slot, stage, overruns, ewma_ns, max_ns, costs);
            if reset_warmup {
                s.warmup_stage.store(0, Ordering::Relaxed);
            }
            warn
        })
        .flatten()
    }

    /// Calls `slot` with two-tier adaptive `(base_cost, per_kb_cost)` reduction accounting when
    /// `real_sample` is `Some((scheduler_tick, clock_fn))` (`RealDriver`), or deterministic
    /// `1 + ctx.extra_reds` with zero host-clock reads when `real_sample` is `None` (`SimDriver`).
    #[inline(always)]
    pub fn call_adaptive<'ctx, 'call, 'vm>(
        slot: usize,
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
        real_sample: Option<(u32, fn() -> u64)>,
    ) -> (BifRet<'call>, u32, bool, Option<FairnessWarningNotice>) {
        env.ctx.extra_reds = 0;
        env.ctx.input_bytes_hint = 0;
        let Some((tick, clock_fn)) = real_sample else {
            let ret = Self::call(slot, env, args);
            return (ret, 1u32.saturating_add(env.ctx.extra_reds), false, None);
        };

        if let Some(adaptive) = STATIC_ADAPTIVE_SLOTS.get(slot) {
            let stage = adaptive.warmup_stage.load(Ordering::Relaxed);
            let should_sample = if stage >= WARMUP_STAGE_WARMED {
                (tick & 4095) == 0
            } else {
                (tick & WARMUP_MASKS[stage as usize]) == 0
            };
            if !should_sample {
                let packed = adaptive.packed_cost.load(Ordering::Relaxed);
                let (base_cost, per_kb_cost) = AdaptiveBifSlot::unpack_cost(packed);
                let shallow_w = if per_kb_cost == 0 {
                    0
                } else {
                    shallow_args_byte_weight(&env.ctx.heap, args)
                };
                let ret = Self::call(slot, env, args);
                let adaptive_reds = if per_kb_cost == 0 {
                    u32::from(base_cost)
                } else {
                    compute_adaptive_reds(
                        base_cost,
                        per_kb_cost,
                        shallow_w.max(env.ctx.input_bytes_hint),
                    )
                };
                return (
                    ret,
                    adaptive_reds.saturating_add(env.ctx.extra_reds),
                    false,
                    None,
                );
            }
            let w_bytes = shallow_args_byte_weight(&env.ctx.heap, args);
            let t0 = clock_fn();
            let ret = Self::call(slot, env, args);
            let elapsed_ns = clock_fn().saturating_sub(t0);
            let eff_w_bytes = w_bytes.max(env.ctx.input_bytes_hint);
            let (new_base, new_kb, counted_overrun, warn) = adaptive.record_sample_with_metered(
                slot,
                eff_w_bytes,
                elapsed_ns,
                env.ctx.extra_reds,
            );
            let adaptive_reds = compute_adaptive_reds(new_base, new_kb, eff_w_bytes);
            return (
                ret,
                adaptive_reds.saturating_add(env.ctx.extra_reds),
                counted_overrun,
                warn,
            );
        }

        Self::call_adaptive_dynamic_slow(slot, env, args, tick, clock_fn)
    }

    #[cold]
    #[inline(never)]
    fn call_adaptive_dynamic_slow<'ctx, 'call, 'vm>(
        slot: usize,
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
        tick: u32,
        clock_fn: fn() -> u64,
    ) -> (BifRet<'call>, u32, bool, Option<FairnessWarningNotice>) {
        let w_bytes = shallow_args_byte_weight(&env.ctx.heap, args);
        let should_sample = Self::with_adaptive_slot(slot, |adaptive| {
            let stage = adaptive.warmup_stage.load(Ordering::Relaxed);
            if stage >= WARMUP_STAGE_WARMED {
                (tick & 4095) == 0
            } else {
                (tick & WARMUP_MASKS[stage as usize]) == 0
            }
        })
        .unwrap_or(false);

        if !should_sample {
            let ret = Self::call(slot, env, args);
            let eff_w_bytes = w_bytes.max(env.ctx.input_bytes_hint);
            let adaptive_reds = Self::with_adaptive_slot(slot, |adaptive| {
                let (base_cost, per_kb_cost) =
                    AdaptiveBifSlot::unpack_cost(adaptive.packed_cost.load(Ordering::Relaxed));
                compute_adaptive_reds(base_cost, per_kb_cost, eff_w_bytes)
            })
            .unwrap_or(1);
            return (
                ret,
                adaptive_reds.saturating_add(env.ctx.extra_reds),
                false,
                None,
            );
        }

        let t0 = clock_fn();
        let ret = Self::call(slot, env, args);
        let elapsed_ns = clock_fn().saturating_sub(t0);
        let eff_w_bytes = w_bytes.max(env.ctx.input_bytes_hint);
        let extra_reds = env.ctx.extra_reds;
        let (adaptive_reds, counted_overrun, warn) = Self::with_adaptive_slot(slot, |adaptive| {
            let (new_base, new_kb, counted, w) =
                adaptive.record_sample_with_metered(slot, eff_w_bytes, elapsed_ns, extra_reds);
            (
                compute_adaptive_reds(new_base, new_kb, eff_w_bytes),
                counted,
                w,
            )
        })
        .unwrap_or((1, false, None));
        (
            ret,
            adaptive_reds.saturating_add(env.ctx.extra_reds),
            counted_overrun,
            warn,
        )
    }

    /// Calls the BIF in `slot`.
    ///
    /// Linked `#[bif]` registrations and the external provider run behind a panic
    /// boundary: a panic raises `error:rust_panic` in the caller and the VM
    /// survives. Explicit per-call reductions live directly on `env.ctx.extra_reds`.
    #[inline(always)]
    pub fn call<'ctx, 'call, 'vm>(
        slot: usize,
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        clear_bif_call_meta();
        if HAS_DEV_BIF_OVERRIDES.load(core::sync::atomic::Ordering::Acquire) {
            if (DEV_DYNAMIC_BIF_BASE..EXT_PROVIDER_BASE).contains(&slot) {
                let entry_opt = {
                    let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
                    table
                        .dynamic_entries
                        .get(slot - DEV_DYNAMIC_BIF_BASE)
                        .copied()
                };
                let Some(dev_entry) = entry_opt else {
                    return BifRet::err(BifErr::BadArg);
                };
                return call_isolated(env, |env| (dev_entry.func)(env, args));
            }
            let override_opt = {
                let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
                table.slot_overrides.get(&slot).copied()
            };
            if let Some(dev_entry) = override_opt {
                return call_isolated(env, |env| (dev_entry.func)(env, args));
            }
        }
        if slot >= EXT_PROVIDER_BASE {
            let Some(ext) = EXTERNAL_BIF_PROVIDER.get() else {
                return BifRet::err(BifErr::BadArg);
            };
            let ext_slot = (slot - EXT_PROVIDER_BASE) as u32;
            return call_isolated(env, |env| (ext.call)(ext_slot, env, args));
        }
        if let Some(entry) = CORE_BIF_TABLE.get(slot) {
            return (entry.func)(env, args);
        }
        let contrib_idx = slot - CORE_BIF_TABLE.len();
        if let Some(contrib_entry) = CONTRIB_CORE_BIFS.get(contrib_idx) {
            return (contrib_entry.func)(env, args);
        }
        let inv_idx = contrib_idx - CONTRIB_CORE_BIFS.len();
        let Some(inv_entry) = INVENTORY_CORE_BIFS.get(inv_idx) else {
            return BifRet::err(BifErr::BadArg);
        };
        call_isolated(env, |env| (inv_entry.func)(env, args))
    }
}

thread_local! {
    /// Cold `error_info` cause for the BIF call in flight (`None` on 99.9999% of calls).
    static BIF_ERROR_CAUSE: core::cell::Cell<Option<&'static str>> =
        const { core::cell::Cell::new(None) };
}

/// Clears any stale thread-local `error_info` cause or pending cold outcome (`0` writes when clean).
#[inline(always)]
pub fn clear_bif_call_meta() {
    BIF_ERROR_CAUSE.with(|c| {
        if c.get().is_some() {
            c.set(None);
        }
    });
    crate::yielding::clear_pending_cold_outcome();
}

/// Sets the `cause` the BIF call in flight reports in its `error_info` when it
/// fails, as an ERTS BIF sets `fvalue` with `EXF_HAS_EXT_INFO` (for example
/// `EXI_ID` in `erl_db.c`).
#[inline]
pub fn set_error_cause(cause: &'static str) {
    BIF_ERROR_CAUSE.with(|c| c.set(Some(cause)));
}

/// Returns, and clears, the cause the failing BIF call just set.
#[inline]
pub fn take_error_cause() -> Option<&'static str> {
    BIF_ERROR_CAUSE.with(|c| {
        let cause = c.get();
        if cause.is_some() {
            c.set(None);
        }
        cause
    })
}

/// Runs `body` so a panic in it raises `error:rust_panic` in the calling BEAM
/// process instead of unwinding the scheduler thread. Nothing runs on the
/// return path beyond the landing pad the unwind needs.
#[inline(always)]
fn call_isolated<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    body: impl FnOnce(&mut CoreBifEnv<'ctx, 'call, 'vm>) -> BifRet<'call>,
) -> BifRet<'call> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&mut *env))) {
        Ok(ret) => ret,
        Err(payload) => {
            clear_bif_call_meta();
            // A payload whose own drop panics must not unwind from here.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)));
            bif_panicked(env.atoms)
        }
    }
}

#[cold]
#[inline(never)]
fn bif_panicked<'call>(atoms: &AtomTable) -> BifRet<'call> {
    crate::yielding::raise_cold_raw(
        crate::yielding::ExcClass::Error,
        RawWord::atom(atoms.intern("rust_panic")),
    )
}

// ============================================================================
// `erlang:*` Implementations
// ============================================================================

fn cbif_erlang_hd<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_hd(env.ctx, args[0])
}

fn cbif_erlang_tl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_tl(env.ctx, args[0])
}

fn cbif_erlang_element<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_element(env.ctx, args[0], args[1])
}

fn cbif_erlang_setelement<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(idx_1based) = args[0].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if idx_1based < 1 {
        return BifRet::err(BifErr::BadArg);
    }
    let pos0 = (idx_1based as usize) - 1;
    let tup = args[1].raw();
    let new_val = args[2].raw();
    let elems_opt = {
        let Some(tail) = env.ctx.heap.object_tail(tup, TAG_TUPLE) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(&hdr) = tail.first() else {
            return BifRet::err(BifErr::BadArg);
        };
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return BifRet::err(BifErr::BadArg);
        }
        let arity = RawWord::header_payload(hdr.0);
        if pos0 >= arity {
            return BifRet::err(BifErr::BadArg);
        }
        tail.get(1..1 + arity).map(|s| s.to_vec())
    };
    let Some(mut elems) = elems_opt else {
        return BifRet::err(BifErr::BadArg);
    };
    elems[pos0] = new_val;
    let out = env.ctx.heap.alloc_tuple(&elems);
    BifRet::ok(BifVal::from_raw_unchecked_call(out))
}

fn cbif_erlang_tuple_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = args[0].raw();
    if w.0 == EMPTY_TUPLE_RAW {
        return BifRet::ok(BifVal::small(0));
    }
    let Some(tail) = env.ctx.heap.object_tail(w, TAG_TUPLE) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(&hdr) = tail.first() else {
        return BifRet::err(BifErr::BadArg);
    };
    if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return BifRet::err(BifErr::BadArg);
    }
    BifRet::ok(BifVal::small(RawWord::header_payload(hdr.0) as i64))
}

fn cbif_erlang_map_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let m = args[0].raw();
    if !is_map_in_heap(&env.ctx.heap, m) {
        env.bad_culprit = m;
        return BifRet::err(BifErr::BadMap);
    }
    let read = env.turn_read();
    let n = dreamvm_core_heap::term_cmp::map_size(&read, m).unwrap_or(0);
    BifRet::ok(BifVal::small(n as i64))
}

fn cbif_erlang_byte_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::from_heap_result(binary_byte_size_raw(&env.ctx.heap, args[0].raw()))
}

fn cbif_erlang_bit_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = args[0].raw();
    let Some(tail) = env.ctx.heap.object_tail(w, TAG_BOXED) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(&hdr) = tail.first() else {
        return BifRet::err(BifErr::BadArg);
    };
    let bits = match hdr.0 & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => (RawWord::header_payload(hdr.0) as i64) * 8,
        HDR_SUB_BIN => {
            let Some(&bytes_w) = tail.get(3) else {
                return BifRet::err(BifErr::BadArg);
            };
            let (rem_bits, _) = RawWord::sub_bin_rem_bits(hdr.0);
            (bytes_w.0 as i64) * 8 + (rem_bits as i64)
        }
        _ => return BifRet::err(BifErr::BadArg),
    };
    BifRet::ok(BifVal::small(bits))
}

fn cbif_erlang_length<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let mut cur = args[0].raw();
    let mut n: i64 = 0;
    while cur.tag() == TAG_CONS {
        let Some(pair) = env
            .ctx
            .heap
            .object_tail(cur, TAG_CONS)
            .and_then(|s| s.get(..2))
        else {
            return BifRet::err(BifErr::BadArg);
        };
        n += 1;
        cur = pair[1];
    }
    if cur.is_nil() {
        BifRet::ok(BifVal::small(n))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn cbif_erlang_self<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::ok(BifVal::from_raw_unchecked_call(env.self_pid))
}

fn cbif_erlang_make_ref<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let r = env
        .ctx
        .heap
        .alloc_local_ref(dreamvm_core_word::alloc_ref_id());
    BifRet::ok(BifVal::from_raw_unchecked_call(r))
}

fn cbif_erlang_phash_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(range) = args[1].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(1..=(1_i64 << 32)).contains(&range) {
        return BifRet::err(BifErr::BadArg);
    }
    let read = env.turn_read();
    match dreamvm_core_heap::portable_hash::phash_range_turn_read(
        &read,
        env.atoms,
        args[0].raw(),
        range as u64,
    ) {
        Ok(Some(h)) => BifRet::ok(BifVal::small(h as i64)),
        _ => BifRet::err(BifErr::BadArg),
    }
}

fn cbif_erlang_phash2_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_phash2(env, args[0].raw(), 1_i64 << 27)
}

fn cbif_erlang_phash2_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(range) = args[1].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(1..=(1_i64 << 32)).contains(&range) {
        return BifRet::err(BifErr::BadArg);
    }
    eval_phash2(env, args[0].raw(), range)
}

fn eval_phash2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    term: RawWord,
    range: i64,
) -> BifRet<'call> {
    let read = env.turn_read();
    match dreamvm_core_heap::portable_hash::make_hash2_turn_read(&read, env.atoms, term) {
        Ok((outcome, fast_bin_bytes)) => {
            let h = (outcome.hash as u64) % (range as u64);
            let bin_bytes = if fast_bin_bytes > 0 {
                fast_bin_bytes
            } else if outcome.nodes <= 1 && term.tag() == TAG_BOXED {
                read_binary(&read, read.brand(term)).map_or(0, |v| v.as_slice().len() as u32)
            } else {
                0
            };
            let traversed_bytes = u64::from(outcome.nodes)
                .saturating_mul(16)
                .saturating_add(u64::from(bin_bytes));
            env.ctx.note_input_bytes(traversed_bytes);
            let extra = (outcome.nodes >> 6).saturating_add(bin_bytes >> 10);
            if extra > 0 {
                env.ctx.charge_work(extra);
            }
            BifRet::ok(BifVal::small(h as i64))
        }
        Err(_) => BifRet::err(BifErr::BadArg),
    }
}

fn cbif_erlang_iolist_to_binary<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let root = args[0].raw();
    if let Some(hooks) = CORE_YIELDING_HOOKS.get() {
        // OTP returns a bitstring of whole bytes itself, at any bit offset.
        if (hooks.is_whole_byte_bitstring)(&env.ctx.heap, root) {
            return BifRet::ok(args[0]);
        }
        if !root.is_nil() && root.tag() != TAG_CONS {
            return BifRet::err(BifErr::BadArg);
        }
        return (hooks.list_to_binary)(env.ctx, root);
    }
    if root.is_nil() {
        return BifRet::ok(BifVal::from_raw_unchecked_call(alloc_binary_raw(
            &mut env.ctx.heap,
            &[],
        )));
    }
    let read = env.turn_read();
    if read_binary(&read, read.brand(root)).is_some() {
        return BifRet::ok(args[0]);
    }
    if root.tag() != TAG_CONS {
        return BifRet::err(BifErr::BadArg);
    }
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(cur) = stack.pop() {
        if cur.is_nil() {
            continue;
        }
        if let Some(b) = cur.as_small().and_then(|v| u8::try_from(v).ok()) {
            out.push(b);
            continue;
        }
        if let Some(bv) = read_binary(&read, read.brand(cur)) {
            out.extend_from_slice(bv.as_slice());
            continue;
        }
        if cur.tag() == TAG_CONS
            && let Some((h, t)) = read.as_cons(read.brand(cur))
        {
            let hr = h.raw();
            let tr = t.raw();
            if !tr.is_nil() {
                stack.push(tr);
            }
            if let Some(b) = hr.as_small().and_then(|v| u8::try_from(v).ok()) {
                out.push(b);
            } else {
                stack.push(hr);
            }
            continue;
        }
        return BifRet::err(BifErr::BadArg);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(alloc_binary_raw(
        &mut env.ctx.heap,
        &out,
    )))
}

// ============================================================================
// `lists:*` Implementations
// ============================================================================

fn cbif_erlang_plusplus<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let lhs = args[0].raw();
    let rhs = args[1].raw();
    if lhs.is_nil() {
        return BifRet::ok(BifVal::from_raw_unchecked_call(rhs));
    }
    if rhs.is_nil() {
        let mut cur = lhs;
        while cur.tag() == TAG_CONS {
            let Some(pair) = env
                .ctx
                .heap
                .object_tail(cur, TAG_CONS)
                .and_then(|s| s.get(..2))
            else {
                return BifRet::err(BifErr::BadArg);
            };
            cur = pair[1];
        }
        return if cur.is_nil() {
            BifRet::ok(BifVal::from_raw_unchecked_call(lhs))
        } else {
            BifRet::err(BifErr::BadArg)
        };
    }
    let mut inline_heads = [RawWord::nil(); 64];
    let mut inline_len = 0usize;
    let mut spill_heads: Option<Vec<RawWord>> = None;
    let mut cur = lhs;
    while cur.tag() == TAG_CONS {
        let Some(pair) = env
            .ctx
            .heap
            .object_tail(cur, TAG_CONS)
            .and_then(|s| s.get(..2))
        else {
            return BifRet::err(BifErr::BadArg);
        };
        if let Some(ref mut v) = spill_heads {
            v.push(pair[0]);
        } else if inline_len < inline_heads.len() {
            inline_heads[inline_len] = pair[0];
            inline_len += 1;
        } else {
            let mut v = Vec::with_capacity(128);
            v.extend_from_slice(&inline_heads);
            v.push(pair[0]);
            spill_heads = Some(v);
        }
        cur = pair[1];
    }
    if !cur.is_nil() {
        return BifRet::err(BifErr::BadArg);
    }
    let mut acc = rhs;
    if let Some(v) = spill_heads {
        for h in v.into_iter().rev() {
            acc = env.ctx.heap.alloc_cons(h, acc);
        }
    } else {
        for &h in inline_heads[..inline_len].iter().rev() {
            acc = env.ctx.heap.alloc_cons(h, acc);
        }
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(acc))
}

fn cbif_lists_reverse_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    reverse_with_tail(env, args[0].raw(), args[1].raw())
}

fn reverse_with_tail<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    list: RawWord,
    tail: RawWord,
) -> BifRet<'call> {
    if let Some(hooks) = CORE_YIELDING_HOOKS.get() {
        return (hooks.lists_reverse)(env.ctx, list, tail);
    }
    let mut cur = list;
    let mut acc = tail;
    while cur.tag() == TAG_CONS {
        let Some(&[h, t]) = env
            .ctx
            .heap
            .object_tail(cur, TAG_CONS)
            .and_then(|s| s.get(..2))
        else {
            return BifRet::err(BifErr::BadArg);
        };
        acc = env.ctx.heap.alloc_cons(h, acc);
        cur = t;
    }
    if cur.is_nil() {
        BifRet::ok(BifVal::from_raw_unchecked_call(acc))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn cbif_lists_member<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let needle = args[0].raw();
    let mut cur = args[1].raw();
    let read = env.turn_read();
    while cur.tag() == TAG_CONS {
        let Some((h, t)) = read.as_cons(read.brand(cur)) else {
            return BifRet::err(BifErr::BadArg);
        };
        // OTP `lists:member/2` matches with exact equality (`=:=`)!
        if term_eq_exact_with_atoms(&read, Some(env.atoms), needle, h.raw()) {
            return BifRet::ok(BifVal::atom(ATOM_TRUE));
        }
        cur = t.raw();
    }
    if cur.is_nil() {
        BifRet::ok(BifVal::atom(ATOM_FALSE))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

/// `lists:keyfind/3` and friends take the position only as an OTP small integer of
/// at least one; a bignum is `badarg` like zero and negative numbers
/// (`erl_bif_lists.c`, `keyfind`).
fn parse_key_pos(w: RawWord) -> Option<usize> {
    w.as_small().filter(|&pos| pos >= 1).map(|pos| pos as usize)
}

/// Shared by `lists:keyfind/3`, `keymember/3` and `keysearch/3`. Walks `list_w` for the first tuple whose element `pos_w` matches `key`, as OTP's
/// `keyfind`. A small-integer key takes OTP's fast path, which compares each float
/// element with the key cast to `f64`: it finds `{9007199254740992.0, _}` for the key
/// `9007199254740993` although `==` between those numbers is false. Any other key
/// compares with `==`, without that cast.
pub fn lists_key_search(
    env: &CoreBifEnv<'_, '_, '_>,
    key: RawWord,
    pos_w: RawWord,
    list_w: RawWord,
) -> Result<Option<RawWord>, BifErr> {
    let Some(pos_1based) = parse_key_pos(pos_w) else {
        return Err(BifErr::BadArg);
    };
    let lossy_key = key.as_small().map(|small| small as f64);
    let read = env.turn_read();
    let mut cur = list_w;
    while cur.tag() == TAG_CONS {
        let Some((h, t)) = read.as_cons(read.brand(cur)) else {
            return Err(BifErr::BadArg);
        };
        let item = h.raw();
        if item.tag() == TAG_TUPLE
            && let Some(elem) = read.tuple_element_1based(h, pos_1based)
        {
            let found = match lossy_key {
                Some(float_key) => {
                    elem.raw() == key || read.as_float(elem).is_some_and(|f| f == float_key)
                }
                None => term_eq_arith(&read, elem.raw(), key),
            };
            if found {
                return Ok(Some(item));
            }
        }
        cur = t.raw();
    }
    if !cur.is_nil() {
        return Err(BifErr::BadArg);
    }
    Ok(None)
}

fn cbif_lists_keyfind<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    match lists_key_search(env, args[0].raw(), args[1].raw(), args[2].raw()) {
        Ok(Some(found)) => BifRet::ok(BifVal::from_raw_unchecked_call(found)),
        Ok(None) => BifRet::ok(BifVal::atom(ATOM_FALSE)),
        Err(err) => BifRet::err(err),
    }
}

// ============================================================================
// `maps:*` Implementations
// ============================================================================

fn is_map_in_heap(heap: &dreamvm_core_heap::HeapMut<'_>, w: RawWord) -> bool {
    let Some(tail) = heap.object_tail(w, TAG_BOXED) else {
        return false;
    };
    tail.first()
        .is_some_and(|h| matches!(h.0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE))
}

fn cbif_erlang_is_map_key<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw();
    let map = args[1].raw();
    let lookup = {
        let read = env.turn_read();
        map_get_general_with_atoms(&read, Some(env.atoms), map, key, None)
    };
    match lookup {
        Ok(Some(_)) => BifRet::ok(BifVal::atom(ATOM_TRUE)),
        Ok(None) => BifRet::ok(BifVal::atom(ATOM_FALSE)),
        Err(_) => {
            env.bad_culprit = map;
            BifRet::err(BifErr::BadMap)
        }
    }
}

fn cbif_maps_get_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw();
    let map = args[1].raw();
    let lookup = {
        let read = env.turn_read();
        map_get_general_with_atoms(&read, Some(env.atoms), map, key, None)
    };
    match lookup {
        Ok(Some(val)) => BifRet::ok(BifVal::from_raw_unchecked_call(val)),
        Ok(None) => {
            env.bad_culprit = key;
            BifRet::err(BifErr::BadKey)
        }
        Err(_) => {
            env.bad_culprit = map;
            BifRet::err(BifErr::BadMap)
        }
    }
}

fn cbif_maps_get_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw();
    let map = args[1].raw();
    let default_val = args[2];
    let lookup = {
        let read = env.turn_read();
        map_get_general_with_atoms(&read, Some(env.atoms), map, key, None)
    };
    match lookup {
        Ok(Some(val)) => BifRet::ok(BifVal::from_raw_unchecked_call(val)),
        Ok(None) => BifRet::ok(default_val),
        Err(_) => {
            env.bad_culprit = map;
            BifRet::err(BifErr::BadMap)
        }
    }
}

fn cbif_maps_find<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw();
    let map = args[1].raw();
    let lookup = {
        let read = env.turn_read();
        map_get_general_with_atoms(&read, Some(env.atoms), map, key, None)
    };
    match lookup {
        Ok(Some(val)) => {
            let tup = env.ctx.heap.alloc_tuple2(RawWord::atom(ATOM_OK), val);
            BifRet::ok(BifVal::from_raw_unchecked_call(tup))
        }
        Ok(None) => BifRet::ok(BifVal::atom(ATOM_ERROR)),
        Err(_) => {
            env.bad_culprit = map;
            BifRet::err(BifErr::BadMap)
        }
    }
}

fn cbif_maps_put<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw();
    let val = args[1].raw();
    let map = args[2].raw();
    if !is_map_in_heap(&env.ctx.heap, map) {
        env.bad_culprit = map;
        return BifRet::err(BifErr::BadMap);
    }
    // A trie places any key by its hash, so it needs no ordering pass.
    let is_hamt = env
        .ctx
        .heap
        .object_tail(map, TAG_BOXED)
        .and_then(|t| t.first())
        .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_HAMT_NODE);
    if is_hamt {
        return BifRet::from_heap_result(map_put_raw_with_atoms(
            &mut env.ctx.heap,
            Some(env.atoms),
            map,
            key,
            val,
        ));
    }
    if !key.is_direct_ptr() {
        let all_imm = {
            let read = env.turn_read();
            collect_map_pairs(&read, map)
                .iter()
                .all(|(k, _)| !k.is_direct_ptr())
        };
        if all_imm {
            return BifRet::from_heap_result(map_put_raw_with_atoms(
                &mut env.ctx.heap,
                Some(env.atoms),
                map,
                key,
                val,
            ));
        }
    }
    let (pairs, replaced) = {
        let read = env.turn_read();
        let mut pairs = collect_map_pairs(&read, map);
        if let Some(pos) = pairs
            .iter()
            .position(|(k, _)| term_eq_exact_with_atoms(&read, Some(env.atoms), *k, key))
        {
            if pairs[pos].1 == val {
                // OTP returns the map itself when the key already holds this value.
                return BifRet::ok(args[2]);
            }
            pairs[pos].1 = val;
            (pairs, true)
        } else {
            pairs.push((key, val));
            if pairs.iter().all(|(k, _)| k.is_atom()) {
                pairs.sort_unstable_by_key(|(k, _)| k.0);
            } else {
                pairs.sort_by(|(ka, _), (kb, _)| map_key_cmp(&read, Some(env.atoms), *ka, *kb));
            }
            (pairs, false)
        }
    };
    if replaced {
        // The key set is unchanged, so the new version shares the keys tuple.
        let vals: Vec<RawWord> = pairs.iter().map(|(_, v)| *v).collect();
        return BifRet::from_heap_result(alloc_flatmap_sharing_keys(&mut env.ctx.heap, map, &vals));
    }
    build_map_from_sorted_pairs(env, &pairs)
}

fn cbif_maps_remove<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw();
    let map = args[1].raw();
    if !is_map_in_heap(&env.ctx.heap, map) {
        env.bad_culprit = map;
        return BifRet::err(BifErr::BadMap);
    }
    // A trie that stays above 32 keys loses one leaf by path copying; one that would
    // shrink to a flatmap is rebuilt from its sorted pairs, as `hashmap_delete` does.
    let trie_size = env
        .ctx
        .heap
        .object_tail(map, TAG_BOXED)
        .filter(|t| {
            t.first()
                .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_HAMT_NODE)
        })
        .and_then(|t| t.get(1))
        .and_then(|w| w.as_small());
    if trie_size.is_some_and(|size| size > 33) {
        return match hamt_remove_raw_with_atoms(&mut env.ctx.heap, Some(env.atoms), map, key) {
            Ok(Some(new_map)) => BifRet::ok(BifVal::from_raw_unchecked_call(new_map)),
            Ok(None) => BifRet::ok(args[1]),
            Err(e) => BifRet::from_heap_result(Err(e)),
        };
    }
    let removed = {
        let read = env.turn_read();
        let mut pairs = collect_map_pairs(&read, map);
        let orig_len = pairs.len();
        pairs.retain(|(k, _)| !term_eq_exact_with_atoms(&read, Some(env.atoms), *k, key));
        if pairs.len() == orig_len {
            None
        } else {
            if pairs.iter().all(|(k, _)| k.is_atom()) {
                pairs.sort_unstable_by_key(|(k, _)| k.0);
            } else {
                pairs.sort_by(|(ka, _), (kb, _)| map_key_cmp(&read, Some(env.atoms), *ka, *kb));
            }
            Some(pairs)
        }
    };
    match removed {
        None => BifRet::ok(args[1]),
        Some(pairs) => build_map_from_sorted_pairs(env, &pairs),
    }
}

fn cbif_maps_merge<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let m1 = args[0].raw();
    let m2 = args[1].raw();
    if !is_map_in_heap(&env.ctx.heap, m1) {
        env.bad_culprit = m1;
        return BifRet::err(BifErr::BadMap);
    }
    if !is_map_in_heap(&env.ctx.heap, m2) {
        env.bad_culprit = m2;
        return BifRet::err(BifErr::BadMap);
    }
    // OTP returns an argument when the result equals it (`maps_merge_2`, `flatmap_merge`).
    let (n1, n2, both_flat) = {
        let read = env.turn_read();
        let flat = |m: RawWord| {
            read.space_slice(m.0)
                .get(m.ptr_index())
                .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_FLATMAP)
        };
        (
            dreamvm_core_heap::term_cmp::map_size(&read, m1).unwrap_or(0),
            dreamvm_core_heap::term_cmp::map_size(&read, m2).unwrap_or(0),
            flat(m1) && flat(m2),
        )
    };
    if m1 == m2 || n2 == 0 {
        return BifRet::ok(args[0]);
    }
    if n1 == 0 {
        return BifRet::ok(args[1]);
    }
    if let Some(hooks) = CORE_YIELDING_HOOKS.get()
        && (hooks.maps_merge_builds_in_slices)(&env.ctx.heap, m1, m2)
    {
        return (hooks.maps_merge_start)(env.ctx, env.atoms, m1, m2);
    }
    let merged = {
        let read = env.turn_read();
        let mut p1 = collect_map_pairs(&read, m1);
        let p2 = collect_map_pairs(&read, m2);
        for (k2, v2) in p2 {
            if let Some(pos) = p1
                .iter()
                .position(|(k1, _)| term_eq_exact_with_atoms(&read, Some(env.atoms), *k1, k2))
            {
                p1[pos].1 = v2;
            } else {
                p1.push((k2, v2));
            }
        }
        // Without an added key, a left flatmap's pairs stay in its own key order.
        if !both_flat || p1.len() > n1 {
            if p1.iter().all(|(k, _)| k.is_atom()) {
                p1.sort_unstable_by_key(|(k, _)| k.0);
            } else {
                p1.sort_by(|(ka, _), (kb, _)| map_key_cmp(&read, Some(env.atoms), *ka, *kb));
            }
        }
        p1
    };
    if both_flat && merged.len() == n2 {
        return BifRet::ok(args[1]);
    }
    if both_flat && merged.len() == n1 {
        // Every right key is in the left map, so the result keeps the left keys tuple.
        let vals: Vec<RawWord> = merged.iter().map(|(_, v)| *v).collect();
        return BifRet::from_heap_result(alloc_flatmap_sharing_keys(&mut env.ctx.heap, m1, &vals));
    }
    build_map_from_sorted_pairs(env, &merged)
}

fn build_map_from_sorted_pairs<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    pairs: &[(RawWord, RawWord)],
) -> BifRet<'call> {
    if pairs.len() <= 32 {
        let keys: Vec<RawWord> = pairs.iter().map(|(k, _)| *k).collect();
        let vals: Vec<RawWord> = pairs.iter().map(|(_, v)| *v).collect();
        let flags = compute_flatmap_flags(&keys);
        let kt_word = alloc_flatmap_keys(&mut env.ctx.heap, &keys);
        BifRet::from_heap_result(alloc_flatmap_with_descriptor_raw(
            &mut env.ctx.heap,
            flags,
            kt_word,
            &vals,
        ))
    } else {
        let map = alloc_hamt_from_pairs_with_atoms(&mut env.ctx.heap, Some(env.atoms), pairs);
        BifRet::ok(BifVal::from_raw_unchecked_call(map))
    }
}

// ============================================================================
// `binary:*` Implementations
// ============================================================================

fn cbif_binary_part_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let bin = args[0].raw();
    let tup = args[1].raw();
    let pos_len = {
        let read = env.turn_read();
        let bw = read.brand(tup);
        if read
            .space_slice(tup.0)
            .get(tup.ptr_index())
            .is_some_and(|h| {
                tup.tag() == TAG_TUPLE
                    && (h.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
                    && RawWord::header_payload(h.0) == 2
            })
        {
            let p = read.tuple_element_1based(bw, 1).and_then(|w| w.as_small());
            let l = read.tuple_element_1based(bw, 2).and_then(|w| w.as_small());
            p.zip(l)
        } else {
            None
        }
    };
    let Some((pos, len)) = pos_len else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(binary_part_signed_raw(&mut env.ctx.heap, bin, pos, len))
}

fn cbif_binary_part_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(pos), Some(len)) = (args[1].as_small(), args[2].as_small()) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(binary_part_signed_raw(
        &mut env.ctx.heap,
        args[0].raw(),
        pos,
        len,
    ))
}

fn cbif_binary_copy_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    billed_binary_copy(env, args[0].raw(), 1)
}

/// `binary:copy`: completes inline and charges `out_bytes >> 10` reductions.
fn billed_binary_copy<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    subject: RawWord,
    count: u64,
) -> BifRet<'call> {
    match binary_copy_impl(env, subject, count) {
        Ok((result, out_bytes)) => {
            let extra = u32::try_from(out_bytes >> 10).unwrap_or(u32::MAX);
            if extra > 0 {
                env.ctx.charge_work(extra);
            }
            BifRet::ok(result)
        }
        Err(err) => BifRet::err(err),
    }
}

fn cbif_binary_copy_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    // `term_to_Uint`: any count that is not a word-sized unsigned integer is `badarg`.
    let count = dreamvm_core_heap::bigint::to_i128_in_heap(&env.ctx.heap, args[1].raw())
        .and_then(|n| u64::try_from(n).ok());
    let Some(count) = count else {
        return BifRet::err(BifErr::BadArg);
    };
    billed_binary_copy(env, args[0].raw(), count)
}

/// Repeats a whole-byte binary, which may start at a bit offset in its parent.
///
/// Pinned OTP `erl_bif_binary.c::do_binary_copy` reads `N` through
/// `term_to_Uint`, so a negative or wider value raises `badarg`. A count at or
/// past `ERTS_UINT_MAX / bit_size` raises `system_limit` before allocation, as
/// does a result past the per-binary construction cap.
fn binary_copy_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    subject: RawWord,
    count: u64,
) -> Result<(BifVal<'call>, usize), BifErr> {
    use dreamvm_core_heap::binary::{ON_HEAP_BIN_LIMIT, alloc_shared_refc_bin_raw};
    use dreamvm_core_heap::origin_alloc::OriginAlloc;
    use dreamvm_core_heap::region::{TrackedBinBox, TrackedBinVec};
    use std::sync::Arc;

    enum CopyOut {
        Empty,
        Inline([u8; ON_HEAP_BIN_LIMIT], usize),
        Shared(Arc<TrackedBinBox>, usize),
    }

    let plan = {
        let read = env.turn_read();
        let bword = read.brand(subject);
        let owned_unaligned;
        let aligned_view = read_binary(&read, bword);
        let unit: &[u8] = if let Some(ref view) = aligned_view {
            view.as_slice()
        } else if let Some(v) = read_binary_bytes_any_offset(&read, bword) {
            owned_unaligned = v;
            owned_unaligned.as_slice()
        } else {
            return Err(BifErr::BadArg);
        };

        if count == 0 || unit.is_empty() {
            CopyOut::Empty
        } else {
            let unit_bits = (unit.len() as u64).saturating_mul(8);
            if count >= u64::MAX / unit_bits {
                return Err(BifErr::SystemLimit);
            }
            let total_len = match usize::try_from(count)
                .ok()
                .and_then(|c| unit.len().checked_mul(c))
            {
                Some(len) if len <= MAX_BS_CREATE_BYTES => len,
                _ => return Err(BifErr::SystemLimit),
            };
            if total_len <= ON_HEAP_BIN_LIMIT {
                let mut buf = [0u8; ON_HEAP_BIN_LIMIT];
                let ulen = unit.len();
                for i in 0..(count as usize) {
                    buf[i * ulen..(i + 1) * ulen].copy_from_slice(unit);
                }
                CopyOut::Inline(buf, total_len)
            } else {
                dreamvm_core_heap::binary::check_offheap_binary_quota(total_len)
                    .map_err(|_| BifErr::SystemLimit)?;
                let mut out: TrackedBinVec = Vec::new_in(OriginAlloc::new());
                if out.try_reserve_exact(total_len).is_err() {
                    return Err(BifErr::SystemLimit);
                }
                out.extend_from_slice(unit);
                while out.len() < total_len {
                    let take = out.len().min(total_len - out.len());
                    out.extend_from_within(..take);
                }
                CopyOut::Shared(Arc::new(TrackedBinBox::from(out)), total_len)
            }
        }
    };

    match plan {
        CopyOut::Empty => {
            let empty = alloc_binary_raw(&mut env.ctx.heap, &[]);
            Ok((BifVal::from_raw_unchecked_call(empty), 0))
        }
        CopyOut::Inline(buf, len) => {
            let w = alloc_binary_raw(&mut env.ctx.heap, &buf[..len]);
            Ok((BifVal::from_raw_unchecked_call(w), len))
        }
        CopyOut::Shared(shared, len) => {
            let w = alloc_shared_refc_bin_raw(&mut env.ctx.heap, shared);
            Ok((BifVal::from_raw_unchecked_call(w), len))
        }
    }
}

// ============================================================================
// `erlang:term_to_binary/1,2` & `erlang:binary_to_term/1,2` (`etf_wire`)
// ============================================================================

const ETF_TAG_COMPRESSED: u8 = 80;

fn cbif_erlang_term_to_binary_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    term_to_binary_with_fun_resolver(env, args[0].raw(), None, None)
}

fn cbif_erlang_term_to_binary_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    term_to_binary_with_fun_resolver(env, args[0].raw(), Some(args[1].raw()), None)
}

pub fn term_to_binary_with_fun_resolver<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    term: RawWord,
    opts_list: Option<RawWord>,
    resolve_fun: Option<ResolveLocalFunFn<'_>>,
) -> BifRet<'call> {
    let mut enc_opts = EtfEncodeOpts::default();
    let mut compress_level: Option<u32> = None;

    if let Some(mut cur) = opts_list {
        while cur.tag() == TAG_CONS {
            let Some(pair) = env
                .ctx
                .heap
                .object_tail(cur, TAG_CONS)
                .and_then(|s| s.get(..2))
            else {
                return BifRet::err(BifErr::BadArg);
            };
            let opt = pair[0];
            cur = pair[1];
            if let Some(a_id) = opt.as_atom() {
                match env.atoms.resolve(a_id).as_deref() {
                    Some("deterministic") => enc_opts.deterministic = true,
                    Some("compressed") => compress_level = Some(6),
                    Some("local") => {}
                    _ => return BifRet::err(BifErr::BadArg),
                }
            } else if let Some(tup) = env.ctx.heap.object_tail(opt, TAG_TUPLE)
                && tup.first().is_some_and(|h| {
                    (h.0 & HDR_SUBTAG_MASK) == HDR_TUPLE && RawWord::header_payload(h.0) == 2
                })
                && let Some(k_id) = tup.get(1).and_then(|w| w.as_atom())
                && let Some(val_i) = tup.get(2).and_then(|w| w.as_small())
            {
                match env.atoms.resolve(k_id).as_deref() {
                    Some("compressed") if (0..=9).contains(&val_i) => {
                        compress_level = Some(val_i as u32);
                    }
                    Some("minor_version") if (0..=2).contains(&val_i) => {}
                    _ => return BifRet::err(BifErr::BadArg),
                }
            } else {
                return BifRet::err(BifErr::BadArg);
            }
        }
        if !cur.is_nil() {
            return BifRet::err(BifErr::BadArg);
        }
    }

    let local_id = VmIdentity::new(env.atoms, "nonode@nohost", 0);
    let encoded = match encode_etf_v131_with_funs(
        &env.ctx.heap,
        term,
        env.atoms,
        &env.ets.nodes,
        &local_id,
        enc_opts,
        resolve_fun,
    ) {
        Ok(bytes) => bytes,
        Err(EtfEncodeErr::SystemLimit) => return BifRet::err(BifErr::SystemLimit),
        Err(_) => return BifRet::err(BifErr::BadArg),
    };

    let final_bytes = match compress_level {
        Some(lvl) if lvl > 0 && encoded.len() > 1 => {
            let body = &encoded[1..];
            let Ok(uncomp_len32) = u32::try_from(body.len()) else {
                return BifRet::err(BifErr::SystemLimit);
            };
            if let Some(codec) = ETF_ZLIB_CODEC.get()
                && let Some(zbytes) = (codec.compress)(body, lvl.min(9) as u8)
                && 5 + zbytes.len() < body.len()
            {
                let mut out = Vec::with_capacity(6 + zbytes.len());
                out.push(ETF_VERSION_MAGIC);
                out.push(ETF_TAG_COMPRESSED);
                out.extend_from_slice(&uncomp_len32.to_be_bytes());
                out.extend_from_slice(&zbytes);
                out
            } else {
                encoded
            }
        }
        _ => encoded,
    };

    let Ok(bin) = dreamvm_core_heap::binary::try_alloc_binary_raw(&mut env.ctx.heap, &final_bytes)
    else {
        return BifRet::err(BifErr::SystemLimit);
    };
    BifRet::ok(BifVal::from_raw_unchecked_call(bin))
}

fn cbif_erlang_binary_to_term_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    binary_to_term_impl(env, args[0].raw(), None)
}

fn cbif_erlang_binary_to_term_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    binary_to_term_impl(env, args[0].raw(), Some(args[1].raw()))
}

fn binary_to_term_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    bin_word: RawWord,
    opts_list: Option<RawWord>,
) -> BifRet<'call> {
    let mut dec_opts = EtfDecodeOpts::default();
    if env.sandbox_surface.forces_safe_binary_to_term() {
        dec_opts.safe = true;
    }
    if let Some(mut cur) = opts_list {
        while cur.tag() == TAG_CONS {
            let Some(pair) = env
                .ctx
                .heap
                .object_tail(cur, TAG_CONS)
                .and_then(|s| s.get(..2))
            else {
                return BifRet::err(BifErr::BadArg);
            };
            let opt = pair[0];
            cur = pair[1];
            let Some(a_id) = opt.as_atom() else {
                return BifRet::err(BifErr::BadArg);
            };
            match env.atoms.resolve(a_id).as_deref() {
                Some("safe") => dec_opts.safe = true,
                Some("used") => dec_opts.used = true,
                _ => return BifRet::err(BifErr::BadArg),
            }
        }
        if !cur.is_nil() {
            return BifRet::err(BifErr::BadArg);
        }
    }

    let raw_bytes: Option<Vec<u8>> = {
        let read = env.turn_read();
        read_binary_bytes_any_offset(&read, read.brand(bin_word))
    };
    let Some(bytes) = raw_bytes else {
        return BifRet::err(BifErr::BadArg);
    };

    let local_id = VmIdentity::new(env.atoms, "nonode@nohost", 0);
    if bytes.len() >= 6 && bytes[0] == ETF_VERSION_MAGIC && bytes[1] == ETF_TAG_COMPRESSED {
        let uncomp_len = u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]) as usize;
        if uncomp_len > dec_opts.max_bytes {
            return BifRet::err(BifErr::BadArg);
        }
        let Some(codec) = ETF_ZLIB_CODEC.get() else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some((inflated, total_in)) = (codec.decompress)(&bytes[6..], uncomp_len) else {
            return BifRet::err(BifErr::BadArg);
        };
        if inflated.len() != 1 + uncomp_len || inflated.first() != Some(&ETF_VERSION_MAGIC) {
            return BifRet::err(BifErr::BadArg);
        }
        let inner_used = 6 + total_in;
        let mut inner_opts = dec_opts;
        inner_opts.used = false;
        return match decode_etf_v131_to_heap(
            &inflated,
            &mut env.ctx.heap,
            env.atoms,
            &env.ets.nodes,
            &local_id,
            Some(env.resources),
            inner_opts,
        ) {
            Ok(decoded) if decoded.bytes_consumed == inflated.len() => {
                if dec_opts.used {
                    let used_w = from_u64(&mut env.ctx.heap, inner_used as u64);
                    let tup = env.ctx.heap.alloc_tuple2(decoded.root, used_w);
                    BifRet::ok(BifVal::from_raw_unchecked_call(tup))
                } else {
                    BifRet::ok(BifVal::from_raw_unchecked_call(decoded.root))
                }
            }
            Err(EtfDecodeErr::SystemLimit) => BifRet::err(BifErr::SystemLimit),
            _ => BifRet::err(BifErr::BadArg),
        };
    }

    match decode_etf_v131_to_heap(
        &bytes,
        &mut env.ctx.heap,
        env.atoms,
        &env.ets.nodes,
        &local_id,
        Some(env.resources),
        dec_opts,
    ) {
        Ok(decoded) => {
            if dec_opts.used {
                let used_w = from_u64(&mut env.ctx.heap, decoded.bytes_consumed as u64);
                let tup = env.ctx.heap.alloc_tuple2(decoded.root, used_w);
                BifRet::ok(BifVal::from_raw_unchecked_call(tup))
            } else {
                BifRet::ok(BifVal::from_raw_unchecked_call(decoded.root))
            }
        }
        Err(EtfDecodeErr::SystemLimit) => BifRet::err(BifErr::SystemLimit),
        Err(_) => BifRet::err(BifErr::BadArg),
    }
}

// ============================================================================
// `ets:*` Implementations (`ets_full::EtsTable` + `DirectMatchSpec` + `OriginAlloc<Ets>`)
// ============================================================================

fn cbif_ets_new<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(name_atom) = args[0].as_atom() else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut is_named = false;
    let mut keypos: usize = 1;
    let mut table_type = EtsTableType::Set;
    let mut protection_atom = env.atoms.intern("protected");

    let mut cur = args[1].raw();
    while cur.tag() == TAG_CONS {
        let Some(pair) = env
            .ctx
            .heap
            .object_tail(cur, TAG_CONS)
            .and_then(|s| s.get(..2))
        else {
            return BifRet::err(BifErr::BadArg);
        };
        let opt = pair[0];
        cur = pair[1];
        if let Some(a_id) = opt.as_atom() {
            match env.atoms.resolve(a_id).as_deref() {
                Some("set") => table_type = EtsTableType::Set,
                Some("ordered_set") => table_type = EtsTableType::OrderedSet,
                Some("bag") => table_type = EtsTableType::Bag,
                Some("duplicate_bag") => table_type = EtsTableType::DuplicateBag,
                Some("named_table") => is_named = true,
                Some("public" | "protected" | "private" | "compressed") => {
                    if env.atoms.resolve(a_id).as_deref() != Some("compressed") {
                        protection_atom = a_id;
                    }
                }
                _ => return BifRet::err(BifErr::BadArg),
            }
        } else if let Some(tup) = env.ctx.heap.object_tail(opt, TAG_TUPLE)
            && tup.first().is_some_and(|h| {
                (h.0 & HDR_SUBTAG_MASK) == HDR_TUPLE && RawWord::header_payload(h.0) == 2
            })
            && let Some(k_id) = tup.get(1).and_then(|w| w.as_atom())
        {
            match env.atoms.resolve(k_id).as_deref() {
                Some("keypos") => {
                    let Some(kp) = tup.get(2).and_then(|w| w.as_small()) else {
                        return BifRet::err(BifErr::BadArg);
                    };
                    if kp < 1 {
                        return BifRet::err(BifErr::BadArg);
                    }
                    keypos = kp as usize;
                }
                Some(
                    "read_concurrency" | "write_concurrency" | "decentralized_counters" | "heir",
                ) => {}
                _ => return BifRet::err(BifErr::BadArg),
            }
        } else {
            return BifRet::err(BifErr::BadArg);
        }
    }
    if !cur.is_nil() {
        return BifRet::err(BifErr::BadArg);
    }

    let atoms_arc = if table_type == EtsTableType::OrderedSet {
        let snap = AtomTable::with_bootstrap();
        env.atoms.with_read_slice(|slice| {
            for s in slice.iter().skip(1) {
                let _ = snap.intern(s);
            }
        });
        Some(Arc::new(snap))
    } else {
        None
    };

    match env.ets.create_table_full(
        name_atom,
        is_named,
        table_type,
        keypos,
        env.self_pid,
        protection_atom,
        atoms_arc,
    ) {
        Ok(None) => BifRet::ok(BifVal::atom(name_atom)),
        Ok(Some(tid_idx)) => {
            let tid_ref = env
                .ctx
                .heap
                .alloc_local_ref(ETS_TID_REF_FLAG | (tid_idx as u64));
            BifRet::ok(BifVal::from_raw_unchecked_call(tid_ref))
        }
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

fn collect_ets_tuple_list(
    heap: &dreamvm_core_heap::HeapMut<'_>,
    mut cur: RawWord,
) -> Result<Vec<RawWord>, HeapErr> {
    let mut rows = Vec::new();
    while cur.tag() == TAG_CONS {
        let Some(pair) = heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
            return Err(HeapErr::BadArg);
        };
        if pair[0].tag() != TAG_TUPLE {
            return Err(HeapErr::BadArg);
        }
        rows.push(pair[0]);
        cur = pair[1];
    }
    if !cur.is_nil() {
        return Err(HeapErr::BadArg);
    }
    Ok(rows)
}

fn cbif_ets_insert<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let tab_word = args[0].raw();
    let obj_or_list = args[1].raw();
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, tab_word) else {
        return BifRet::err(BifErr::BadArg);
    };
    if obj_or_list.is_nil() {
        return BifRet::ok(BifVal::atom(ATOM_TRUE));
    }
    if obj_or_list.tag() == TAG_TUPLE {
        return match table.insert_in_heap(&mut env.ctx.heap, obj_or_list) {
            Ok(()) => BifRet::ok(BifVal::atom(ATOM_TRUE)),
            Err(e) => BifRet::err(BifErr::from_heap_err(e)),
        };
    }
    if obj_or_list.tag() == TAG_CONS {
        let Ok(rows) = collect_ets_tuple_list(&env.ctx.heap, obj_or_list) else {
            return BifRet::err(BifErr::BadArg);
        };
        for row in rows {
            if let Err(e) = table.insert_in_heap(&mut env.ctx.heap, row) {
                return BifRet::err(BifErr::from_heap_err(e));
            }
        }
        return BifRet::ok(BifVal::atom(ATOM_TRUE));
    }
    BifRet::err(BifErr::BadArg)
}

fn cbif_ets_insert_new<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let tab_word = args[0].raw();
    let obj_or_list = args[1].raw();
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, tab_word) else {
        return BifRet::err(BifErr::BadArg);
    };
    if obj_or_list.is_nil() {
        return BifRet::ok(BifVal::atom(ATOM_TRUE));
    }
    if obj_or_list.tag() == TAG_TUPLE {
        return match table.insert_new_in_heap(&mut env.ctx.heap, obj_or_list) {
            Ok(ok) => BifRet::ok(BifVal::atom(if ok { ATOM_TRUE } else { ATOM_FALSE })),
            Err(e) => BifRet::err(BifErr::from_heap_err(e)),
        };
    }
    if obj_or_list.tag() == TAG_CONS {
        let Ok(rows) = collect_ets_tuple_list(&env.ctx.heap, obj_or_list) else {
            return BifRet::err(BifErr::BadArg);
        };
        // OTP `ets:insert_new/2` on a list is all-or-nothing: verify none of the keys exist first!
        for &row in &rows {
            let Some(tail) = env.ctx.heap.object_tail(row, TAG_TUPLE) else {
                return BifRet::err(BifErr::BadArg);
            };
            let Some(&hdr) = tail.first() else {
                return BifRet::err(BifErr::BadArg);
            };
            if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
                return BifRet::err(BifErr::BadArg);
            }
            let Some(entry) = env.ets.lookup_entry(&env.ctx.heap, tab_word) else {
                return BifRet::err(BifErr::BadArg);
            };
            let Some(&key_w) = tail.get(entry.keypos_1based) else {
                return BifRet::err(BifErr::BadArg);
            };
            if table.member_in_heap(&env.ctx.heap, key_w) {
                return BifRet::ok(BifVal::atom(ATOM_FALSE));
            }
        }
        for row in rows {
            if let Err(e) = table.insert_in_heap(&mut env.ctx.heap, row) {
                return BifRet::err(BifErr::from_heap_err(e));
            }
        }
        return BifRet::ok(BifVal::atom(ATOM_TRUE));
    }
    BifRet::err(BifErr::BadArg)
}

fn cbif_ets_lookup<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let res = table.lookup_in_heap(&mut env.ctx.heap, args[1].raw());
    BifRet::ok(BifVal::from_raw_unchecked_call(res))
}

fn cbif_ets_lookup_element<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(pos_i64) = args[2].as_small().filter(|&p| p >= 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(table.lookup_element_in_heap(
        &mut env.ctx.heap,
        args[1].raw(),
        pos_i64 as usize,
    ))
}

fn cbif_ets_lookup_element_4<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(pos_i64) = args[2].as_small().filter(|&p| p >= 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !table.member_in_heap(&env.ctx.heap, args[1].raw()) {
        return BifRet::ok(args[3]);
    }
    BifRet::from_heap_result(table.lookup_element_in_heap(
        &mut env.ctx.heap,
        args[1].raw(),
        pos_i64 as usize,
    ))
}

fn cbif_ets_delete_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if env.ets.delete_table(&env.ctx.heap, args[0].raw()) {
        BifRet::ok(BifVal::atom(ATOM_TRUE))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn cbif_ets_delete_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let _ = table.delete_key_in_heap(&env.ctx.heap, args[1].raw());
    BifRet::ok(BifVal::atom(ATOM_TRUE))
}

fn cbif_ets_delete_object<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    match table.delete_object_in_heap(&env.ctx.heap, args[1].raw()) {
        Ok(_) => BifRet::ok(BifVal::atom(ATOM_TRUE)),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

fn cbif_ets_delete_all_objects<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    table.delete_all_objects();
    BifRet::ok(BifVal::atom(ATOM_TRUE))
}

fn cbif_ets_member<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let present = table.member_in_heap(&env.ctx.heap, args[1].raw());
    BifRet::ok(BifVal::atom(if present { ATOM_TRUE } else { ATOM_FALSE }))
}

fn cbif_ets_take<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let out = table.take_in_heap(&mut env.ctx.heap, args[1].raw());
    BifRet::ok(BifVal::from_raw_unchecked_call(out))
}

fn cbif_ets_tab2list<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let out = table.tab2list_in_heap(&mut env.ctx.heap);
    BifRet::ok(BifVal::from_raw_unchecked_call(out))
}

fn end_of_table_word(atoms: &AtomTable) -> RawWord {
    RawWord::atom(atoms.intern("$end_of_table"))
}

fn cbif_ets_first<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let w = table
        .first_in_heap(&mut env.ctx.heap)
        .unwrap_or_else(|| end_of_table_word(env.atoms));
    BifRet::ok(BifVal::from_raw_unchecked_call(w))
}

fn cbif_ets_last<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let w = table
        .last_in_heap(&mut env.ctx.heap)
        .unwrap_or_else(|| end_of_table_word(env.atoms));
    BifRet::ok(BifVal::from_raw_unchecked_call(w))
}

fn cbif_ets_next<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    match table.next_in_heap(&mut env.ctx.heap, args[1].raw()) {
        Ok(Some(w)) => BifRet::ok(BifVal::from_raw_unchecked_call(w)),
        Ok(None) => BifRet::ok(BifVal::from_raw_unchecked_call(end_of_table_word(
            env.atoms,
        ))),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

fn cbif_ets_prev<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    match table.prev_in_heap(&mut env.ctx.heap, args[1].raw()) {
        Ok(Some(w)) => BifRet::ok(BifVal::from_raw_unchecked_call(w)),
        Ok(None) => BifRet::ok(BifVal::from_raw_unchecked_call(end_of_table_word(
            env.atoms,
        ))),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

fn cbif_ets_safe_fixtable<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let flag = args[1].raw();
    if flag != RawWord::atom(ATOM_TRUE) && flag != RawWord::atom(ATOM_FALSE) {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    table.set_fixed(flag == RawWord::atom(ATOM_TRUE));
    BifRet::ok(BifVal::atom(ATOM_TRUE))
}

fn cbif_ets_first_lookup<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(key_w) = table.first_in_heap(&mut env.ctx.heap) else {
        return BifRet::ok(BifVal::from_raw_unchecked_call(end_of_table_word(
            env.atoms,
        )));
    };
    let objs_w = table.lookup_in_heap(&mut env.ctx.heap, key_w);
    let pair = env.ctx.heap.alloc_tuple(&[key_w, objs_w]);
    BifRet::ok(BifVal::from_raw_unchecked_call(pair))
}

fn cbif_ets_last_lookup<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(key_w) = table.last_in_heap(&mut env.ctx.heap) else {
        return BifRet::ok(BifVal::from_raw_unchecked_call(end_of_table_word(
            env.atoms,
        )));
    };
    let objs_w = table.lookup_in_heap(&mut env.ctx.heap, key_w);
    let pair = env.ctx.heap.alloc_tuple(&[key_w, objs_w]);
    BifRet::ok(BifVal::from_raw_unchecked_call(pair))
}

fn cbif_ets_next_lookup<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    match table.next_in_heap(&mut env.ctx.heap, args[1].raw()) {
        Ok(Some(key_w)) => {
            let objs_w = table.lookup_in_heap(&mut env.ctx.heap, key_w);
            let pair = env.ctx.heap.alloc_tuple(&[key_w, objs_w]);
            BifRet::ok(BifVal::from_raw_unchecked_call(pair))
        }
        Ok(None) => BifRet::ok(BifVal::from_raw_unchecked_call(end_of_table_word(
            env.atoms,
        ))),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

fn cbif_ets_prev_lookup<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    match table.prev_in_heap(&mut env.ctx.heap, args[1].raw()) {
        Ok(Some(key_w)) => {
            let objs_w = table.lookup_in_heap(&mut env.ctx.heap, key_w);
            let pair = env.ctx.heap.alloc_tuple(&[key_w, objs_w]);
            BifRet::ok(BifVal::from_raw_unchecked_call(pair))
        }
        Ok(None) => BifRet::ok(BifVal::from_raw_unchecked_call(end_of_table_word(
            env.atoms,
        ))),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

fn cbif_ets_slot<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(pos) = args[1].as_small().filter(|&p| p >= 0) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let w = table
        .slot_in_heap(&mut env.ctx.heap, pos as usize)
        .unwrap_or_else(|| end_of_table_word(env.atoms));
    BifRet::ok(BifVal::from_raw_unchecked_call(w))
}

fn parse_one_counter_op(
    heap: &dreamvm_core_heap::HeapMut<'_>,
    op_word: RawWord,
    default_pos: usize,
) -> Result<CounterOp, HeapErr> {
    if dreamvm_core_heap::bigint::is_integer_in_heap(heap, op_word) {
        return Ok(CounterOp::incr(default_pos, op_word));
    }
    let Some(tail) = heap.object_tail(op_word, TAG_TUPLE) else {
        return Err(HeapErr::BadArg);
    };
    let Some(&hdr) = tail.first() else {
        return Err(HeapErr::BadArg);
    };
    if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return Err(HeapErr::BadArg);
    }
    match RawWord::header_payload(hdr.0) {
        2 => {
            let pos = tail
                .get(1)
                .and_then(|w| w.as_small())
                .filter(|&p| p >= 1)
                .ok_or(HeapErr::BadArg)? as usize;
            let incr = *tail.get(2).ok_or(HeapErr::BadArg)?;
            Ok(CounterOp::incr(pos, incr))
        }
        4 => {
            let pos = tail
                .get(1)
                .and_then(|w| w.as_small())
                .filter(|&p| p >= 1)
                .ok_or(HeapErr::BadArg)? as usize;
            let incr = *tail.get(2).ok_or(HeapErr::BadArg)?;
            let thresh = *tail.get(3).ok_or(HeapErr::BadArg)?;
            let set_v = *tail.get(4).ok_or(HeapErr::BadArg)?;
            Ok(CounterOp::with_threshold(pos, incr, thresh, set_v))
        }
        _ => Err(HeapErr::BadArg),
    }
}

fn cbif_ets_update_counter_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    ets_update_counter_impl(env, args[0].raw(), args[1].raw(), args[2].raw(), None)
}

fn cbif_ets_update_counter_4<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    ets_update_counter_impl(
        env,
        args[0].raw(),
        args[1].raw(),
        args[2].raw(),
        Some(args[3].raw()),
    )
}

fn ets_update_counter_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    tab_word: RawWord,
    key: RawWord,
    op_arg: RawWord,
    default_tuple: Option<RawWord>,
) -> BifRet<'call> {
    let Some(entry) = env.ets.lookup_entry(&env.ctx.heap, tab_word) else {
        return BifRet::err(BifErr::BadArg);
    };
    let default_pos = entry.keypos_1based + 1;
    let (ops, is_list) = if op_arg.tag() == TAG_CONS {
        let mut list_ops = Vec::new();
        let mut cur = op_arg;
        while cur.tag() == TAG_CONS {
            let Some(pair) = env
                .ctx
                .heap
                .object_tail(cur, TAG_CONS)
                .and_then(|s| s.get(..2))
            else {
                return BifRet::err(BifErr::BadArg);
            };
            let Ok(op) = parse_one_counter_op(&env.ctx.heap, pair[0], default_pos) else {
                return BifRet::err(BifErr::BadArg);
            };
            list_ops.push(op);
            cur = pair[1];
        }
        if !cur.is_nil() || list_ops.is_empty() {
            return BifRet::err(BifErr::BadArg);
        }
        (list_ops, true)
    } else {
        let Ok(op) = parse_one_counter_op(&env.ctx.heap, op_arg, default_pos) else {
            return BifRet::err(BifErr::BadArg);
        };
        (vec![op], false)
    };

    if let Some(def_row) = default_tuple
        && !entry.table.member_in_heap(&env.ctx.heap, key)
    {
        let Some(dtail) = env.ctx.heap.object_tail(def_row, TAG_TUPLE) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(&dhdr) = dtail.first() else {
            return BifRet::err(BifErr::BadArg);
        };
        let arity = RawWord::header_payload(dhdr.0);
        if (dhdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || entry.keypos_1based > arity {
            return BifRet::err(BifErr::BadArg);
        }
        let Some(elems) = dtail.get(1..1 + arity) else {
            return BifRet::err(BifErr::BadArg);
        };
        let mut patched = elems.to_vec();
        patched[entry.keypos_1based - 1] = key;
        let top = env.ctx.heap.young_top;
        let need = 1 + patched.len();
        let row_w = if let Some(dst) = env.ctx.heap.young.get_mut(top..top + need) {
            dst[0] = RawWord::tuple_header(patched.len());
            dst[1..].copy_from_slice(&patched);
            env.ctx.heap.young_top = top + need;
            RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
        } else {
            env.ctx.heap.overflow_mut().alloc_tuple(&patched)
        };
        if let Err(e) = entry.table.insert_in_heap(&mut env.ctx.heap, row_w) {
            return BifRet::err(BifErr::from_heap_err(e));
        }
    }

    if is_list {
        match entry
            .table
            .update_counter_many_in_heap(&mut env.ctx.heap, key, &ops)
        {
            Ok(vals) => {
                let mut acc = RawWord::nil();
                for v in vals.into_iter().rev() {
                    acc = env.ctx.heap.alloc_cons(v, acc);
                }
                BifRet::ok(BifVal::from_raw_unchecked_call(acc))
            }
            Err(e) => BifRet::err(BifErr::from_heap_err(e)),
        }
    } else {
        BifRet::from_heap_result(
            entry
                .table
                .update_counter_in_heap(&mut env.ctx.heap, key, ops[0]),
        )
    }
}

fn parse_pos_val_pair(
    heap: &dreamvm_core_heap::HeapMut<'_>,
    w: RawWord,
) -> Option<(usize, RawWord)> {
    let tail = heap.object_tail(w, TAG_TUPLE)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 2 {
        return None;
    }
    let pos = tail.get(1)?.as_small().filter(|&p| p >= 1)? as usize;
    Some((pos, *tail.get(2)?))
}

fn cbif_ets_update_element<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let spec = args[2].raw();
    let updates = if spec.tag() == TAG_TUPLE {
        let Some(pair) = parse_pos_val_pair(&env.ctx.heap, spec) else {
            return BifRet::err(BifErr::BadArg);
        };
        vec![pair]
    } else if spec.tag() == TAG_CONS || spec.is_nil() {
        let mut out = Vec::new();
        let mut cur = spec;
        while cur.tag() == TAG_CONS {
            let Some(c) = env
                .ctx
                .heap
                .object_tail(cur, TAG_CONS)
                .and_then(|s| s.get(..2))
            else {
                return BifRet::err(BifErr::BadArg);
            };
            let Some(pair) = parse_pos_val_pair(&env.ctx.heap, c[0]) else {
                return BifRet::err(BifErr::BadArg);
            };
            out.push(pair);
            cur = c[1];
        }
        if !cur.is_nil() {
            return BifRet::err(BifErr::BadArg);
        }
        out
    } else {
        return BifRet::err(BifErr::BadArg);
    };

    match table.update_element_in_heap(&mut env.ctx.heap, args[1].raw(), &updates) {
        Ok(found) => BifRet::ok(BifVal::atom(if found { ATOM_TRUE } else { ATOM_FALSE })),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// The calling process, for the `{self}` and `node()` of a table match spec. This
/// table path has no node table, so `node()` reads as an unnamed node.
fn ets_process(env: &CoreBifEnv<'_, '_, '_>) -> LocalProcess {
    LocalProcess {
        self_pid: env.self_pid,
        node: env.atoms.intern("nonode@nohost"),
    }
}

fn cbif_ets_select<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let ms = match CompiledMatchSpec::compile_from_heap(&mut env.ctx.heap, env.atoms, args[1].raw())
    {
        Ok(ms) => ms,
        Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
    };
    let process = ets_process(env);
    let out = table.select_in_heap(&mut env.ctx.heap, &ms, &process);
    BifRet::ok(BifVal::from_raw_unchecked_call(out))
}

fn cbif_ets_select_count<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let ms = match CompiledMatchSpec::compile_from_heap(&mut env.ctx.heap, env.atoms, args[1].raw())
    {
        Ok(ms) => ms,
        Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
    };
    let process = ets_process(env);
    let count = table.select_count(&ms, &process);
    let out = from_u64(&mut env.ctx.heap, count as u64);
    BifRet::ok(BifVal::from_raw_unchecked_call(out))
}

fn cbif_ets_select_delete<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let ms = match CompiledMatchSpec::compile_from_heap(&mut env.ctx.heap, env.atoms, args[1].raw())
    {
        Ok(ms) => ms,
        Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
    };
    let process = ets_process(env);
    let deleted = table.select_delete(&ms, &process);
    let out = from_u64(&mut env.ctx.heap, deleted as u64);
    BifRet::ok(BifVal::from_raw_unchecked_call(out))
}

fn cbif_ets_match_object<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(table.match_object_in_heap(
        &mut env.ctx.heap,
        env.atoms,
        args[1].raw(),
    ))
}

fn cbif_ets_match<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let dollar_dollar = RawWord::atom(env.atoms.intern("$$"));
    let body = env.ctx.heap.alloc_cons(dollar_dollar, RawWord::nil());
    let clause = env
        .ctx
        .heap
        .alloc_tuple(&[args[1].raw(), RawWord::nil(), body]);
    let spec = env.ctx.heap.alloc_cons(clause, RawWord::nil());
    let ms = match CompiledMatchSpec::compile_from_heap(&mut env.ctx.heap, env.atoms, spec) {
        Ok(ms) => ms,
        Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
    };
    let process = ets_process(env);
    let out = table.select_in_heap(&mut env.ctx.heap, &ms, &process);
    BifRet::ok(BifVal::from_raw_unchecked_call(out))
}

fn cbif_ets_match_delete<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let body = env
        .ctx
        .heap
        .alloc_cons(RawWord::atom(ATOM_TRUE), RawWord::nil());
    let clause = env
        .ctx
        .heap
        .alloc_tuple(&[args[1].raw(), RawWord::nil(), body]);
    let spec = env.ctx.heap.alloc_cons(clause, RawWord::nil());
    let ms = match CompiledMatchSpec::compile_from_heap(&mut env.ctx.heap, env.atoms, spec) {
        Ok(ms) => ms,
        Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
    };
    let process = ets_process(env);
    let _ = table.select_delete(&ms, &process);
    BifRet::ok(BifVal::atom(ATOM_TRUE))
}

fn ets_info_item_word(
    env: &mut CoreBifEnv<'_, '_, '_>,
    entry: &dreamvm_core_heap::ets::RegisteredEtsTable,
    item_name: &str,
) -> Option<RawWord> {
    match item_name {
        "size" => Some(from_u64(&mut env.ctx.heap, entry.table.len() as u64)),
        "keypos" => Some(from_u64(&mut env.ctx.heap, entry.keypos_1based as u64)),
        "named_table" => Some(RawWord::atom(if entry.named_table {
            ATOM_TRUE
        } else {
            ATOM_FALSE
        })),
        "name" => Some(RawWord::atom(entry.name_atom)),
        "owner" => Some(entry.owner_pid),
        "protection" => {
            let p = if entry.protection_atom != 0 {
                entry.protection_atom
            } else {
                env.atoms.intern("protected")
            };
            Some(RawWord::atom(p))
        }
        "type" => {
            let t_str = match entry.table_type {
                EtsTableType::Set => "set",
                EtsTableType::OrderedSet => "ordered_set",
                EtsTableType::Bag => "bag",
                EtsTableType::DuplicateBag => "duplicate_bag",
            };
            Some(RawWord::atom(env.atoms.intern(t_str)))
        }
        "id" => {
            let tid_ref = env
                .ctx
                .heap
                .alloc_local_ref(ETS_TID_REF_FLAG | (entry.id as u64));
            Some(tid_ref)
        }
        "memory" => Some(from_u64(
            &mut env.ctx.heap,
            (64 + entry.table.len() * 8) as u64,
        )),
        "compressed" => Some(RawWord::atom(ATOM_FALSE)),
        "fixed" => Some(RawWord::atom(if entry.table.is_fixed() {
            ATOM_TRUE
        } else {
            ATOM_FALSE
        })),
        "binary" => {
            let infos = entry.table.binary_infos();
            let mut list = RawWord::nil();
            for (addr, sz, rc) in infos.into_iter().rev() {
                let addr_w = from_u64(&mut env.ctx.heap, addr);
                let sz_w = from_u64(&mut env.ctx.heap, sz as u64);
                let rc_w = from_u64(&mut env.ctx.heap, rc as u64);
                let tup = env.ctx.heap.alloc_tuple(&[addr_w, sz_w, rc_w]);
                list = env.ctx.heap.alloc_cons(tup, list);
            }
            Some(list)
        }
        _ => None,
    }
}

fn is_potential_ets_tab_ref(heap: &dreamvm_core_heap::HeapMut<'_>, tab: RawWord) -> bool {
    if tab.is_atom() {
        return true;
    }
    let Some(tail) = heap.object_tail(tab, TAG_BOXED) else {
        return false;
    };
    tail.first()
        .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_LOCAL_REF)
}

fn cbif_ets_info_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let tab = args[0].raw();
    if !is_potential_ets_tab_ref(&env.ctx.heap, tab) {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(entry) = env.ets.lookup_entry(&env.ctx.heap, tab) else {
        return BifRet::ok(BifVal::atom(ATOM_UNDEFINED));
    };
    let keys = [
        "id",
        "name",
        "named_table",
        "type",
        "keypos",
        "protection",
        "owner",
        "size",
        "memory",
    ];
    let mut acc = RawWord::nil();
    for k in keys.iter().rev() {
        if let Some(val) = ets_info_item_word(env, &entry, k) {
            let k_atom = RawWord::atom(env.atoms.intern(k));
            let pair = env.ctx.heap.alloc_tuple2(k_atom, val);
            acc = env.ctx.heap.alloc_cons(pair, acc);
        }
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(acc))
}

fn cbif_ets_info_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let tab = args[0].raw();
    let Some(item_atom) = args[1].as_atom() else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(item_name) = env.atoms.resolve(item_atom) else {
        return BifRet::err(BifErr::BadArg);
    };
    const VALID_ITEMS: &[&str] = &[
        "id",
        "name",
        "named_table",
        "type",
        "keypos",
        "protection",
        "owner",
        "size",
        "memory",
        "compressed",
        "fixed",
        "binary",
    ];
    if !VALID_ITEMS.contains(&item_name.as_str()) || !is_potential_ets_tab_ref(&env.ctx.heap, tab) {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(entry) = env.ets.lookup_entry(&env.ctx.heap, tab) else {
        return BifRet::ok(BifVal::atom(ATOM_UNDEFINED));
    };
    match ets_info_item_word(env, &entry, &item_name) {
        Some(w) => BifRet::ok(BifVal::from_raw_unchecked_call(w)),
        None => BifRet::err(BifErr::BadArg),
    }
}

fn cbif_erlang_make_fun_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(m_atom), Some(f_atom), Some(ar)) =
        (args[0].as_atom(), args[1].as_atom(), args[2].as_small())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(0..=255).contains(&ar) {
        return BifRet::err(BifErr::BadArg);
    }
    let packed = (u64::from(m_atom) << 32) | u64::from(f_atom);
    let fun_w = env
        .ctx
        .heap
        .alloc_closure(CLOSURE_FLAG_EXT_FUN, packed, &[RawWord::small(ar)]);
    BifRet::ok(BifVal::from_raw_unchecked_call(fun_w))
}

fn alloc_ascii_charlist(heap: &mut dreamvm_core_heap::HeapMut<'_>, s: &str) -> RawWord {
    let mut list = RawWord::nil();
    for b in s.bytes().rev() {
        list = heap.alloc_cons(RawWord::small(i64::from(b)), list);
    }
    list
}

fn cbif_erlang_pid_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(formatted) = dreamvm_core_heap::term_printer::local_pid_text(args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let list = alloc_ascii_charlist(&mut env.ctx.heap, &formatted);
    BifRet::ok(BifVal::from_raw_unchecked_call(list))
}

/// The `N` dot-separated decimal numbers of `prefix N.N.N suffix`, each
/// accumulated as OTP's `bif.c` parsers do, in a wrapping 64-bit word.
fn parse_identity_numbers<const N: usize>(
    text: &[u8],
    prefix: &[u8],
    suffix: u8,
) -> Option<[u64; N]> {
    let mut rest = text.strip_prefix(prefix)?;
    let mut out = [0_u64; N];
    for (i, slot) in out.iter_mut().enumerate() {
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        *slot = rest[..digits].iter().fold(0_u64, |acc, &b| {
            acc.wrapping_mul(10).wrapping_add(u64::from(b - b'0'))
        });
        rest = &rest[digits..];
        let sep = if i + 1 == N { suffix } else { b'.' };
        rest = rest.strip_prefix(&[sep])?;
    }
    rest.is_empty().then_some(out)
}

fn cbif_erlang_list_to_pid_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let mut cur = args[0].raw();
    let mut bytes = Vec::with_capacity(24);
    while cur.tag() == TAG_CONS {
        let Some(pair) = env.ctx.heap.object_tail(cur, TAG_CONS) else {
            return BifRet::err(BifErr::BadArg);
        };
        if pair.len() < 2 {
            return BifRet::err(BifErr::BadArg);
        }
        let Some(b) = pair[0].as_small().filter(|&n| (0..=255).contains(&n)) else {
            return BifRet::err(BifErr::BadArg);
        };
        bytes.push(b as u8);
        cur = pair[1];
        if bytes.len() > 64 {
            return BifRet::err(BifErr::BadArg);
        }
    }
    if !cur.is_nil() {
        return BifRet::err(BifErr::BadArg);
    }
    // `list_to_pid_1` reads the bytes as a C string, so a NUL ends the text, and
    // accumulates each number in a wrapping `Uint`.
    let text = bytes.split(|&b| b == 0).next().unwrap_or(&[]);
    let Some([node, id, ser]) = parse_identity_numbers(text, b"<", b'>') else {
        return BifRet::err(BifErr::BadArg);
    };
    if node != 0 {
        return BifRet::err(BifErr::BadArg);
    }
    // `<0.Number.Serial>` names the local pid with those wire numbers. OTP takes a
    // number below 2^28 and any 32-bit serial; a DREAM pid word holds a serial below
    // 2^24 (its scheduler home and generation), so a larger one is `badarg`.
    if id > (1 << 28) - 1 {
        return BifRet::err(BifErr::BadArg);
    }
    let (Ok(id), Ok(ser)) = (u32::try_from(id), u32::try_from(ser)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(pid) = RawWord::local_pid_from_numbers(id, ser) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::ok(BifVal::from_raw_unchecked_call(pid))
}

fn cbif_erlang_ref_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = args[0].raw();
    let Some(tail) = env.ctx.heap.object_tail(w, TAG_BOXED) else {
        return BifRet::err(BifErr::BadArg);
    };
    if tail.len() < 2 {
        return BifRet::err(BifErr::BadArg);
    }
    let sub = tail[0].0 & HDR_SUBTAG_MASK;
    let formatted = if sub == HDR_LOCAL_REF || sub == dreamvm_core_word::HDR_COLD_HANDLE {
        dreamvm_core_heap::term_printer::local_ref_text(tail[0].0, tail[1].0)
    } else if let Some((_, ids, _)) = dreamvm_core_word::erly_bridge::external_ref_parts(tail) {
        format!("#Ref<0.{}.{}.{}>", ids[2], ids[1], ids[0])
    } else {
        return BifRet::err(BifErr::BadArg);
    };
    let list = alloc_ascii_charlist(&mut env.ctx.heap, &formatted);
    BifRet::ok(BifVal::from_raw_unchecked_call(list))
}

fn cbif_erlang_port_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(formatted) = dreamvm_core_heap::term_printer::local_port_text(args[0].raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let list = alloc_ascii_charlist(&mut env.ctx.heap, &formatted);
    BifRet::ok(BifVal::from_raw_unchecked_call(list))
}

fn cbif_ets_whereis<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args[0].as_atom().is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    match env.ets.lookup_entry(&env.ctx.heap, args[0].raw()) {
        Some(entry) => {
            let tid_ref = env
                .ctx
                .heap
                .alloc_local_ref(ETS_TID_REF_FLAG | u64::from(entry.id));
            BifRet::ok(BifVal::from_raw_unchecked_call(tid_ref))
        }
        None => BifRet::ok(BifVal::atom(dreamvm_core_word::ATOM_UNDEFINED)),
    }
}

fn cbif_ets_all<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let all = env.ets.all_table_identifiers();
    let mut list = RawWord::nil();
    for (id, named, name_atom) in all.into_iter().rev() {
        let item = if named {
            RawWord::atom(name_atom)
        } else {
            env.ctx
                .heap
                .alloc_local_ref(ETS_TID_REF_FLAG | u64::from(id))
        };
        list = env.ctx.heap.alloc_cons(item, list);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(list))
}

#[cfg(test)]
mod adaptive_cost_tests {
    use super::*;
    use crate::RegionOwnerBifExt;
    use dreamvm_core_heap::RegionOwner;
    use std::cell::Cell;

    thread_local! {
        static TEST_CLOCK_NS: Cell<u64> = const { Cell::new(0) };
        static TEST_STEP_NS: Cell<u64> = const { Cell::new(0) };
    }

    fn synthetic_clock_ns() -> u64 {
        TEST_CLOCK_NS.with(|clk| {
            let cur = clk.get();
            let step = TEST_STEP_NS.with(Cell::get);
            clk.set(cur.saturating_add(step));
            cur
        })
    }

    fn cbif_test_extra_reds<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        let extra = args.first().and_then(|v| v.as_small()).unwrap_or(0).max(0) as u32;
        env.ctx.charge_work(extra);
        BifRet::ok(BifVal::small(i64::from(env.ctx.extra_reds)))
    }

    #[test]
    fn adaptive_slot_cache_line_layout_and_overflow_safe_formula() {
        assert_eq!(core::mem::size_of::<AdaptiveBifSlot>(), 64);
        assert_eq!(core::mem::align_of::<AdaptiveBifSlot>(), 64);
        assert_eq!(compute_adaptive_reds(1, 0, 0), 1);
        assert_eq!(compute_adaptive_reds(1, 0, u64::MAX), 1);
        assert_eq!(compute_adaptive_reds(10, 4, 1024), 14);
        assert_eq!(
            compute_adaptive_reds(10, 4, 4 * 1024 * 1024),
            MAX_ADAPTIVE_BIF_REDS
        );
        assert_eq!(
            compute_adaptive_reds(4000, 4000, u64::MAX),
            MAX_ADAPTIVE_BIF_REDS
        );
    }

    #[test]
    fn cold_start_warmup_and_steady_state_write_deadband() {
        let slot = AdaptiveBifSlot::new(1, false, false, 0);
        // 30 us = 200 raw reductions (< 512 B updates base_cost).
        for expected_stage in 1..=WARMUP_STAGE_WARMED {
            let _ = slot.record_sample(0, 64, 30_000);
            assert_eq!(slot.warmup_stage.load(Ordering::Relaxed), expected_stage);
        }
        let warmed_stats = slot.snapshot(0, ("test", "warm", 1));
        assert_eq!(warmed_stats.warmup_stage, WARMUP_STAGE_WARMED);
        assert!(
            (150..=200).contains(&warmed_stats.base_cost),
            "expected converged base_cost near 200, got {}",
            warmed_stats.base_cost
        );
        assert_eq!(warmed_stats.per_kb_cost, 0);

        // Stabilize within the 12.5% write deadband of 200 (`[178..=200]`).
        for _ in 0..8 {
            let _ = slot.record_sample(0, 64, 30_000);
        }
        let steady_packed = slot.packed_cost.load(Ordering::Relaxed);
        let (steady_base, _) = AdaptiveBifSlot::unpack_cost(steady_packed);
        assert!(
            (178..=200).contains(&steady_base),
            "expected steady_base within 12.5% deadband of 200, got {steady_base}"
        );

        // < 12.5% jitter around `steady_base` must NOT write `packed_cost` once `warmup_stage == 8`.
        let jitter_reds = u64::from(steady_base) + u64::from(steady_base >> 4);
        let _ = slot.record_sample(0, 64, jitter_reds * TARGET_NS_PER_RED);
        assert_eq!(
            slot.packed_cost.load(Ordering::Relaxed),
            steady_packed,
            "steady-state < 12.5% jitter must leave packed_cost untouched"
        );

        // A sustained +30% shift (`260` vs `<= 200`, outside 12.5% deadband) MUST advance `packed_cost`.
        let _ = slot.record_sample(0, 64, 260 * TARGET_NS_PER_RED);
        let (shifted_base, _) =
            AdaptiveBifSlot::unpack_cost(slot.packed_cost.load(Ordering::Relaxed));
        assert!(
            shifted_base > steady_base,
            "shift > 12.5% must advance packed_cost ({steady_base} -> {shifted_base})"
        );
    }

    #[test]
    fn bimodal_unclamped_per_kb_slope_and_two_sample_spike_rejection() {
        let slot = AdaptiveBifSlot::new(2, false, false, 0);
        // Reject a single one-off > 4x spike (2 -> 1000), then decay cleanly if next sample is 2.
        let (base_after_one_spike, _, _, _) = slot.record_sample(0, 32, 1000 * TARGET_NS_PER_RED);
        assert_eq!(base_after_one_spike, 2);
        let (base_after_normal, _, _, _) = slot.record_sample(0, 32, 2 * TARGET_NS_PER_RED);
        assert_eq!(base_after_normal, 2);

        // Confirm a sustained > 4x jump on two consecutive samples, then decay smoothly back to 1.
        let _ = slot.record_sample(0, 32, 800 * TARGET_NS_PER_RED);
        let (confirmed_base, _, _, _) = slot.record_sample(0, 32, 800 * TARGET_NS_PER_RED);
        assert!(
            confirmed_base >= 200,
            "2nd spike sample must confirm jump: {confirmed_base}"
        );
        for _ in 0..24 {
            let _ = slot.record_sample(0, 32, TARGET_NS_PER_RED);
        }
        let (decayed_base, _) = slot.snapshot_costs_for_test();
        assert_eq!(decayed_base, 1, "EWMA must decay back down to floor 1");

        // Unclamped >= 512 B slope fit: 4 MiB taking 16,000 raw reductions (2.4 ms) -> 4 reds/KiB!
        let w_4mib = 4 * 1024 * 1024;
        let elapsed_16k_reds = 16_000 * TARGET_NS_PER_RED;
        for _ in 0..12 {
            let _ = slot.record_sample(0, w_4mib, elapsed_16k_reds);
        }
        let (base_final, kb_final) = slot.snapshot_costs_for_test();
        assert_eq!(base_final, 1);
        assert_eq!(
            kb_final, 4,
            "unclamped raw_reds must fit per_kb_cost = 4 on 4 MiB"
        );
        assert_eq!(
            compute_adaptive_reds(base_final, kb_final, 256 * 1024),
            1 + 1024
        );
        assert_eq!(
            compute_adaptive_reds(base_final, kb_final, w_4mib),
            MAX_ADAPTIVE_BIF_REDS
        );
    }

    #[test]
    fn shallow_byte_weight_and_direct_bif_ctx_charges_and_sim_determinism() {
        let mut owner = RegionOwner::with_capacity(4096, 0);
        let atoms = AtomTable::new();
        let ets = EtsRegistry::new();

        let reg = CoreBifRegistration {
            module: "dreamvm_adaptive_unit",
            function: "charge_probe",
            arity: 1,
            base_cost: 1,
            capability: None,
            is_public: true,
            wants_process: false,
            func: cbif_test_extra_reds,
            native_impl: "dreamvm-core-bif::test",
            origin: "unit",
        };
        let slot = CoreBifRegistry::upsert_dev_bif(&reg, "dreamvm_adaptive_unit", 1)
            .expect("register test dev bif");

        let _ = owner.with_bif_ctx(|ctx| {
            ctx.charge_bytes(1024); // +4
            ctx.charge_items(96); // +3
            ctx.charge_work(5); // +5
            assert_eq!(ctx.extra_reds, 12);

            let bin_h = alloc_binary_raw(&mut ctx.heap, &[7u8; 32]);
            let bin_refc = alloc_binary_raw(&mut ctx.heap, &[9u8; 2048]);
            let sub_bin =
                dreamvm_core_heap::binary::sub_binary_slice_raw(&mut ctx.heap, bin_refc, 10, 500)
                    .unwrap();
            let tup =
                ctx.heap
                    .alloc_tuple(&[RawWord::small(1), RawWord::small(2), RawWord::small(3)]);
            let fmap = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
                &mut ctx.heap,
                &[
                    (RawWord::small(1), RawWord::small(10)),
                    (RawWord::small(2), RawWord::small(20)),
                ],
            )
            .unwrap();
            let mut hamt =
                dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap();
            for i in 0..40 {
                hamt = map_put_raw_with_atoms(
                    &mut ctx.heap,
                    None,
                    hamt,
                    RawWord::small(i),
                    RawWord::small(i),
                )
                .unwrap();
            }
            let cons = ctx.heap.alloc_cons(RawWord::small(1), RawWord::nil());

            let b = |w: RawWord| BifVal::from_raw_unchecked_call(w);
            assert_eq!(
                shallow_args_byte_weight(&ctx.heap, &[BifVal::small(42), b(cons)]),
                0
            );
            assert_eq!(shallow_args_byte_weight(&ctx.heap, &[b(bin_h)]), 32);
            assert_eq!(shallow_args_byte_weight(&ctx.heap, &[b(bin_refc)]), 2048);
            assert_eq!(shallow_args_byte_weight(&ctx.heap, &[b(sub_bin)]), 500);
            assert_eq!(shallow_args_byte_weight(&ctx.heap, &[b(tup)]), 3 * 16);
            assert_eq!(shallow_args_byte_weight(&ctx.heap, &[b(fmap)]), 2 * 16);
            assert_eq!(shallow_args_byte_weight(&ctx.heap, &[b(hamt)]), 40 * 16);

            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            env.ctx.charge_work(19);
            assert_eq!(env.ctx.extra_reds, 12 + 19);

            // Calibrate `slot` on RealDriver synthetic clock (`45 us = 300 reds`).
            TEST_CLOCK_NS.with(|c| c.set(1_000));
            TEST_STEP_NS.with(|s| s.set(45_000));
            for tick in 0..16u32 {
                let _ = CoreBifRegistry::call_adaptive(
                    slot,
                    &mut env,
                    &[BifVal::small(7)],
                    Some((tick * 256, synthetic_clock_ns)),
                );
            }
            let stats = CoreBifRegistry::adaptive_stats(slot).expect("stats present");
            assert!(stats.base_cost > 100);

            // SimDriver (`real_sample = None`) MUST still charge exact `1 + extra_reds` (1 + 7 = 8)!
            let (_ret, sim_reds, overrun, warn) =
                CoreBifRegistry::call_adaptive(slot, &mut env, &[BifVal::small(7)], None);
            assert_eq!(sim_reds, 8);
            assert!(!overrun);
            assert!(warn.is_none());
        });
    }

    #[test]
    fn phash2_deep_term_warmup_never_inflates_base_cost_and_charges_unsampled_deep_calls() {
        let mut owner = RegionOwner::with_capacity(65_536, 0);
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let phash2_slot = CoreBifRegistry::matching_static_slots("erlang", "phash2", 1)[0];
        CoreBifRegistry::reset_slot_adaptive_state(phash2_slot);

        let _ = owner.with_bif_ctx(|ctx| {
            // `charge_bytes` and `charge_items` count emitted/processed units, not
            // traversed input bytes, and must never mutate `input_bytes_hint`.
            ctx.input_bytes_hint = 0;
            ctx.charge_bytes(4096);
            ctx.charge_items(128);
            assert_eq!(ctx.input_bytes_hint, 0);
            ctx.extra_reds = 0;

            let mut small_chain = RawWord::nil();
            for i in 1..=10 {
                small_chain = ctx.heap.alloc_tuple2(RawWord::small(i), small_chain);
            }
            let mut large_chain = RawWord::nil();
            for i in 1..=4_000 {
                large_chain = ctx.heap.alloc_tuple2(RawWord::small(i), large_chain);
            }
            let mut large_list = RawWord::nil();
            for i in (1..=4_000).rev() {
                large_list = ctx.heap.alloc_cons(RawWord::small(i), large_list);
            }
            assert_eq!(shallow_args_byte_weight(&ctx.heap, &[BifVal::from_raw_unchecked_call(large_list)]), 0);

            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            let b = |w: RawWord| BifVal::from_raw_unchecked_call(w);

            // 1. Fully self-metered deep list calls (`elapsed_ns <= extra_reds * TARGET_NS_PER_RED`)
            //    must keep `base_cost == 1` and `per_kb_cost == 0`, so an unsampled deep-list call
            //    (`tick = 1` once `warmup_stage > 0`) charges `1 + extra_reds`.
            TEST_CLOCK_NS.with(|c| c.set(1_000));
            TEST_STEP_NS.with(|s| s.set(125 * TARGET_NS_PER_RED));
            for tick in 0..8u32 {
                let _ = CoreBifRegistry::call_adaptive(
                    phash2_slot,
                    &mut env,
                    &[b(large_list)],
                    Some((tick * 128, synthetic_clock_ns)),
                );
            }
            let stats_metered = CoreBifRegistry::adaptive_stats(phash2_slot).expect("phash2 stats");
            assert_eq!(stats_metered.base_cost, 1);
            assert_eq!(stats_metered.per_kb_cost, 0);

            TEST_STEP_NS.with(|s| s.set(0));
            let clock_before_unsampled = TEST_CLOCK_NS.with(std::cell::Cell::get);
            let (_, unsampled_uncalibrated_reds, _, _) = CoreBifRegistry::call_adaptive(
                phash2_slot,
                &mut env,
                &[b(large_list)],
                Some((1, synthetic_clock_ns)),
            );
            assert_eq!(
                TEST_CLOCK_NS.with(std::cell::Cell::get),
                clock_before_unsampled,
                "tick = 1 after warmup must take the unsampled fast path"
            );

            // 2. Warm `phash2/1` on large list inputs with heavy unmetered CPU time
            //    (`300 us = 2,000 raw reds`) so `per_kb_cost` learns a positive slope while
            //    `< 512 B` `base_cost` stays `1`.
            TEST_STEP_NS.with(|s| s.set(300_000));
            for tick in 0..16u32 {
                let _ = CoreBifRegistry::call_adaptive(
                    phash2_slot,
                    &mut env,
                    &[b(large_list)],
                    Some((tick * 4096, synthetic_clock_ns)),
                );
            }
            let stats = CoreBifRegistry::adaptive_stats(phash2_slot).expect("phash2 stats");
            assert_eq!(
                stats.base_cost, 1,
                "deep list traversal must classify under per_kb_cost without inflating base_cost: {stats:?}"
            );
            assert!(
                stats.per_kb_cost > 0,
                "heavy deep-list samples must train per_kb_cost: {stats:?}"
            );

            // An unsampled deep-list call (`tick = 1`) must bill the learned `per_kb_cost`
            // against `input_bytes_hint` rather than `0` shallow weight.
            let clock_before = TEST_CLOCK_NS.with(std::cell::Cell::get);
            let (_, unsampled_calibrated_reds, _, _) = CoreBifRegistry::call_adaptive(
                phash2_slot,
                &mut env,
                &[b(large_list)],
                Some((1, synthetic_clock_ns)),
            );
            assert_eq!(
                TEST_CLOCK_NS.with(std::cell::Cell::get),
                clock_before,
                "tick = 1 must stay unsampled"
            );
            let traversed_bytes = env.ctx.input_bytes_hint;
            assert!(
                traversed_bytes >= 64 * 1024,
                "deep list must record traversed input bytes: {traversed_bytes}"
            );
            let expected_calibrated_reds =
                compute_adaptive_reds(stats.base_cost, stats.per_kb_cost, traversed_bytes)
                    + env.ctx.extra_reds;
            assert_eq!(unsampled_calibrated_reds, expected_calibrated_reds);
            assert!(
                unsampled_calibrated_reds > unsampled_uncalibrated_reds,
                "learned per_kb_cost must increase unsampled deep-list charge ({unsampled_calibrated_reds} <= {unsampled_uncalibrated_reds})"
            );

            TEST_STEP_NS.with(|s| s.set(300));
            let (_, small_reds, _, _) = CoreBifRegistry::call_adaptive(
                phash2_slot,
                &mut env,
                &[b(small_chain)],
                Some((1, synthetic_clock_ns)),
            );
            TEST_STEP_NS.with(|s| s.set(180_000));
            let (_, large_reds, _, _) = CoreBifRegistry::call_adaptive(
                phash2_slot,
                &mut env,
                &[b(large_chain)],
                Some((2, synthetic_clock_ns)),
            );
            assert!(
                large_reds > small_reds && small_reds >= 1,
                "phash2_chain must scale monotonically (small={small_reds}, large={large_reds})"
            );
        });
        CoreBifRegistry::reset_slot_adaptive_state(phash2_slot);
    }

    impl AdaptiveBifSlot {
        fn snapshot_costs_for_test(&self) -> (u16, u16) {
            Self::unpack_cost(self.packed_cost.load(Ordering::Relaxed))
        }
    }

    #[test]
    fn binary_to_term_impl_enforces_safe_atoms_under_pure_script() {
        use crate::sandbox::{BifVisibilityMask, SandboxSurface};

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(4096, 0);

        // ETF encoding of an unseen atom `"s4a_registry_unseen_atom"`.
        let mut etf = vec![131, 100, 0, 24];
        etf.extend_from_slice(b"s4a_registry_unseen_atom");

        let _ = owner.with_bif_ctx(|ctx| {
            let bin = alloc_binary_raw(&mut ctx.heap, &etf);
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            env.sandbox_surface = SandboxSurface::PureScript;
            env.bif_visibility = BifVisibilityMask::for_surface(SandboxSurface::PureScript);

            let res = super::binary_to_term_impl(&mut env, bin, None);
            assert!(matches!(res.into_result(), Err(BifErr::BadArg)));
        });
        assert!(atoms.lookup("s4a_registry_unseen_atom").is_none());

        let _ = owner.with_bif_ctx(|ctx| {
            let bin = alloc_binary_raw(&mut ctx.heap, &etf);
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            let res = super::binary_to_term_impl(&mut env, bin, None);
            assert!(res.into_result().is_ok());
        });
        assert!(atoms.lookup("s4a_registry_unseen_atom").is_some());
    }

    inventory::submit! {
        CoreBifRegistration {
            module: "test_dev_vis_static",
            function: "pub_to_priv",
            arity: 1,
            base_cost: 1,
            capability: None,
            is_public: true,
            wants_process: false,
            func: cbif_test_extra_reds,
            native_impl: "dreamvm-core-bif::test",
            origin: "unit",
        }
    }

    inventory::submit! {
        CoreBifRegistration {
            module: "test_dev_vis_static",
            function: "priv_to_pub_to_priv",
            arity: 1,
            base_cost: 1,
            capability: None,
            is_public: false,
            wants_process: false,
            func: cbif_test_extra_reds,
            native_impl: "dreamvm-core-bif::test",
            origin: "unit",
        }
    }

    #[test]
    fn adaptive_overrun_count_saturates_and_warning_threshold_exhausts() {
        let slot = AdaptiveBifSlot::new(1, false, true, 0);
        slot.warmup_stage
            .store(WARMUP_STAGE_WARMED, Ordering::Relaxed);
        slot.ewma_cpu_ns.store(2_000_000, Ordering::Relaxed);
        slot.overrun_count.store(u32::MAX, Ordering::Relaxed);
        slot.next_warn_overrun.store(u32::MAX, Ordering::Relaxed);

        let (_, _, counted, first_warn) = slot.record_sample(0, 16, 2_000_000);
        assert!(counted);
        assert_eq!(slot.overrun_count.load(Ordering::Relaxed), u32::MAX);
        assert!(
            first_warn.is_some(),
            "final threshold at u32::MAX must emit once"
        );
        assert_eq!(slot.next_warn_overrun.load(Ordering::Relaxed), 0);

        let (_, _, counted2, second_warn) = slot.record_sample(0, 16, 2_000_000);
        assert!(counted2);
        assert_eq!(slot.overrun_count.load(Ordering::Relaxed), u32::MAX);
        assert!(
            second_warn.is_none(),
            "saturated overrun count must not wrap or repeat warnings"
        );
    }

    #[test]
    fn adaptive_concurrent_base_and_kb_updates_preserve_sibling_component() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        // 1. Deterministic sibling-preservation contract on `merge_packed_cost`.
        let unit = AdaptiveBifSlot::new(10, false, false, 0);
        unit.packed_cost
            .store(AdaptiveBifSlot::pack_cost(10, 22), Ordering::Relaxed);
        assert_eq!(unit.merge_packed_cost(true, 15), (15, 22));
        assert_eq!(unit.snapshot_costs_for_test(), (15, 22));
        assert_eq!(unit.merge_packed_cost(false, 31), (15, 31));
        assert_eq!(unit.snapshot_costs_for_test(), (15, 31));

        // 2. Spin-synchronized concurrent `record_sample` race: pre-seed `ewma_cpu_ns`
        //    and `max_cpu_ns` to `elapsed_ns` so neither thread mutates the cache line
        //    before `packed_cost.load()`, ensuring both threads enter the read-modify-write
        //    window in Shared L1d state. With a non-atomic load-then-store, one thread
        //    clobbers the sibling component back to 30; with `try_update`, both advance
        //    (`base == 48` and `per_kb >= 36`) on every single trial.
        const TRIALS: usize = 8_000;
        const ELAPSED_NS: u64 = 100 * TARGET_NS_PER_RED;
        let slots: Arc<Vec<AdaptiveBifSlot>> = Arc::new(
            (0..TRIALS)
                .map(|_| {
                    let s = AdaptiveBifSlot::new(30, false, false, 0);
                    s.packed_cost
                        .store(AdaptiveBifSlot::pack_cost(30, 30), Ordering::Relaxed);
                    s.warmup_stage.store(WARMUP_STAGE_WARMED, Ordering::Relaxed);
                    s.ewma_cpu_ns.store(ELAPSED_NS, Ordering::Relaxed);
                    s.max_cpu_ns.store(ELAPSED_NS, Ordering::Relaxed);
                    s
                })
                .collect(),
        );
        let t1_at = Arc::new(AtomicUsize::new(0));
        let t2_at = Arc::new(AtomicUsize::new(0));

        let s1 = Arc::clone(&slots);
        let a1 = Arc::clone(&t1_at);
        let b1 = Arc::clone(&t2_at);
        let t1 = std::thread::spawn(move || {
            for (i, slot) in s1.iter().enumerate() {
                let target = i + 1;
                a1.store(target, Ordering::Release);
                while b1.load(Ordering::Acquire) < target {
                    core::hint::spin_loop();
                }
                let _ = slot.record_sample(0, 32, ELAPSED_NS);
            }
        });
        let s2 = Arc::clone(&slots);
        let a2 = Arc::clone(&t1_at);
        let b2 = Arc::clone(&t2_at);
        let t2 = std::thread::spawn(move || {
            for (i, slot) in s2.iter().enumerate() {
                let target = i + 1;
                b2.store(target, Ordering::Release);
                while a2.load(Ordering::Acquire) < target {
                    core::hint::spin_loop();
                }
                let _ = slot.record_sample(0, 1024, ELAPSED_NS);
            }
        });
        t1.join().unwrap();
        t2.join().unwrap();

        for (i, slot) in slots.iter().enumerate() {
            let (base_after, kb_after) = slot.snapshot_costs_for_test();
            assert!(
                base_after == 48 && kb_after >= 36,
                "trial {i}: concurrent base and per-KiB updates clobbered sibling component: ({base_after}, {kb_after})"
            );
        }
    }

    #[test]
    fn static_dev_override_transitions_public_visibility_consistently() {
        let m = "test_dev_vis_static";
        let orig_pub = CoreBifRegistry::resolve_by_names(m, "pub_to_priv", 1)
            .expect("initially public static slot");
        assert!(CoreBifRegistry::public_exports_for_module(m).contains(&("pub_to_priv", 1)));

        // Override static public slot to private.
        let make_priv = CoreBifRegistration {
            module: m,
            function: "pub_to_priv",
            arity: 1,
            base_cost: 1,
            capability: None,
            is_public: false,
            wants_process: false,
            func: cbif_test_extra_reds,
            native_impl: "dreamvm-core-bif::test",
            origin: "unit",
        };
        let slot = CoreBifRegistry::upsert_dev_bif(&make_priv, "vis_test", 1).unwrap();
        assert_eq!(slot, orig_pub);
        assert_eq!(CoreBifRegistry::resolve_by_names(m, "pub_to_priv", 1), None);
        assert_eq!(
            CoreBifRegistry::resolve_nif_stub_by_names(m, "pub_to_priv", 1),
            Some(orig_pub)
        );
        assert!(!CoreBifRegistry::public_exports_for_module(m).contains(&("pub_to_priv", 1)));

        // Override static private slot to public, then back to private.
        assert_eq!(
            CoreBifRegistry::resolve_by_names(m, "priv_to_pub_to_priv", 1),
            None
        );
        let priv_slot = CoreBifRegistry::resolve_nif_stub_by_names(m, "priv_to_pub_to_priv", 1)
            .expect("initially private static slot");
        let make_pub = CoreBifRegistration {
            module: m,
            function: "priv_to_pub_to_priv",
            arity: 1,
            base_cost: 1,
            capability: None,
            is_public: true,
            wants_process: false,
            func: cbif_test_extra_reds,
            native_impl: "dreamvm-core-bif::test",
            origin: "unit",
        };
        assert_eq!(
            CoreBifRegistry::upsert_dev_bif(&make_pub, "vis_test", 2),
            Some(priv_slot)
        );
        assert_eq!(
            CoreBifRegistry::resolve_by_names(m, "priv_to_pub_to_priv", 1),
            Some(priv_slot)
        );
        assert!(
            CoreBifRegistry::public_exports_for_module(m).contains(&("priv_to_pub_to_priv", 1))
        );

        let back_priv = CoreBifRegistration {
            is_public: false,
            ..make_pub
        };
        assert_eq!(
            CoreBifRegistry::upsert_dev_bif(&back_priv, "vis_test", 3),
            Some(priv_slot)
        );
        assert_eq!(
            CoreBifRegistry::resolve_by_names(m, "priv_to_pub_to_priv", 1),
            None
        );
        assert!(
            !CoreBifRegistry::public_exports_for_module(m).contains(&("priv_to_pub_to_priv", 1))
        );
    }

    #[test]
    fn external_slot_metadata_and_stats_require_installed_provider() {
        if EXTERNAL_BIF_PROVIDER.get().is_none() {
            let ext_slot = EXT_PROVIDER_BASE + 7;
            assert_eq!(CoreBifRegistry::slot_mfa(ext_slot), None);
            assert_eq!(CoreBifRegistry::adaptive_stats(ext_slot), None);
            assert!(
                EXT_ADAPTIVE_SLOTS
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&7)
                    .is_none(),
                "provider-absent stats query must not allocate external slot state"
            );
        }
    }
}
