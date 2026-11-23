//! Static-function-pointer `CoreBifRegistry` (`#![forbid(unsafe_code)]`, zero `dyn`)
//! covering hot OTP 29 BIFs across `erlang:*`, `lists:*`, `maps:*`, `binary:*`, and `ets:*`,
//! returning single-register `BifRet<'call>` (`8 B` in `rax`, `ERR_SENTINEL_TAG = 0x7D`).

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, LazyLock, OnceLock};

use dreamvm_core_heap::bigint::from_u64;
use dreamvm_core_heap::binary::{
    alloc_binary_raw, binary_byte_size_raw, binary_part_signed_raw, read_binary,
    read_binary_bytes_any_offset, read_bits_be_u64,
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
use dreamvm_core_heap::hamt::{alloc_hamt_from_pairs, hamt_head_size, map_put_raw};
use dreamvm_core_heap::match_spec::{CompiledMatchSpec, LocalProcess};
use dreamvm_core_heap::persistent_term::CorePersistentTermTable;
use dreamvm_core_heap::region::{HeapErr, TurnRead, compute_flatmap_flags};
use dreamvm_core_heap::term_cmp::{
    collect_map_pairs, map_get_general, map_key_cmp, term_eq_arith, term_eq_exact,
};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, ATOM_UNDEFINED, AtomTable, CLOSURE_FLAG_EXT_FUN,
    EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN,
    HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord,
    SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_TUPLE,
};
use erly_term_hash::{
    BigInteger, BitString, HashError, RecordField, RecordValueOrder, TermSource, TermView,
    make_hash2, phash_range,
};

use crate::stdlib_ext::EXT_STDLIB_BIF_TABLE;
use crate::{BifCtx, BifErr, BifRet, BifVal, bif_element, bif_hd, bif_tl};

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
            bad_culprit: RawWord::nil(),
        }
    }

    #[inline(always)]
    pub fn turn_read<'a>(&'a self) -> TurnRead<'a, 'call> {
        let young_ro = &self.ctx.heap.young[..self.ctx.heap.young_top];
        let old_ro = &*self.ctx.heap.old;
        let lit_ro = self.ctx.heap.lit;
        TurnRead::new([young_ro, old_ro, lit_ro, &[]], self.ctx.heap.bins)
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
    /// Optional construction-time capability tag (`None` for unconditional BIFs).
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
    let base2 = base1 + EXT_STDLIB_BIF_TABLE.len();
    let base3 = base2 + crate::oracle_bifs::ORACLE_STDLIB_BIF_TABLE.len();
    let total = base3 + INVENTORY_CORE_BIFS.len();
    let mut map = HashMap::with_capacity(total);
    for (pos, e) in INVENTORY_CORE_BIFS.iter().enumerate() {
        if (include_private || e.is_public)
            && e.module == "ets"
            && let Ok(ar) = u8::try_from(e.arity)
        {
            map.entry((e.module, e.function, ar)).or_insert(base3 + pos);
        }
    }
    for (pos, e) in CORE_BIF_TABLE.iter().enumerate() {
        map.entry((e.module, e.name, e.arity)).or_insert(pos);
    }
    for (pos, e) in EXT_STDLIB_BIF_TABLE.iter().enumerate() {
        map.entry((e.module, e.name, e.arity))
            .or_insert(base1 + pos);
    }
    for (pos, e) in crate::oracle_bifs::ORACLE_STDLIB_BIF_TABLE
        .iter()
        .enumerate()
    {
        map.entry((e.module, e.name, e.arity))
            .or_insert(base2 + pos);
    }
    for (pos, e) in INVENTORY_CORE_BIFS.iter().enumerate() {
        if (include_private || e.is_public)
            && let Ok(ar) = u8::try_from(e.arity)
        {
            map.entry((e.module, e.function, ar)).or_insert(base3 + pos);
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
    base_cost: u32,
    func: CoreBifFn,
    crate_name: &'static str,
    dylib_gen: u32,
}

#[derive(Default)]
struct DevBifTable {
    slot_overrides: HashMap<usize, DevBifEntry>,
    dynamic_entries: Vec<DevBifEntry>,
    public_index: HashMap<(&'static str, &'static str, u8), usize>,
    all_index: HashMap<(&'static str, &'static str, u8), usize>,
    crate_generations: HashMap<&'static str, u32>,
}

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
            base_cost: reg.base_cost,
            func: reg.func,
            crate_name,
            dylib_gen,
        };
        let static_slot = ALL_CORE_BIF_INDEX
            .get(&(reg.module, reg.function, arity))
            .copied();
        let mut table = DEV_BIF_TABLE.write().unwrap_or_else(|e| e.into_inner());
        table.crate_generations.insert(crate_name, dylib_gen);
        let slot = if let Some(slot) = static_slot {
            table.slot_overrides.insert(slot, entry);
            if reg.is_public {
                table
                    .public_index
                    .insert((reg.module, reg.function, arity), slot);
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

    /// Collects all unique public `(function, arity)` entries registered for `module`.
    pub fn public_exports_for_module(module: &str) -> Vec<(&'static str, u8)> {
        let mut out = Vec::new();
        for e in CORE_BIF_TABLE
            .iter()
            .chain(EXT_STDLIB_BIF_TABLE.iter())
            .chain(crate::oracle_bifs::ORACLE_STDLIB_BIF_TABLE.iter())
        {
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
            for e in table
                .slot_overrides
                .values()
                .chain(table.dynamic_entries.iter())
            {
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

    /// Calls the BIF in `slot`.
    ///
    /// Linked `#[bif]` registrations and the external provider run behind a panic
    /// boundary: a panic raises `error:rust_panic` in the caller and the VM
    /// survives. A registration's declared `base_cost` is the reductions it
    /// charges, which the interpreter collects with [`take_extra_reductions`].
    #[inline(always)]
    pub fn call<'ctx, 'call, 'vm>(
        slot: usize,
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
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
                    reset_bif_call_meta(0);
                    return BifRet::err(BifErr::BadArg);
                };
                reset_bif_call_meta(dev_entry.base_cost.saturating_sub(1));
                return call_isolated(env, |env| (dev_entry.func)(env, args));
            }
            let override_opt = {
                let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
                table.slot_overrides.get(&slot).copied()
            };
            if let Some(dev_entry) = override_opt {
                reset_bif_call_meta(dev_entry.base_cost.saturating_sub(1));
                return call_isolated(env, |env| (dev_entry.func)(env, args));
            }
        }
        if slot >= EXT_PROVIDER_BASE {
            reset_bif_call_meta(0);
            let Some(ext) = EXTERNAL_BIF_PROVIDER.get() else {
                return BifRet::err(BifErr::BadArg);
            };
            let ext_slot = (slot - EXT_PROVIDER_BASE) as u32;
            return call_isolated(env, |env| (ext.call)(ext_slot, env, args));
        }
        if let Some(entry) = CORE_BIF_TABLE.get(slot) {
            reset_bif_call_meta(0);
            return (entry.func)(env, args);
        }
        let ext_idx = slot - CORE_BIF_TABLE.len();
        if let Some(ext_entry) = EXT_STDLIB_BIF_TABLE.get(ext_idx) {
            reset_bif_call_meta(0);
            return (ext_entry.func)(env, args);
        }
        let ora_idx = ext_idx - EXT_STDLIB_BIF_TABLE.len();
        if let Some(ora_entry) = crate::oracle_bifs::ORACLE_STDLIB_BIF_TABLE.get(ora_idx) {
            reset_bif_call_meta(0);
            return (ora_entry.func)(env, args);
        }
        let inv_idx = ora_idx - crate::oracle_bifs::ORACLE_STDLIB_BIF_TABLE.len();
        let Some(inv_entry) = INVENTORY_CORE_BIFS.get(inv_idx) else {
            reset_bif_call_meta(0);
            return BifRet::err(BifErr::BadArg);
        };
        reset_bif_call_meta(inv_entry.base_cost.saturating_sub(1));
        call_isolated(env, |env| (inv_entry.func)(env, args))
    }
}

thread_local! {
    /// Combined `(extra_reductions, error_cause)` metadata for the BIF call in flight.
    /// Accessed via `.with(...)` inside `dreamvm-core-bif` to avoid `LocalKey::set`'s
    /// non-inlined `initialize_with` wrapper on hot BIF loops.
    static BIF_CALL_META: core::cell::Cell<(u32, Option<&'static str>)> =
        const { core::cell::Cell::new((0, None)) };
}

#[inline]
fn reset_bif_call_meta(extra_reductions: u32) {
    BIF_CALL_META.with(|c| c.set((extra_reductions, None)));
}

/// Clears any in-flight extra reductions and `error_info` cause in thread-local metadata
/// before non-registry BIF or inline JIT helper paths run.
#[inline]
pub fn clear_bif_call_meta() {
    reset_bif_call_meta(0);
}

/// Sets the `cause` the BIF call in flight reports in its `error_info` when it
/// fails, as an ERTS BIF sets `fvalue` with `EXF_HAS_EXT_INFO` (for example
/// `EXI_ID` in `erl_db.c`).
#[inline]
pub fn set_error_cause(cause: &'static str) {
    BIF_CALL_META.with(|c| {
        let (reds, _) = c.get();
        c.set((reds, Some(cause)));
    });
}

/// Returns, and clears, the cause the failing BIF call just set.
#[inline]
pub fn take_error_cause() -> Option<&'static str> {
    BIF_CALL_META.with(|c| {
        let (reds, cause) = c.get();
        if cause.is_some() {
            c.set((reds, None));
        }
        cause
    })
}

/// Sets the total reductions the BIF call in flight charges its caller, as OTP's
/// `BUMP_REDS`. A call always costs at least one, so `0` and `1` are the same.
#[inline]
pub fn charge_reductions(total: u32) {
    BIF_CALL_META.with(|c| {
        let (_, cause) = c.get();
        c.set((total.saturating_sub(1), cause));
    });
}

/// Returns, and clears, the reductions beyond the first that the BIF call just
/// made charges. The caller subtracts them together with the call's own one.
#[inline]
pub fn take_extra_reductions() -> u32 {
    BIF_CALL_META.with(|c| {
        let (reds, cause) = c.get();
        if reds != 0 {
            c.set((0, cause));
        }
        reds
    })
}

/// The size `len(argN)` names in a `#[bif(cost = "...")]` expression: a list's cons
/// cells, a binary's bytes, a tuple's arity, a map's pairs, and `1` for any other
/// term, so an unexpected argument costs a base unit instead of failing the call.
pub fn cost_len(heap: &dreamvm_core_heap::HeapMut<'_>, word: RawWord) -> u32 {
    let clamp = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    if word.0 == EMPTY_TUPLE_RAW {
        return 0;
    }
    if word.is_nil() {
        return 0;
    }
    if (word.0 & TAG_MASK) == TAG_CONS {
        let mut cells = 0usize;
        let mut cur = word;
        while (cur.0 & TAG_MASK) == TAG_CONS {
            let Some(next) = heap
                .object_tail(cur, TAG_CONS)
                .and_then(|pair| pair.get(1).copied())
            else {
                break;
            };
            cells += 1;
            cur = next;
        }
        return clamp(cells);
    }
    if let Some(tail) = heap.object_tail(word, TAG_TUPLE)
        && let Some(hdr) = tail.first().map(|w| w.0)
        && (hdr & HDR_SUBTAG_MASK) == HDR_TUPLE
    {
        return clamp(RawWord::header_payload(hdr));
    }
    let Some(tail) = heap.object_tail(word, TAG_BOXED) else {
        return 1;
    };
    let Some(hdr) = tail.first().map(|w| w.0) else {
        return 1;
    };
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => binary_byte_size_raw(heap, word)
            .ok()
            .and_then(|size| size.as_small())
            .map_or(1, |size| clamp(size.max(0) as usize)),
        HDR_FLATMAP => clamp(RawWord::header_payload(hdr)),
        HDR_HAMT_NODE => clamp(hamt_head_size(tail).unwrap_or(0)),
        _ => 1,
    }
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
            reset_bif_call_meta(0);
            // A payload whose own drop panics must not unwind from here.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)));
            bif_panicked(env.atoms)
        }
    }
}

#[cold]
#[inline(never)]
fn bif_panicked<'call>(atoms: &AtomTable) -> BifRet<'call> {
    crate::compat_v1_shim::raise_cold_raw(
        crate::compat_v1_shim::ExcClass::Error,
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
    let res = env.atoms.with_read_slice(|atom_slice| {
        let src = MicroCoreHashSource {
            read: &read,
            atoms: atom_slice,
            funs: env.atoms.fun_table(),
            root: args[0].raw(),
        };
        phash_range(&src, range as u64)
    });
    match res {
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
    let res = env.atoms.with_read_slice(|atom_slice| {
        let src = MicroCoreHashSource {
            read: &read,
            atoms: atom_slice,
            funs: env.atoms.fun_table(),
            root: term,
        };
        make_hash2(&src)
    });
    match res {
        Ok(outcome) => {
            let h = (outcome.hash as u64) % (range as u64);
            let bin_bytes = if outcome.nodes <= 1 && term.tag() == TAG_BOXED {
                read_binary(&read, read.brand(term)).map_or(0, |v| v.as_slice().len() as u32)
            } else {
                0
            };
            let extra = (outcome.nodes >> 6).saturating_add(bin_bytes >> 10);
            if extra > 0 {
                charge_reductions(1u32.saturating_add(extra));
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
    // OTP returns a bitstring of whole bytes itself, at any bit offset.
    if crate::yielding_iodata::is_whole_byte_bitstring(&env.ctx.heap, root) {
        return BifRet::ok(args[0]);
    }
    if !root.is_nil() && root.tag() != TAG_CONS {
        return BifRet::err(BifErr::BadArg);
    }
    crate::yielding_iodata::list_to_binary(env.ctx, root)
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
    crate::yielding_lists::reverse(env.ctx, list, tail)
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
        if term_eq_exact(&read, needle, h.raw()) {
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
        map_get_general(&read, map, key, None)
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
        map_get_general(&read, map, key, None)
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
        map_get_general(&read, map, key, None)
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
        map_get_general(&read, map, key, None)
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
        return BifRet::from_heap_result(map_put_raw(&mut env.ctx.heap, map, key, val));
    }
    if !key.is_direct_ptr() {
        let all_imm = {
            let read = env.turn_read();
            collect_map_pairs(&read, map)
                .iter()
                .all(|(k, _)| !k.is_direct_ptr())
        };
        if all_imm {
            return BifRet::from_heap_result(map_put_raw(&mut env.ctx.heap, map, key, val));
        }
    }
    let (pairs, replaced) = {
        let read = env.turn_read();
        let mut pairs = collect_map_pairs(&read, map);
        if let Some(pos) = pairs
            .iter()
            .position(|(k, _)| term_eq_exact(&read, *k, key))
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
        return match dreamvm_core_heap::hamt::hamt_remove_raw(&mut env.ctx.heap, map, key) {
            Ok(Some(new_map)) => BifRet::ok(BifVal::from_raw_unchecked_call(new_map)),
            Ok(None) => BifRet::ok(args[1]),
            Err(e) => BifRet::from_heap_result(Err(e)),
        };
    }
    let removed = {
        let read = env.turn_read();
        let mut pairs = collect_map_pairs(&read, map);
        let orig_len = pairs.len();
        pairs.retain(|(k, _)| !term_eq_exact(&read, *k, key));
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
    if crate::yielding_maps::merge_builds_in_slices(&env.ctx.heap, m1, m2) {
        return crate::yielding_maps::Merge::start(env.ctx, m1, m2);
    }
    let merged = {
        let read = env.turn_read();
        let mut p1 = collect_map_pairs(&read, m1);
        let p2 = collect_map_pairs(&read, m2);
        for (k2, v2) in p2 {
            if let Some(pos) = p1.iter().position(|(k1, _)| term_eq_exact(&read, *k1, k2)) {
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
        let map = alloc_hamt_from_pairs(&mut env.ctx.heap, pairs);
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
                charge_reductions(1u32.saturating_add(extra));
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
            let mut zenc =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(lvl));
            if zenc.write_all(body).is_err() {
                return BifRet::err(BifErr::BadArg);
            }
            let Ok(zbytes) = zenc.finish() else {
                return BifRet::err(BifErr::BadArg);
            };
            if 5 + zbytes.len() < body.len() {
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

    let bin = alloc_binary_raw(&mut env.ctx.heap, &final_bytes);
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
        let mut zdec = flate2::read::ZlibDecoder::new(&bytes[6..]);
        let mut inflated = Vec::with_capacity(1 + uncomp_len.min(65_536));
        inflated.push(ETF_VERSION_MAGIC);
        if zdec
            .by_ref()
            .take((uncomp_len as u64).saturating_add(1))
            .read_to_end(&mut inflated)
            .is_err()
            || inflated.len() != 1 + uncomp_len
        {
            return BifRet::err(BifErr::BadArg);
        }
        let inner_used = 6 + (zdec.total_in() as usize);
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

// ============================================================================
// `erly-term-hash::TermSource` Adapter Over `TurnRead` (`erlang:phash2/1,2`)
// ============================================================================

struct MicroCoreHashSource<'a, 'turn> {
    read: &'a TurnRead<'a, 'turn>,
    atoms: &'a [String],
    /// Each generation's fun entries, which a local fun's hash reads.
    funs: Option<&'a dreamvm_core_word::FunIdentityTable>,
    root: RawWord,
}

impl<'a> MicroCoreHashSource<'a, '_> {
    fn atom_bytes(&self, atom_id: u32) -> Result<&'a [u8], HashError> {
        self.atoms
            .get(atom_id as usize)
            .map(|name| name.as_bytes())
            .ok_or(HashError::InvalidSource {
                detail: "unknown atom id",
            })
    }
}

impl<'a, 'turn> TermSource<'a> for MicroCoreHashSource<'a, 'turn> {
    type Node = RawWord;

    fn root(&'a self) -> Self::Node {
        self.root
    }

    fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
        if let Some(i) = node.as_small() {
            return Ok(TermView::Integer(i));
        }
        if node.is_nil() {
            return Ok(TermView::Nil);
        }
        if node.0 == EMPTY_TUPLE_RAW {
            return Ok(TermView::Tuple { arity: 0 });
        }
        if let Some(atom_id) = node.as_atom() {
            return Ok(TermView::Atom(self.atom_bytes(atom_id)?));
        }
        if let Some((_, _, local_id)) = node.as_pid() {
            return Ok(TermView::Pid(local_id));
        }
        if let Some(number) = node.as_port_number() {
            return Ok(TermView::Port(number));
        }
        if node.tag() == TAG_CONS {
            let (h, t) = self
                .read
                .as_cons(self.read.brand(node))
                .ok_or(HashError::InvalidSource { detail: "bad cons" })?;
            return Ok(TermView::Cons {
                head: h.raw(),
                tail: t.raw(),
            });
        }
        if node.tag() == TAG_TUPLE {
            let hdr = self
                .read
                .space_slice(node.0)
                .get(node.ptr_index())
                .ok_or(HashError::InvalidSource {
                    detail: "bad tuple",
                })?
                .0;
            return Ok(TermView::Tuple {
                arity: RawWord::header_payload(hdr),
            });
        }
        if node.tag() == TAG_BOXED {
            let s = self.read.space_slice(node.0);
            let idx = node.ptr_index();
            let hdr = s
                .get(idx)
                .ok_or(HashError::InvalidSource {
                    detail: "bad boxed",
                })?
                .0;
            match hdr & HDR_SUBTAG_MASK {
                HDR_FLOAT => {
                    let bits = s
                        .get(idx + 1)
                        .ok_or(HashError::InvalidSource {
                            detail: "bad float",
                        })?
                        .0;
                    return Ok(TermView::Float(f64::from_bits(bits)));
                }
                HDR_BIG_INT => {
                    let limb_count = RawWord::header_payload(hdr);
                    let limbs =
                        s.get(idx + 1..idx + 1 + limb_count)
                            .ok_or(HashError::InvalidSource {
                                detail: "bad bigint",
                            })?;
                    let mut mag_bytes = Vec::with_capacity(limb_count * 8);
                    for w in limbs {
                        mag_bytes.extend_from_slice(&w.0.to_le_bytes());
                    }
                    return Ok(TermView::BigInteger(BigInteger {
                        negative: RawWord::big_int_is_negative(hdr),
                        magnitude_le: Cow::Owned(mag_bytes),
                    }));
                }
                // `make_hash2` hashes a reference by its first reference number and
                // a pid or port by its number, on this node or another.
                HDR_LOCAL_REF | dreamvm_core_word::HDR_COLD_HANDLE => {
                    let word1 = s
                        .get(idx + 1)
                        .ok_or(HashError::InvalidSource { detail: "bad ref" })?
                        .0;
                    let [first, _, _] =
                        dreamvm_core_heap::etf_wire::local_ref_wire_numbers(hdr, word1);
                    return Ok(TermView::Reference(first));
                }
                dreamvm_core_word::HDR_EXTERNAL_ID => {
                    let tail = s.get(idx..).ok_or(HashError::InvalidSource {
                        detail: "bad external identity",
                    })?;
                    if let Some((_, ids, _)) =
                        dreamvm_core_word::erly_bridge::external_ref_parts(tail)
                    {
                        return Ok(TermView::Reference(ids[0]));
                    }
                    let word1 = tail.get(1).ok_or(HashError::InvalidSource {
                        detail: "bad external identity",
                    })?;
                    match dreamvm_core_word::HeaderWord(hdr).flags() & 0b11 {
                        0 => return Ok(TermView::Pid(word1.0 as u32)),
                        1 => return Ok(TermView::Port(word1.0)),
                        _ => {}
                    }
                }
                HDR_FLATMAP | HDR_HAMT_NODE => {
                    let pairs = collect_map_pairs(self.read, node);
                    return Ok(TermView::Map { size: pairs.len() });
                }
                HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => {
                    if let Some(bv) = read_binary(self.read, self.read.brand(node)) {
                        let bytes = bv.as_slice().to_vec();
                        let bit_len = bytes.len() * 8;
                        return Ok(TermView::BitString(BitString {
                            bytes: Cow::Owned(bytes),
                            bit_len,
                        }));
                    }
                    // Unaligned or sub-byte bitstring: pack MSB-first into `BitString`.
                    let (bytes_w, rem_bits) = if (hdr & HDR_SUBTAG_MASK) == HDR_SUB_BIN {
                        let b = s.get(idx + 3).map(|w| w.0 as usize).unwrap_or(0);
                        let (r, _) = RawWord::sub_bin_rem_bits(hdr);
                        (b, r as usize)
                    } else {
                        (RawWord::header_payload(hdr), 0)
                    };
                    let total_bits = bytes_w * 8 + rem_bits;
                    let mut packed = Vec::with_capacity(total_bits.div_ceil(8));
                    let mut pos = 0usize;
                    while pos < total_bits {
                        let chunk = (total_bits - pos).min(8);
                        let v = read_bits_be_u64(self.read, self.read.brand(node), pos, chunk)
                            .ok_or(HashError::InvalidSource {
                                detail: "bad bitstring",
                            })?;
                        packed.push((v as u8) << (8 - chunk));
                        pos += chunk;
                    }
                    return Ok(TermView::BitString(BitString {
                        bytes: Cow::Owned(packed),
                        bit_len: total_bits,
                    }));
                }
                HDR_CLOSURE => {
                    let flags = ((hdr >> 7) & 0xFF) as u8;
                    let packed = s.get(idx + 1).map(|w| w.0).unwrap_or(0);
                    if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
                        let m_id = (packed >> 32) as usize;
                        let f_id = (packed as u32) as usize;
                        let arity = s.get(idx + 2).and_then(|w| w.as_small()).unwrap_or(0) as u32;
                        let m = self.atoms.get(m_id).map(|s| s.as_bytes()).unwrap_or(b"");
                        let f = self.atoms.get(f_id).map(|s| s.as_bytes()).unwrap_or(b"");
                        return Ok(TermView::ExternalFun {
                            module: m,
                            function: f,
                            arity,
                        });
                    }
                    // `make_hash2` hashes a local fun's entry: its module, index and
                    // `old_uniq` (`erl_term_hashing.c`).
                    let entry = dreamvm_core_word::local_fun_entry(&s[idx..], self.funs).ok_or(
                        HashError::InvalidSource {
                            detail: "unknown fun entry",
                        },
                    )?;
                    return Ok(TermView::LocalFun {
                        module: self.atom_bytes(entry.module_atom)?,
                        index: entry.index as u32,
                        old_uniq: entry.old_uniq.unwrap_or(0) as u32,
                        env_len: entry.env_len,
                    });
                }
                HDR_NATIVE_REC => {
                    let packed = s
                        .get(idx + 1)
                        .ok_or(HashError::InvalidSource {
                            detail: "bad native record",
                        })?
                        .0;
                    return Ok(TermView::NativeRecord {
                        module: self.atom_bytes((packed >> 32) as u32)?,
                        name: self.atom_bytes(packed as u32)?,
                        exported: RawWord::native_rec_is_exported(hdr),
                        field_count: RawWord::header_payload(hdr),
                        // Field values sit in definition order beside the
                        // field-name atoms, whose ids are VM atom-table indexes.
                        value_order: RecordValueOrder::AtomTableIndex,
                    });
                }
                _ => {}
            }
        }
        Err(HashError::UnsupportedTerm { kind: "internal" })
    }

    fn record_field(
        &'a self,
        node: Self::Node,
        index: usize,
    ) -> Option<RecordField<'a, Self::Node>> {
        let record = self.read.space_slice(node.0).get(node.ptr_index()..)?;
        let keys = *record.get(2)?;
        let value = *record.get(3 + index)?;
        let atom_id = self
            .read
            .tuple_element_1based(self.read.brand(keys), index + 1)?
            .raw()
            .as_atom()?;
        Some(RecordField {
            name: self.atom_bytes(atom_id).ok()?,
            atom_table_index: Some(atom_id),
            value,
        })
    }

    fn tuple_element(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        self.read
            .tuple_element_1based(self.read.brand(node), index + 1)
            .map(|bw| bw.raw())
    }

    fn for_each_map_pair<F>(
        &'a self,
        node: Self::Node,
        _size: usize,
        mut visit: F,
    ) -> Result<(), HashError>
    where
        F: FnMut(Self::Node, Self::Node),
    {
        let pairs = collect_map_pairs(self.read, node);
        for (k, v) in pairs.into_iter().rev() {
            visit(k, v);
        }
        Ok(())
    }

    fn fun_environment(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        let words = self.read.space_slice(node.0).get(node.ptr_index()..)?;
        let entry = dreamvm_core_word::local_fun_entry(words, self.funs)?;
        words.get(entry.env_start + index).copied()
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
