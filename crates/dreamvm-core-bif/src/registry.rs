//! Static-function-pointer `CoreBifRegistry` (`#![forbid(unsafe_code)]`, zero `dyn`)
//! covering hot OTP 29 BIFs across `erlang:*`, `lists:*`, `maps:*`, and `binary:*`,
//! returning single-register `BifRet<'call>` (a transparent `8 B` value, `ERR_SENTINEL_TAG = 0x7D`).

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, OnceLock};

use crate::extensions::VmExtensions;
use crate::sandbox::{BifVisibilityMask, SandboxSurface, TRUSTED_BIF_VISIBILITY_MASK};
use crate::{BIF_RAW, BifCtx, BifErr, BifRet, BifVal, bif_element, bif_hd, bif_tl};
use dreamvm_core_heap::binary::{
    alloc_binary_raw, binary_byte_size_raw, binary_part_signed_raw, read_binary,
    read_binary_bytes_any_offset,
};
use dreamvm_core_heap::bs_create::MAX_BS_CREATE_BYTES;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_keys, alloc_flatmap_sharing_keys,
    alloc_flatmap_with_descriptor_raw,
};
use dreamvm_core_heap::hamt::{
    alloc_hamt_from_pairs, hamt_head_size, hamt_remove_raw, map_put_raw,
};
use dreamvm_core_heap::persistent_term::CorePersistentTermTable;
use dreamvm_core_heap::region::{TurnRead, compute_flatmap_flags};
use dreamvm_core_heap::term_cmp::{
    collect_map_pairs, map_get_general, map_key_cmp, term_eq_arith, term_eq_exact,
};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, AtomTable, CLOSURE_FLAG_EXT_FUN, EMPTY_TUPLE_RAW,
    HDR_FLATMAP, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_REFC_BIN, HDR_SUB_BIN,
    HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};

static FALLBACK_ETS: LazyLock<EtsRegistry> = LazyLock::new(EtsRegistry::new);
static FALLBACK_RESOURCES: LazyLock<SharedColdResourceTable> =
    LazyLock::new(SharedColdResourceTable::new);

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

/// Execution environment passed to every static `CoreBifFn` entry in `CoreBifRegistry`.
pub struct CoreBifEnv<'ctx, 'call, 'vm> {
    pub ctx: &'ctx mut BifCtx<'call>,
    /// Stashes the offending map or key for a fast `badmap` or `badkey` return.
    pub bad_culprit: RawWord,
    pub meta: CoreBifMeta<'vm>,
}

/// Per-call VM metadata, separate from the caller's mutable heap and error slot.
pub struct CoreBifMeta<'vm> {
    /// Host callback so a reloaded leaf uses the scheduler's cold outcome slot.
    #[doc(hidden)]
    pub raise_term: for<'call> fn(crate::yielding::ExcClass, BifVal<'call>) -> BifRet<'call>,
    pub self_pid: RawWord,
    pub atoms: &'vm AtomTable,
    pub ets: &'vm EtsRegistry,
    pub resources: &'vm SharedColdResourceTable,
    /// The VM's `persistent_term` table, which stores its bindings in the literal
    /// pool the caller's heap reads. Every VM's environment carries it; only an
    /// environment built outside a VM, such as [`CoreBifEnv::with_defaults`] in a test
    /// harness, has none, and the `persistent_term` functions then raise
    /// `error(notsup)`.
    pub persistent_terms: Option<&'vm CorePersistentTermTable>,
    /// Per-VM lazily initialized compiled regex program cache slot (borrowed
    /// directly from `CodeServerShared` with zero per-call refcount traffic).
    pub regex_cache: Option<&'vm std::sync::OnceLock<Arc<dyn core::any::Any + Send + Sync>>>,
    /// The VM's typed Rust values. `None` outside a VM and in a reloaded library; read
    /// them with [`CoreBifEnv::try_extension`].
    pub extensions: Option<&'vm VmExtensions>,
    /// Whether the call runs in a library that `dreamvm dev` reloaded.
    pub is_dev_leaf: bool,
    /// The VM's scheduler count (OTP `erts_no_schedulers`).
    pub schedulers: usize,
    /// Active capability surface for the VM instance.
    pub sandbox_surface: SandboxSurface,
    /// Per-VM `128 B` `CoreBifRegistry` visibility bitmap.
    pub bif_visibility: &'vm BifVisibilityMask,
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
            bad_culprit: RawWord::nil(),
            meta: CoreBifMeta {
                raise_term: crate::yielding::raise_bif_term,
                self_pid,
                atoms,
                ets,
                resources: fallback_resource_table(),
                persistent_terms: None,
                regex_cache: None,
                extensions: None,
                is_dev_leaf: false,
                schedulers: 1,
                sandbox_surface: SandboxSurface::TrustedNode,
                bif_visibility: &TRUSTED_BIF_VISIBILITY_MASK,
            },
        }
    }

    /// A reader for every term this call can name, including one that spilled to overflow
    /// and a literal newer than the scope's snapshot.
    #[inline(always)]
    pub fn turn_read<'a>(&'a self) -> TurnRead<'a, 'call> {
        self.ctx.heap.turn_read()
    }

    /// Returns the calling actor's live remaining reduction budget for the current turn.
    #[inline(always)]
    #[must_use]
    pub fn reductions_remaining(&self) -> u32 {
        self.ctx.reductions_remaining
    }

    /// Returns `true` when this dispatch site can trap or park the calling actor
    /// (`false` inside unsynchronized JIT fast-BIF probes).
    #[inline(always)]
    #[must_use]
    pub fn can_park(&self) -> bool {
        self.ctx.can_park
    }

    /// Whether this call may trap to a reentrant function: the caller's nested native calls
    /// leave room for one more. Only the synchronized call path knows, so it is `false`
    /// everywhere else, and a function that asks needs a [`CoreBifParksCaller`] mark.
    #[inline(always)]
    #[must_use]
    pub fn can_suspend_reentrant(&self) -> bool {
        self.ctx.can_suspend_reentrant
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

/// Zero-`dyn` static BIF function pointer returning single-register `BifRet<'call>`.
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

/// Execution model for a same-pid BEAM-reentrant `#[bif]` registration.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum ReentrantBifSchedule {
    /// Polled as a `Future` on the caller's scheduler shard (`&mut BifAsyncCtx<'_>`).
    Async = 0,
    /// Synchronous OS-thread-pinned coroutine on the caller's shard (`&mut BifFiberCtx<'_>`).
    Fiber = 1,
    /// Dedicated OS worker thread guarded by the thread-tier pool (`&mut BifThreadCtx<'_>`).
    Thread = 2,
}

impl ReentrantBifSchedule {
    /// Decodes a `u8` discriminant into [`ReentrantBifSchedule`].
    #[inline]
    #[must_use]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Async),
            1 => Some(Self::Fiber),
            2 => Some(Self::Thread),
            _ => None,
        }
    }
}

/// Type-erased, decoded reentrant invocation ready to be committed into a `ReadyHome`.
pub type PreparedReentrantBox = Box<dyn core::any::Any + Send>;

/// Successful result of the one-shot reentrant BIF start.
pub enum ReentrantStartOutcome {
    /// Park the caller and run the prepared async, fiber, or thread task.
    Parked(PreparedReentrantBox),
    /// Return a term encoded on the caller's heap without parking or building a task.
    SyncReady(RawWord),
}

/// Error returned by a one-shot [`ReentrantStartFn`] argument decode.
#[derive(Debug)]
pub enum ReentrantStartErr {
    /// Fast BIF error sentinel (`badarg`, `system_limit`, etc.).
    Fast(BifErr),
    /// Caught Rust panic during argument decode (`{rust_panic, MsgBin}` formatted by caller).
    Panicked(String),
}

/// One-shot argument decoder and synchronous return or task builder invoked after admission checks pass
/// and never replayed under provisional-quota GC retry.
///
/// Arguments: `(env, args, caller_pid, dylib_gen, dev_entry_id)`.
pub type ReentrantStartFn =
    for<'ctx, 'call, 'vm> fn(
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
        caller_pid: RawWord,
        dylib_gen: u32,
        dev_entry_id: u64,
    ) -> Result<ReentrantStartOutcome, ReentrantStartErr>;

/// Metadata for a same-pid BEAM-reentrant `#[bif]` function.
#[derive(Clone, Copy)]
pub struct ReentrantBifEntry {
    /// Execution model (`Async`, `Fiber`, or `Thread`).
    pub schedule: ReentrantBifSchedule,
    /// One-shot argument decoder that returns a value or prepares a task.
    pub start: ReentrantStartFn,
    /// Optional `error_info` companion module name (`None` by default).
    pub error_info_module: Option<&'static str>,
    /// Opaque host token (`0` for static registrations; monotonic id for `dreamvm dev` entries).
    pub dev_entry_id: u64,
}

/// Link-time `inventory` descriptor for direct v2 and compat-v1 `#[bif]` functions
/// returning single-register `BifRet<'call>` (`8 B`).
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
    /// Same-pid BEAM-reentrant execution metadata (`None` for lexical and dirty BIFs).
    pub reentrant: Option<ReentrantBifEntry>,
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

/// Marks a native function whose body can start a job off the scheduler and
/// park its caller. Starting the job changes state before the function traps
/// to its park, so it runs only through synchronized dispatch, never through
/// a fast probe that may discard the trap and run the body again.
#[derive(Clone, Copy)]
pub struct CoreBifParksCaller {
    /// BEAM module name.
    pub module: &'static str,
    /// BEAM function name.
    pub function: &'static str,
    /// BEAM arity.
    pub arity: u8,
}

inventory::collect!(CoreBifParksCaller);

/// Marks a reentrant function that only finishes a call the sandbox already admitted: a native
/// function traps to it, and it refuses a caller without such a call. It runs where
/// [`SandboxPolicy::allow_reentrant_bifs`](crate::SandboxPolicy::allow_reentrant_bifs) is off,
/// so never mark one that does anything for other callers.
#[derive(Clone, Copy)]
pub struct CoreBifContinuation {
    /// BEAM module name.
    pub module: &'static str,
    /// BEAM function name.
    pub function: &'static str,
    /// BEAM arity.
    pub arity: u8,
}

inventory::collect!(CoreBifContinuation);

const PARKING_BITSET_WORDS: usize = 16;
const PARKING_BITSET_SLOTS: usize = PARKING_BITSET_WORDS * 64;

static PARKING_SLOTS_READY: AtomicBool = AtomicBool::new(false);
static PARKING_SLOTS_BITS: [AtomicU64; PARKING_BITSET_WORDS] =
    [const { AtomicU64::new(0) }; PARKING_BITSET_WORDS];

/// Per static slot: whether a [`CoreBifParksCaller`] names it or it is registered as reentrant.
static PARKING_SLOTS: LazyLock<Box<[bool]>> = LazyLock::new(|| {
    let mut parks = vec![false; CoreBifRegistry::static_slot_count()].into_boxed_slice();
    for mark in inventory::iter::<CoreBifParksCaller> {
        for slot in CoreBifRegistry::matching_static_slots(mark.module, mark.function, mark.arity) {
            parks[slot] = true;
            if slot < PARKING_BITSET_SLOTS {
                PARKING_SLOTS_BITS[slot >> 6].fetch_or(1u64 << (slot & 63), Ordering::Relaxed);
            }
        }
    }
    let inv_base = CORE_BIF_TABLE.len() + CONTRIB_CORE_BIFS.len();
    for (pos, inv) in INVENTORY_CORE_BIFS.iter().enumerate() {
        if inv.reentrant.is_some() {
            let slot = inv_base + pos;
            parks[slot] = true;
            if slot < PARKING_BITSET_SLOTS {
                PARKING_SLOTS_BITS[slot >> 6].fetch_or(1u64 << (slot & 63), Ordering::Relaxed);
            }
        }
    }
    PARKING_SLOTS_READY.store(true, Ordering::Release);
    parks
});

#[cold]
#[inline(never)]
fn parks_caller_slow(slot: usize) -> bool {
    if slot >= DEV_DYNAMIC_BIF_BASE {
        return true;
    }
    PARKING_SLOTS.get(slot).copied().unwrap_or(false)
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
    CoreBifEntry {
        module: "erlang",
        name: "++",
        arity: 2,
        func: cbif_erlang_plusplus,
    },
];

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

/// Slot base reserved for dynamically added `dreamvm dev` `#[bif]` / `#[rustler::nif]` entries
/// (`ADR 0066`). Kept above every static table slot.
const DEV_DYNAMIC_BIF_BASE: usize = 1 << 22;

#[derive(Clone, Copy)]
struct DevBifEntry {
    module: &'static str,
    function: &'static str,
    arity: u8,
    is_public: bool,
    base_cost: u16,
    func: CoreBifFn,
    reentrant: Option<ReentrantBifEntry>,
    crate_name: &'static str,
    dylib_gen: u32,
    /// A later generation of `crate_name` no longer registers this row: it
    /// resolves no more, and a call cached before declines to the module's
    /// Erlang definition.
    retired: bool,
    /// A loaded module's function entry calls this row in place of its
    /// Erlang definition, so the row cannot be retired.
    replaces_loaded_code: bool,
}

/// Generation-consistent snapshot of a single resolved [`CoreBifRegistry`] slot.
///
/// Static slots require zero locks (`adaptive: None`, `dylib_gen: 0`).
/// Dynamic `dreamvm dev` slots are read once under `DEV_BIF_TABLE.read()` so
/// `is_public`, `dylib_gen`, `func`, `reentrant`, and `adaptive` come from one generation.
#[derive(Clone)]
pub struct CoreBifRowSnapshot {
    pub module: &'static str,
    pub function: &'static str,
    pub arity: u8,
    pub is_public: bool,
    pub base_cost: u16,
    pub dylib_gen: u32,
    pub func: CoreBifFn,
    pub reentrant: Option<ReentrantBifEntry>,
    pub adaptive: Option<Arc<AdaptiveBifSlot>>,
}

impl CoreBifRowSnapshot {
    /// Whether this statically linked row carries a [`CoreBifContinuation`] mark.
    #[must_use]
    pub fn inherits_caller_admission(&self) -> bool {
        self.dylib_gen == 0
            && inventory::iter::<CoreBifContinuation>
                .into_iter()
                .any(|mark| {
                    (mark.module, mark.function, mark.arity)
                        == (self.module, self.function, self.arity)
                })
    }
}

#[derive(Default)]
struct DevBifTable {
    dynamic_entries: Vec<DevBifEntry>,
    dynamic_adaptive: Vec<Arc<AdaptiveBifSlot>>,
    public_index: HashMap<(&'static str, &'static str, u8), usize>,
    all_index: HashMap<(&'static str, &'static str, u8), usize>,
    crate_generations: HashMap<&'static str, u32>,
}

/// Target hardware CPU nanoseconds corresponding to one BEAM reduction (`~0.6 ms` per `4,000` reds).
pub const TARGET_NS_PER_RED: u64 = 150;
/// Turn length (`2 ms`) past which a real-time scheduler records a slice overrun; the
/// overrun feeds fairness warnings and is never billed as reductions.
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

    #[allow(clippy::too_many_arguments)]
    fn maybe_latch_warning(
        &self,
        slot: usize,
        mfa_override: Option<(&'static str, &'static str, u8)>,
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
        let mfa = mfa_override
            .or_else(|| CoreBifRegistry::slot_mfa(slot))
            .unwrap_or(("<unknown>", "<unknown>", 0));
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
        self.record_sample_with_metered(slot, None, w_bytes, elapsed_ns, 0)
    }

    #[cold]
    #[inline(never)]
    fn record_sample_with_metered(
        &self,
        slot: usize,
        mfa_override: Option<(&'static str, &'static str, u8)>,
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
            mfa_override,
            next_stage,
            overruns,
            new_ewma,
            max_ns,
            (new_base, new_kb),
        );
        (new_base, new_kb, counted_overrun, warn)
    }
}

/// Computes the shallow input byte-weight `W` from argument `RawWord` headers:
/// constant-depth per argument, looping over the argument slice without deep
/// heap traversal (`0` for immediates/cons; exact `byte_len` for binaries;
/// `arity * 16` for `Tuple`, `FlatMap`, and `HAMT`).
#[inline(always)]
pub fn shallow_args_byte_weight(heap: &dreamvm_core_heap::HeapMut<'_>, args: &[BifVal<'_>]) -> u64 {
    let mut total: u64 = 0;
    for arg in args {
        let w = arg.raw(BIF_RAW);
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

/// What [`CoreBifRegistry::retire_dev_bifs`] did with the rows a crate's
/// new generation omits, as `(module, function, arity)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DevBifRetirement {
    /// Rows that no longer resolve.
    pub retired: Vec<(&'static str, &'static str, u8)>,
    /// Rows still serving because a loaded module's function entry calls
    /// them in place of its Erlang definition.
    pub kept: Vec<(&'static str, &'static str, u8)>,
}

pub struct CoreBifRegistry;

impl CoreBifRegistry {
    /// Atomically installs or updates a `#[bif]` / `#[rustler::nif]` entry from a `dreamvm dev`
    /// `cdylib` generation (`ADR 0066`), returning its stable dispatch `slot`.
    ///
    /// An MFA with a slot compiled into this executable keeps it: a loaded
    /// crate may add new MFAs but never replaces a linked one, and `None` is
    /// returned for such a registration.
    pub fn upsert_dev_bif(
        reg: &CoreBifRegistration,
        crate_name: &'static str,
        dylib_gen: u32,
    ) -> Option<usize> {
        let arity = u8::try_from(reg.arity).ok()?;
        let is_user_native = !crate_name.starts_with("dreamvm-");
        let is_rustler = !reg.is_public && reg.wants_process && is_user_native;
        let init_base = reg.base_cost.clamp(1, MAX_ADAPTIVE_BIF_REDS) as u16;
        let entry = DevBifEntry {
            module: reg.module,
            function: reg.function,
            arity,
            is_public: reg.is_public,
            base_cost: init_base,
            func: reg.func,
            reentrant: reg.reentrant,
            crate_name,
            dylib_gen,
            retired: false,
            replaces_loaded_code: false,
        };
        if ALL_CORE_BIF_INDEX.contains_key(&(reg.module, reg.function, arity)) {
            return None;
        }
        let mut table = DEV_BIF_TABLE
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        table.crate_generations.insert(crate_name, dylib_gen);
        let slot =
            if let Some(&existing_slot) = table.all_index.get(&(reg.module, reg.function, arity)) {
                let dyn_idx = existing_slot - DEV_DYNAMIC_BIF_BASE;
                let mut effective_public = reg.is_public;
                if let Some(dst) = table.dynamic_entries.get_mut(dyn_idx) {
                    if dst.replaces_loaded_code {
                        effective_public = true;
                    }
                    *dst = DevBifEntry {
                        is_public: effective_public,
                        replaces_loaded_code: dst.replaces_loaded_code,
                        ..entry
                    };
                }
                if let Some(adaptive_slot) = table.dynamic_adaptive.get_mut(dyn_idx) {
                    let eff_rustler = !effective_public && reg.wants_process && is_user_native;
                    *adaptive_slot = Arc::new(AdaptiveBifSlot::new(
                        init_base,
                        eff_rustler,
                        is_user_native,
                        dylib_gen,
                    ));
                }
                if effective_public {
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

    /// Resolves the public row a module loader replaces an Erlang function's
    /// entry with (excluding dev-reloaded rows).
    pub fn resolve_atoms_for_entry_patch(
        atoms: &AtomTable,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> Option<usize> {
        Self::resolve_atoms_for_entry_patch_checked(atoms, mod_atom, fun_atom, arity, false)
    }

    /// Resolves the public row a module loader replaces an Erlang function's
    /// entry with, including dev-reloaded rows only when `include_dev` is `true`,
    /// and records that loaded code now depends on it so [`Self::retire_dev_bifs`]
    /// keeps it.
    pub fn resolve_atoms_for_entry_patch_checked(
        atoms: &AtomTable,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
        include_dev: bool,
    ) -> Option<usize> {
        let slot = Self::resolve_atoms_checked(atoms, mod_atom, fun_atom, arity, include_dev)?;
        if include_dev && slot >= DEV_DYNAMIC_BIF_BASE {
            let mut table = DEV_BIF_TABLE.write().unwrap_or_else(|e| e.into_inner());
            let entry = table.dynamic_entries.get_mut(slot - DEV_DYNAMIC_BIF_BASE)?;
            if entry.retired || !entry.is_public {
                return None;
            }
            entry.replaces_loaded_code = true;
        }
        Some(slot)
    }

    /// Retires the rows `crate_name` registered before generation
    /// `dylib_gen` and did not register again in it.
    ///
    /// A retired MFA no longer resolves, so a call reaches its module's
    /// Erlang definition, as when a reloaded NIF library omits a function.
    /// A call site that cached the row's slot declines to that definition.
    /// The MFA keeps its slot: registering it again serves that slot's
    /// callers the new function.
    ///
    /// A row a loaded module's function entry was replaced with has no
    /// Erlang definition to return to, so it stays in service and is listed
    /// in [`DevBifRetirement::kept`]. The displaced instruction cannot be put
    /// back in place: a published module is shared, immutable code that
    /// running processes execute, and a rewritten copy would be a new load of
    /// the module, with old-code and purge effects BEAM code can observe.
    pub fn retire_dev_bifs(crate_name: &str, dylib_gen: u32) -> DevBifRetirement {
        let mut outcome = DevBifRetirement::default();
        if !HAS_DEV_BIF_OVERRIDES.load(core::sync::atomic::Ordering::Acquire) {
            return outcome;
        }
        let mut table = DEV_BIF_TABLE.write().unwrap_or_else(|e| e.into_inner());
        for entry in &mut table.dynamic_entries {
            if entry.crate_name != crate_name || entry.dylib_gen >= dylib_gen || entry.retired {
                continue;
            }
            let mfa = (entry.module, entry.function, entry.arity);
            if entry.replaces_loaded_code {
                outcome.kept.push(mfa);
            } else {
                entry.retired = true;
                outcome.retired.push(mfa);
            }
        }
        outcome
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
                    .dynamic_entries
                    .iter()
                    .filter(|e| e.crate_name == crate_name && !e.retired)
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
        include_dev: bool,
    ) -> Option<usize> {
        let idx_map = if include_private {
            &*ALL_CORE_BIF_INDEX
        } else {
            &*PUBLIC_CORE_BIF_INDEX
        };
        if let Some(&slot) = idx_map.get(&(module, name, arity)) {
            return Some(slot);
        }
        if include_dev && HAS_DEV_BIF_OVERRIDES.load(core::sync::atomic::Ordering::Acquire) {
            let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
            let dev_map = if include_private {
                &table.all_index
            } else {
                &table.public_index
            };
            if let Some(&slot) = dev_map.get(&(module, name, arity))
                && table
                    .dynamic_entries
                    .get(slot - DEV_DYNAMIC_BIF_BASE)
                    .is_some_and(|entry| !entry.retired)
            {
                return Some(slot);
            }
        }
        None
    }

    /// Resolves a public BIF by name, excluding process-global `dreamvm dev` registrations
    /// so non-dev VMs and `ScriptSandbox` isolates stay isolated from dev hot-reload overlays.
    #[inline]
    pub fn resolve_by_names(module: &str, name: &str, arity: u8) -> Option<usize> {
        Self::resolve_internal(module, name, arity, false, false)
    }

    /// Resolves a public BIF by name, consulting `dreamvm dev` registrations only when
    /// `include_dev` is `true`.
    #[inline]
    pub fn resolve_by_names_checked(
        module: &str,
        name: &str,
        arity: u8,
        include_dev: bool,
    ) -> Option<usize> {
        Self::resolve_internal(module, name, arity, false, include_dev)
    }

    #[inline]
    pub fn resolve_nif_stub_by_names(module: &str, name: &str, arity: u8) -> Option<usize> {
        Self::resolve_internal(module, name, arity, true, true)
    }

    /// Resolves a public or private NIF stub by name, consulting `dreamvm dev` registrations
    /// only when `include_dev` is `true`.
    #[inline]
    pub fn resolve_nif_stub_by_names_checked(
        module: &str,
        name: &str,
        arity: u8,
        include_dev: bool,
    ) -> Option<usize> {
        Self::resolve_internal(module, name, arity, true, include_dev)
    }

    /// Resolves a public BIF by interned atoms, excluding process-global `dreamvm dev`
    /// registrations.
    pub fn resolve_atoms(
        atoms: &AtomTable,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> Option<usize> {
        Self::resolve_atoms_checked(atoms, mod_atom, fun_atom, arity, false)
    }

    /// Resolves a public BIF by interned atoms, consulting `dreamvm dev` registrations only
    /// when `include_dev` is `true`.
    pub fn resolve_atoms_checked(
        atoms: &AtomTable,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
        include_dev: bool,
    ) -> Option<usize> {
        atoms
            .with_pair_str(mod_atom, fun_atom, |m, f| {
                Self::resolve_internal(m, f, arity, false, include_dev)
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
                | ("unicode", "characters_to_binary", 3)
        )
    }

    /// Resolves the native entry behind a `.beam` NIF stub. Rows that a `dreamvm dev`
    /// crate generation registered count only with `include_dev`, which a VM passes
    /// when it runs in dev-reload mode.
    pub fn resolve_nif_stub_atoms(
        atoms: &AtomTable,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
        include_dev: bool,
    ) -> Option<usize> {
        atoms
            .with_pair_str(mod_atom, fun_atom, |m, f| {
                Self::resolve_internal(m, f, arity, true, include_dev)
            })
            .flatten()
    }

    /// Returns the static table entries contributed by companion BIF crates.
    #[must_use]
    pub fn contrib_bif_entries() -> &'static [CoreBifEntry] {
        &CONTRIB_CORE_BIFS
    }

    /// Collects all unique public `(function, arity)` entries registered for `module`,
    /// excluding process-global `dreamvm dev` overlays.
    pub fn public_exports_for_module(module: &str) -> Vec<(&'static str, u8)> {
        Self::public_exports_for_module_checked(module, false)
    }

    /// Collects all unique public `(function, arity)` entries registered for `module`,
    /// including `dreamvm dev` overlays only when `include_dev` is `true`.
    pub fn public_exports_for_module_checked(
        module: &str,
        include_dev: bool,
    ) -> Vec<(&'static str, u8)> {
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
        if include_dev && HAS_DEV_BIF_OVERRIDES.load(core::sync::atomic::Ordering::Acquire) {
            let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
            for e in &table.dynamic_entries {
                if e.is_public
                    && !e.retired
                    && e.module == module
                    && !out.contains(&(e.function, e.arity))
                {
                    out.push((e.function, e.arity));
                }
            }
        }
        out
    }

    /// Whether native code provides NIFs for `module`. Rows that a `dreamvm dev` crate
    /// generation registered count only with `include_dev`, which a VM passes when it
    /// runs in dev-reload mode.
    #[must_use]
    pub fn has_module_nifs(module: &str, include_dev: bool) -> bool {
        INVENTORY_CORE_BIFS.iter().any(|e| e.module == module)
            || (include_dev
                && HAS_DEV_BIF_OVERRIDES.load(core::sync::atomic::Ordering::Acquire)
                && {
                    let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
                    table
                        .dynamic_entries
                        .iter()
                        .any(|e| e.module == module && !e.retired)
                })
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

    /// Returns `true` when `slot` lies in the dynamic `dreamvm dev` slot range.
    #[inline(always)]
    #[must_use]
    pub const fn is_dynamic_dev_slot(slot: usize) -> bool {
        slot >= DEV_DYNAMIC_BIF_BASE
    }

    /// Whether `slot`'s function can start a job off the scheduler and park
    /// its caller ([`CoreBifParksCaller`]), is registered as reentrant, or is a
    /// dynamic `dreamvm dev` slot, so it must not be speculatively probed.
    #[inline]
    #[must_use]
    pub fn parks_caller(slot: usize) -> bool {
        if slot < PARKING_BITSET_SLOTS && PARKING_SLOTS_READY.load(Ordering::Acquire) {
            return (PARKING_SLOTS_BITS[slot >> 6].load(Ordering::Relaxed) & (1u64 << (slot & 63)))
                != 0;
        }
        parks_caller_slow(slot)
    }

    /// Returns `true` when `slot` currently resolves to a same-pid reentrant `#[bif]`.
    ///
    /// Non-parking static slots return `false` via the `O(1)` atomic bitset without
    /// inspecting `INVENTORY_CORE_BIFS` or acquiring `DEV_BIF_TABLE`.
    #[inline]
    #[must_use]
    pub fn is_reentrant_slot(slot: usize, include_dev: bool) -> bool {
        if !Self::parks_caller(slot) {
            return false;
        }
        if slot >= DEV_DYNAMIC_BIF_BASE {
            if !include_dev || !HAS_DEV_BIF_OVERRIDES.load(Ordering::Acquire) {
                return false;
            }
            let table = DEV_BIF_TABLE
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return table
                .dynamic_entries
                .get(slot - DEV_DYNAMIC_BIF_BASE)
                .is_some_and(|entry| !entry.retired && entry.reentrant.is_some());
        }
        let inv_base = CORE_BIF_TABLE.len() + CONTRIB_CORE_BIFS.len();
        slot.checked_sub(inv_base)
            .and_then(|inv_idx| INVENTORY_CORE_BIFS.get(inv_idx))
            .is_some_and(|inv| inv.reentrant.is_some())
    }

    /// Captures a generation-consistent [`CoreBifRowSnapshot`] for `slot`.
    ///
    /// Static slots require zero locks (`adaptive: None`, `dylib_gen: 0`).
    /// Dynamic `dreamvm dev` slots return `None` when `!include_dev`, out of range, or
    /// retired, and otherwise capture the entry and its `Arc<AdaptiveBifSlot>` in one
    /// `DEV_BIF_TABLE` read lock.
    #[inline]
    #[must_use]
    pub fn snapshot_slot(slot: usize, include_dev: bool) -> Option<CoreBifRowSnapshot> {
        if slot >= DEV_DYNAMIC_BIF_BASE {
            if !include_dev || !HAS_DEV_BIF_OVERRIDES.load(Ordering::Acquire) {
                return None;
            }
            let table = DEV_BIF_TABLE
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let dyn_idx = slot - DEV_DYNAMIC_BIF_BASE;
            let entry = table.dynamic_entries.get(dyn_idx)?;
            if entry.retired {
                return None;
            }
            let adaptive = table.dynamic_adaptive.get(dyn_idx).cloned();
            return Some(CoreBifRowSnapshot {
                module: entry.module,
                function: entry.function,
                arity: entry.arity,
                is_public: entry.is_public,
                base_cost: entry.base_cost,
                dylib_gen: entry.dylib_gen,
                func: entry.func,
                reentrant: entry.reentrant,
                adaptive,
            });
        }
        if let Some(e) = CORE_BIF_TABLE.get(slot) {
            return Some(CoreBifRowSnapshot {
                module: e.module,
                function: e.name,
                arity: e.arity,
                is_public: true,
                base_cost: 1,
                dylib_gen: 0,
                func: e.func,
                reentrant: None,
                adaptive: None,
            });
        }
        let contrib_idx = slot - CORE_BIF_TABLE.len();
        if let Some(e) = CONTRIB_CORE_BIFS.get(contrib_idx) {
            return Some(CoreBifRowSnapshot {
                module: e.module,
                function: e.name,
                arity: e.arity,
                is_public: true,
                base_cost: 1,
                dylib_gen: 0,
                func: e.func,
                reentrant: None,
                adaptive: None,
            });
        }
        let inv_idx = contrib_idx - CONTRIB_CORE_BIFS.len();
        let inv = INVENTORY_CORE_BIFS.get(inv_idx)?;
        let arity = u8::try_from(inv.arity).ok()?;
        Some(CoreBifRowSnapshot {
            module: inv.module,
            function: inv.function,
            arity,
            is_public: inv.is_public,
            base_cost: inv.base_cost.clamp(1, MAX_ADAPTIVE_BIF_REDS) as u16,
            dylib_gen: 0,
            func: inv.func,
            reentrant: inv.reentrant,
            adaptive: None,
        })
    }

    /// Resolves `(module, function, arity)` metadata for `slot`.
    #[must_use]
    pub fn slot_mfa(slot: usize) -> Option<(&'static str, &'static str, u8)> {
        if slot >= DEV_DYNAMIC_BIF_BASE {
            let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
            let e = table.dynamic_entries.get(slot - DEV_DYNAMIC_BIF_BASE)?;
            return Some((e.module, e.function, e.arity));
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
        if slot >= DEV_DYNAMIC_BIF_BASE {
            let arc = {
                let table = DEV_BIF_TABLE.read().unwrap_or_else(|e| e.into_inner());
                table
                    .dynamic_adaptive
                    .get(slot - DEV_DYNAMIC_BIF_BASE)?
                    .clone()
            };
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
            let warn = s.maybe_latch_warning(slot, None, stage, overruns, ewma_ns, max_ns, costs);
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
            return call_with_adaptive_slot(
                slot,
                None,
                adaptive,
                env,
                args,
                tick,
                clock_fn,
                |env| Self::call(slot, env, args),
            );
        }

        Self::call_adaptive_dynamic_slow(slot, env, args, tick, clock_fn)
    }

    #[inline(always)]
    fn invoke_snapshot<'ctx, 'call, 'vm>(
        slot: usize,
        snap: &CoreBifRowSnapshot,
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        clear_bif_call_meta();
        let builtin_count = CORE_BIF_TABLE.len() + CONTRIB_CORE_BIFS.len();
        if slot < builtin_count {
            (snap.func)(env, args)
        } else if slot >= DEV_DYNAMIC_BIF_BASE {
            call_isolated(env, |env| env.enter_dev_leaf(|env| (snap.func)(env, args)))
        } else {
            call_isolated(env, |env| (snap.func)(env, args))
        }
    }

    /// Calls a previously captured [`CoreBifRowSnapshot`] with two-tier adaptive reduction
    /// accounting without re-reading `DEV_BIF_TABLE` for dynamic slots.
    ///
    /// Matches [`Self::call_adaptive`]'s `(ret, total_reds, counted_overrun, warn_opt)` contract.
    #[inline]
    pub fn call_snapshot<'ctx, 'call, 'vm>(
        slot: usize,
        snap: &CoreBifRowSnapshot,
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
        real_sample: Option<(u32, fn() -> u64)>,
    ) -> (BifRet<'call>, u32, bool, Option<FairnessWarningNotice>) {
        env.ctx.extra_reds = 0;
        env.ctx.input_bytes_hint = 0;
        let Some((tick, clock_fn)) = real_sample else {
            let ret = Self::invoke_snapshot(slot, snap, env, args);
            return (ret, 1u32.saturating_add(env.ctx.extra_reds), false, None);
        };
        let adaptive_ref = snap
            .adaptive
            .as_deref()
            .or_else(|| STATIC_ADAPTIVE_SLOTS.get(slot));
        if let Some(adaptive) = adaptive_ref {
            call_with_adaptive_slot(
                slot,
                Some((snap.module, snap.function, snap.arity)),
                adaptive,
                env,
                args,
                tick,
                clock_fn,
                |env| Self::invoke_snapshot(slot, snap, env, args),
            )
        } else {
            let ret = Self::invoke_snapshot(slot, snap, env, args);
            (ret, 1u32.saturating_add(env.ctx.extra_reds), false, None)
        }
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
        if slot < DEV_DYNAMIC_BIF_BASE || !HAS_DEV_BIF_OVERRIDES.load(Ordering::Acquire) {
            clear_bif_call_meta();
            return (BifRet::err(BifErr::BadArg), 1, false, None);
        }
        let fetched = {
            let table = DEV_BIF_TABLE
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let dyn_idx = slot - DEV_DYNAMIC_BIF_BASE;
            table
                .dynamic_entries
                .get(dyn_idx)
                .copied()
                .zip(table.dynamic_adaptive.get(dyn_idx).cloned())
        };
        let Some((dev_entry, adaptive)) = fetched else {
            clear_bif_call_meta();
            return (BifRet::err(BifErr::BadArg), 1, false, None);
        };
        if dev_entry.retired {
            clear_bif_call_meta();
            return (crate::yielding::decline_call(), 1, false, None);
        }
        call_with_adaptive_slot(
            slot,
            Some((dev_entry.module, dev_entry.function, dev_entry.arity)),
            &adaptive,
            env,
            args,
            tick,
            clock_fn,
            |env| {
                clear_bif_call_meta();
                call_isolated(env, |env| {
                    env.enter_dev_leaf(|env| (dev_entry.func)(env, args))
                })
            },
        )
    }

    /// Calls the BIF in `slot`.
    ///
    /// Linked `#[bif]` registrations and `dreamvm dev` entries run behind a panic
    /// boundary: a panic raises `error:rust_panic` in the caller and the VM
    /// survives. Explicit per-call reductions live directly on `env.ctx.extra_reds`.
    #[inline(always)]
    pub fn call<'ctx, 'call, 'vm>(
        slot: usize,
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        clear_bif_call_meta();
        if HAS_DEV_BIF_OVERRIDES.load(core::sync::atomic::Ordering::Acquire)
            && slot >= DEV_DYNAMIC_BIF_BASE
        {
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
            if dev_entry.retired {
                return crate::yielding::decline_call();
            }
            return call_isolated(env, |env| {
                env.enter_dev_leaf(|env| (dev_entry.func)(env, args))
            });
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

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn call_with_adaptive_slot<'ctx, 'call, 'vm>(
    slot: usize,
    mfa_override: Option<(&'static str, &'static str, u8)>,
    adaptive: &AdaptiveBifSlot,
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    tick: u32,
    clock_fn: fn() -> u64,
    invoke: impl FnOnce(&mut CoreBifEnv<'ctx, 'call, 'vm>) -> BifRet<'call>,
) -> (BifRet<'call>, u32, bool, Option<FairnessWarningNotice>) {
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
        let ret = invoke(&mut *env);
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
    let ret = invoke(&mut *env);
    let elapsed_ns = clock_fn().saturating_sub(t0);
    let eff_w_bytes = w_bytes.max(env.ctx.input_bytes_hint);
    let (new_base, new_kb, counted_overrun, warn) = adaptive.record_sample_with_metered(
        slot,
        mfa_override,
        eff_w_bytes,
        elapsed_ns,
        env.ctx.extra_reds,
    );
    let adaptive_reds = compute_adaptive_reds(new_base, new_kb, eff_w_bytes);
    (
        ret,
        adaptive_reds.saturating_add(env.ctx.extra_reds),
        counted_overrun,
        warn,
    )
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
            bif_panicked(env.meta.atoms)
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
    let tup = args[1].raw(BIF_RAW);
    let new_val = args[2].raw(BIF_RAW);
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
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, out))
}

fn cbif_erlang_tuple_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = args[0].raw(BIF_RAW);
    if w.0 == EMPTY_TUPLE_RAW {
        return BifRet::ok(BifVal::small(BIF_RAW, 0));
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
    BifRet::ok(BifVal::small(
        BIF_RAW,
        RawWord::header_payload(hdr.0) as i64,
    ))
}

fn cbif_erlang_map_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let m = args[0].raw(BIF_RAW);
    if !is_map_in_heap(&env.ctx.heap, m) {
        env.bad_culprit = m;
        return BifRet::err(BifErr::BadMap);
    }
    let read = env.turn_read();
    let n = dreamvm_core_heap::term_cmp::map_size(&read, m).unwrap_or(0);
    BifRet::ok(BifVal::small(BIF_RAW, n as i64))
}

fn cbif_erlang_byte_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::from_heap_result(
        BIF_RAW,
        binary_byte_size_raw(&env.ctx.heap, args[0].raw(BIF_RAW)),
    )
}

fn cbif_erlang_bit_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = args[0].raw(BIF_RAW);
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
    BifRet::ok(BifVal::small(BIF_RAW, bits))
}

fn cbif_erlang_length<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let mut cur = args[0].raw(BIF_RAW);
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
        BifRet::ok(BifVal::small(BIF_RAW, n))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn cbif_erlang_self<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, env.meta.self_pid))
}

fn cbif_erlang_make_ref<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let r = env
        .ctx
        .heap
        .alloc_local_ref(dreamvm_core_word::alloc_ref_id());
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, r))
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
        env.meta.atoms,
        args[0].raw(BIF_RAW),
        range as u64,
    ) {
        Ok(Some(h)) => BifRet::ok(BifVal::small(BIF_RAW, h as i64)),
        _ => BifRet::err(BifErr::BadArg),
    }
}

fn cbif_erlang_phash2_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_phash2(env, args[0].raw(BIF_RAW), 1_i64 << 27)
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
    eval_phash2(env, args[0].raw(BIF_RAW), range)
}

fn eval_phash2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    term: RawWord,
    range: i64,
) -> BifRet<'call> {
    let read = env.turn_read();
    match dreamvm_core_heap::portable_hash::make_hash2_turn_read(&read, env.meta.atoms, term) {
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
            BifRet::ok(BifVal::small(BIF_RAW, h as i64))
        }
        Err(_) => BifRet::err(BifErr::BadArg),
    }
}

fn cbif_erlang_iolist_to_binary<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let root = args[0].raw(BIF_RAW);
    if let Some(hooks) = CORE_YIELDING_HOOKS.get() {
        // OTP returns a bitstring of whole bytes itself, at any bit offset.
        if (hooks.is_whole_byte_bitstring)(&env.ctx.heap, root) {
            return BifRet::ok(args[0]);
        }
        return (hooks.list_to_binary)(env.ctx, root);
    }
    if root.is_nil() {
        return BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            alloc_binary_raw(&mut env.ctx.heap, &[]),
        ));
    }
    let read = env.turn_read();
    if read_binary(&read, read.brand(root)).is_some()
        || read_binary_bytes_any_offset(&read, read.brand(root)).is_some()
    {
        return BifRet::ok(args[0]);
    }
    if read.as_cons(read.brand(root)).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    let quota_cap = if dreamvm_core_heap::quota::has_active_isolate_quota() {
        dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
            acct.quota()
                .max_binary_bytes
                .min(acct.quota().max_total_bytes)
        })
        .unwrap_or(usize::MAX)
    } else {
        usize::MAX
    };
    let mut out = Vec::new();
    let mut overflow_len: Option<usize> = None;
    let mut post_overflow_steps = 0usize;
    const MAX_POST_OVERFLOW_STEPS: usize = 65_536;
    let try_append = |out: &mut Vec<u8>, overflow_len: &mut Option<usize>, bytes: &[u8]| {
        if overflow_len.is_some() {
            return;
        }
        let add_len = bytes.len();
        let Some(next_len) = out.len().checked_add(add_len) else {
            *overflow_len = Some(usize::MAX);
            return;
        };
        if next_len > crate::term_ops::MAX_BINARY_BYTES
            || (next_len > dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT && next_len > quota_cap)
            || out.try_reserve(add_len).is_err()
        {
            *overflow_len = Some(next_len);
            return;
        }
        out.extend_from_slice(bytes);
    };
    let mut stack = vec![root];
    'outer: while let Some(mut cur) = stack.pop() {
        while let Some((h, t)) = read.as_cons(read.brand(cur)) {
            if overflow_len.is_some() {
                post_overflow_steps += 1;
                if post_overflow_steps > MAX_POST_OVERFLOW_STEPS {
                    break 'outer;
                }
            }
            let hr = h.raw();
            let tr = t.raw();
            if let Some(b) = hr.as_small().and_then(|v| u8::try_from(v).ok()) {
                try_append(&mut out, &mut overflow_len, &[b]);
                cur = tr;
            } else if let Some(bv) = read_binary(&read, read.brand(hr)) {
                try_append(&mut out, &mut overflow_len, bv.as_slice());
                cur = tr;
            } else if let Some(bytes) = read_binary_bytes_any_offset(&read, read.brand(hr)) {
                try_append(&mut out, &mut overflow_len, &bytes);
                cur = tr;
            } else if hr.is_nil() {
                cur = tr;
            } else if read.as_cons(read.brand(hr)).is_some() {
                if !tr.is_nil() {
                    stack.push(tr);
                }
                cur = hr;
            } else {
                return BifRet::err(BifErr::BadArg);
            }
        }
        if cur.is_nil() {
            continue;
        }
        if overflow_len.is_some() {
            post_overflow_steps += 1;
            if post_overflow_steps > MAX_POST_OVERFLOW_STEPS {
                break;
            }
        }
        if let Some(bv) = read_binary(&read, read.brand(cur)) {
            try_append(&mut out, &mut overflow_len, bv.as_slice());
        } else if let Some(bytes) = read_binary_bytes_any_offset(&read, read.brand(cur)) {
            try_append(&mut out, &mut overflow_len, &bytes);
        } else {
            return BifRet::err(BifErr::BadArg);
        }
    }
    if let Some(attempted) = overflow_len {
        if attempted > dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT && attempted > quota_cap {
            let _ = dreamvm_core_heap::binary::check_offheap_binary_quota(attempted);
        }
        return BifRet::err(BifErr::SystemLimit);
    }
    match dreamvm_core_heap::binary::try_alloc_binary_raw(&mut env.ctx.heap, &out) {
        Ok(raw) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, raw)),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}

// ============================================================================
// `lists:*` Implementations
// ============================================================================

fn cbif_erlang_plusplus<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let lhs = args[0].raw(BIF_RAW);
    let rhs = args[1].raw(BIF_RAW);
    if lhs.is_nil() {
        return BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, rhs));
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
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, lhs))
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
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, acc))
}

fn cbif_lists_reverse_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    reverse_with_tail(env, args[0].raw(BIF_RAW), args[1].raw(BIF_RAW))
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
        BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, acc))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn cbif_lists_member<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let needle = args[0].raw(BIF_RAW);
    let mut cur = args[1].raw(BIF_RAW);
    let read = env.turn_read();
    while cur.tag() == TAG_CONS {
        let Some((h, t)) = read.as_cons(read.brand(cur)) else {
            return BifRet::err(BifErr::BadArg);
        };
        // OTP `lists:member/2` matches with exact equality (`=:=`)!
        if term_eq_exact(&read, Some(env.meta.atoms), needle, h.raw()) {
            return BifRet::ok(BifVal::atom(BIF_RAW, ATOM_TRUE));
        }
        cur = t.raw();
    }
    if cur.is_nil() {
        BifRet::ok(BifVal::atom(BIF_RAW, ATOM_FALSE))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

/// `lists:keyfind/3` and friends take the position only as an integer from one up to
/// OTP's largest small integer, `2^59 - 1`; any larger number is `badarg` like zero
/// and negative ones (`erl_bif_lists.c`, `keyfind`). That bound is pinned OTP 29.1.2
/// behavior (`is_small(Pos)` on its 60-bit small integers), not a DREAM limit: DREAM's
/// own small integers reach `2^60 - 1`, and no tuple is that long anyway.
fn parse_key_pos(w: RawWord) -> Option<usize> {
    const OTP_MAX_SMALL: i64 = (1 << 59) - 1;
    w.as_small()
        .filter(|pos| (1..=OTP_MAX_SMALL).contains(pos))
        .map(|pos| pos as usize)
}

/// The key as OTP's `keyfind` fast path compares it with float elements: cast to
/// `f64`, for exactly the integers OTP stores as small (`-2^59..2^59`). A larger key
/// is a bignum there and compares with `==`.
fn otp_small_key_as_float(key: RawWord) -> Option<f64> {
    const OTP_SMALL_RANGE: core::ops::Range<i64> = -(1 << 59)..(1 << 59);
    key.as_small()
        .filter(|small| OTP_SMALL_RANGE.contains(small))
        .map(|small| small as f64)
}

/// Shared by `lists:keyfind/3`, `keymember/3` and `keysearch/3`. Walks `list_w` for the first tuple whose element `pos_w` matches `key`, as OTP's
/// `keyfind`. A key in OTP's small-integer range takes OTP's fast path, which compares
/// each float element with the key cast to `f64`: it finds `{9007199254740992.0, _}`
/// for the key `9007199254740993` although `==` between those numbers is false. Any
/// other key, including a wider integer that OTP holds as a bignum, compares with `==`
/// without that cast.
pub fn lists_key_search(
    env: &CoreBifEnv<'_, '_, '_>,
    key: RawWord,
    pos_w: RawWord,
    list_w: RawWord,
) -> Result<Option<RawWord>, BifErr> {
    let Some(pos_1based) = parse_key_pos(pos_w) else {
        return Err(BifErr::BadArg);
    };
    let lossy_key = otp_small_key_as_float(key);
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
                None => term_eq_arith(&read, Some(env.meta.atoms), elem.raw(), key),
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
    match lists_key_search(
        env,
        args[0].raw(BIF_RAW),
        args[1].raw(BIF_RAW),
        args[2].raw(BIF_RAW),
    ) {
        Ok(Some(found)) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, found)),
        Ok(None) => BifRet::ok(BifVal::atom(BIF_RAW, ATOM_FALSE)),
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

/// Looks `key` up in `map`. A non-map records `map` as the `badmap` culprit.
fn lookup_map_key(
    env: &mut CoreBifEnv<'_, '_, '_>,
    map: RawWord,
    key: RawWord,
) -> Result<Option<RawWord>, BifErr> {
    let lookup = {
        let read = env.turn_read();
        map_get_general(&read, Some(env.meta.atoms), map, key, None)
    };
    lookup.map_err(|_| {
        env.bad_culprit = map;
        BifErr::BadMap
    })
}

fn cbif_erlang_is_map_key<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw(BIF_RAW);
    let map = args[1].raw(BIF_RAW);
    match lookup_map_key(env, map, key) {
        Ok(Some(_)) => BifRet::ok(BifVal::atom(BIF_RAW, ATOM_TRUE)),
        Ok(None) => BifRet::ok(BifVal::atom(BIF_RAW, ATOM_FALSE)),
        Err(e) => BifRet::err(e),
    }
}

fn cbif_maps_get_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw(BIF_RAW);
    let map = args[1].raw(BIF_RAW);
    match lookup_map_key(env, map, key) {
        Ok(Some(val)) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, val)),
        Ok(None) => {
            env.bad_culprit = key;
            BifRet::err(BifErr::BadKey)
        }
        Err(e) => BifRet::err(e),
    }
}

fn cbif_maps_get_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw(BIF_RAW);
    let map = args[1].raw(BIF_RAW);
    let default_val = args[2];
    match lookup_map_key(env, map, key) {
        Ok(Some(val)) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, val)),
        Ok(None) => BifRet::ok(default_val),
        Err(e) => BifRet::err(e),
    }
}

fn cbif_maps_find<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw(BIF_RAW);
    let map = args[1].raw(BIF_RAW);
    match lookup_map_key(env, map, key) {
        Ok(Some(val)) => {
            let tup = env.ctx.heap.alloc_tuple2(RawWord::atom(ATOM_OK), val);
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
        }
        Ok(None) => BifRet::ok(BifVal::atom(BIF_RAW, ATOM_ERROR)),
        Err(e) => BifRet::err(e),
    }
}

fn cbif_maps_put<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw(BIF_RAW);
    let val = args[1].raw(BIF_RAW);
    let map = args[2].raw(BIF_RAW);
    let subtag = env
        .ctx
        .heap
        .object_tail(map, TAG_BOXED)
        .and_then(|t| t.first())
        .map(|h| h.0 & HDR_SUBTAG_MASK);
    if !matches!(subtag, Some(HDR_FLATMAP | HDR_HAMT_NODE)) {
        env.bad_culprit = map;
        return BifRet::err(BifErr::BadMap);
    }
    // A trie places any key by its hash, so it needs no ordering pass.
    if subtag == Some(HDR_HAMT_NODE) {
        return BifRet::from_heap_result(
            BIF_RAW,
            map_put_raw(&mut env.ctx.heap, Some(env.meta.atoms), map, key, val),
        );
    }
    if !key.is_direct_ptr() {
        let all_imm = {
            let read = env.turn_read();
            collect_map_pairs(&read, map)
                .iter()
                .all(|(k, _)| !k.is_direct_ptr())
        };
        if all_imm {
            return BifRet::from_heap_result(
                BIF_RAW,
                map_put_raw(&mut env.ctx.heap, Some(env.meta.atoms), map, key, val),
            );
        }
    }
    let (pairs, replaced) = {
        let read = env.turn_read();
        let mut pairs = collect_map_pairs(&read, map);
        if let Some(pos) = pairs
            .iter()
            .position(|(k, _)| term_eq_exact(&read, Some(env.meta.atoms), *k, key))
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
                pairs
                    .sort_by(|(ka, _), (kb, _)| map_key_cmp(&read, Some(env.meta.atoms), *ka, *kb));
            }
            (pairs, false)
        }
    };
    if replaced {
        // The key set is unchanged, so the new version shares the keys tuple.
        let vals: Vec<RawWord> = pairs.iter().map(|(_, v)| *v).collect();
        return BifRet::from_heap_result(
            BIF_RAW,
            alloc_flatmap_sharing_keys(&mut env.ctx.heap, map, &vals),
        );
    }
    build_map_from_sorted_pairs(env, &pairs)
}

fn cbif_maps_remove<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw(BIF_RAW);
    let map = args[1].raw(BIF_RAW);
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
        return match hamt_remove_raw(&mut env.ctx.heap, Some(env.meta.atoms), map, key) {
            Ok(Some(new_map)) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, new_map)),
            Ok(None) => BifRet::ok(args[1]),
            Err(e) => BifRet::from_heap_result(BIF_RAW, Err(e)),
        };
    }
    let removed = {
        let read = env.turn_read();
        let mut pairs = collect_map_pairs(&read, map);
        let orig_len = pairs.len();
        pairs.retain(|(k, _)| !term_eq_exact(&read, Some(env.meta.atoms), *k, key));
        if pairs.len() == orig_len {
            None
        } else {
            if pairs.iter().all(|(k, _)| k.is_atom()) {
                pairs.sort_unstable_by_key(|(k, _)| k.0);
            } else {
                pairs
                    .sort_by(|(ka, _), (kb, _)| map_key_cmp(&read, Some(env.meta.atoms), *ka, *kb));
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
    let m1 = args[0].raw(BIF_RAW);
    let m2 = args[1].raw(BIF_RAW);
    if !is_map_in_heap(&env.ctx.heap, m1) {
        env.bad_culprit = m1;
        return BifRet::err(BifErr::BadMap);
    }
    if !is_map_in_heap(&env.ctx.heap, m2) {
        env.bad_culprit = m2;
        return BifRet::err(BifErr::BadMap);
    }
    // The same map twice or an empty side returns an argument. For two flatmaps, right keys
    // that cover the left keys return the right map, and right keys that are a proper subset
    // of the left keys build a new map sharing the left keys tuple. Result identity is
    // otherwise unspecified.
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
        return (hooks.maps_merge_start)(env.ctx, env.meta.atoms, m1, m2);
    }
    let merged = {
        let read = env.turn_read();
        let mut p1 = collect_map_pairs(&read, m1);
        let p2 = collect_map_pairs(&read, m2);
        for (k2, v2) in p2 {
            if let Some(pos) = p1
                .iter()
                .position(|(k1, _)| term_eq_exact(&read, Some(env.meta.atoms), *k1, k2))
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
                p1.sort_by(|(ka, _), (kb, _)| map_key_cmp(&read, Some(env.meta.atoms), *ka, *kb));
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
        return BifRet::from_heap_result(
            BIF_RAW,
            alloc_flatmap_sharing_keys(&mut env.ctx.heap, m1, &vals),
        );
    }
    build_map_from_sorted_pairs(env, &merged)
}

fn build_map_from_sorted_pairs<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    pairs: &[(RawWord, RawWord)],
) -> BifRet<'call> {
    if pairs.len() <= MAX_FLATMAP_ARITY {
        let keys: Vec<RawWord> = pairs.iter().map(|(k, _)| *k).collect();
        let vals: Vec<RawWord> = pairs.iter().map(|(_, v)| *v).collect();
        let flags = compute_flatmap_flags(&keys);
        let kt_word = alloc_flatmap_keys(&mut env.ctx.heap, &keys);
        BifRet::from_heap_result(
            BIF_RAW,
            alloc_flatmap_with_descriptor_raw(&mut env.ctx.heap, flags, kt_word, &vals),
        )
    } else {
        let map = alloc_hamt_from_pairs(&mut env.ctx.heap, Some(env.meta.atoms), pairs);
        BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, map))
    }
}

// ============================================================================
// `binary:*` Implementations
// ============================================================================

fn cbif_binary_part_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let bin = args[0].raw(BIF_RAW);
    let tup = args[1].raw(BIF_RAW);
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
    BifRet::from_heap_result(
        BIF_RAW,
        binary_part_signed_raw(&mut env.ctx.heap, bin, pos, len),
    )
}

fn cbif_binary_part_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(pos), Some(len)) = (args[1].as_small(), args[2].as_small()) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(
        BIF_RAW,
        binary_part_signed_raw(&mut env.ctx.heap, args[0].raw(BIF_RAW), pos, len),
    )
}

fn cbif_binary_copy_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    binary_copy(env, args[0].raw(BIF_RAW), 1)
}

fn cbif_binary_copy_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    // `term_to_Uint`: any count that is not a word-sized unsigned integer is `badarg`.
    let count = dreamvm_core_heap::bigint::to_i128_in_heap(&env.ctx.heap, args[1].raw(BIF_RAW))
        .and_then(|n| u64::try_from(n).ok());
    let Some(count) = count else {
        return BifRet::err(BifErr::BadArg);
    };
    binary_copy(env, args[0].raw(BIF_RAW), count)
}

/// Output bytes `binary:copy` writes per reduction.
const COPY_BYTES_PER_RED: usize = 1024;

/// Largest `binary:copy` output written within the call; a longer one is
/// filled over bounded slices ([`BinaryCopyFill`]), as OTP's copy traps.
const COPY_INLINE_BYTES: usize = 64 * 1024;

/// Repeats a whole-byte binary, which may start at a bit offset in its parent.
///
/// Pinned OTP `erl_bif_binary.c::do_binary_copy` reads `N` through
/// `term_to_Uint`, so a negative or wider value raises `badarg`. A count at or
/// past `ERTS_UINT_MAX / bit_size` raises `system_limit` before allocation, as
/// does a result past the per-binary construction cap. The subject's shape and
/// the output size come from its descriptor, so no bytes are read for an
/// empty result or a refused size.
fn binary_copy<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    subject: RawWord,
    count: u64,
) -> BifRet<'call> {
    use dreamvm_core_heap::binary::unwrap_bit_window_in_heap;

    let Some((_, _, bit_len)) = unwrap_bit_window_in_heap(&env.ctx.heap, subject) else {
        return BifRet::err(BifErr::BadArg);
    };
    if bit_len % 8 != 0 {
        return BifRet::err(BifErr::BadArg);
    }
    let unit_len = bit_len / 8;
    if count == 0 || unit_len == 0 {
        return BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            alloc_binary_raw(&mut env.ctx.heap, &[]),
        ));
    }
    if count >= u64::MAX / (bit_len as u64) {
        return BifRet::err(BifErr::SystemLimit);
    }
    let total_len = match usize::try_from(count)
        .ok()
        .and_then(|c| unit_len.checked_mul(c))
    {
        Some(len) if len <= MAX_BS_CREATE_BYTES => len,
        _ => return BifRet::err(BifErr::SystemLimit),
    };
    if total_len <= COPY_INLINE_BYTES {
        if total_len > 64
            && dreamvm_core_heap::binary::check_offheap_binary_quota(total_len).is_err()
        {
            return BifRet::err(BifErr::SystemLimit);
        }
        let unit = {
            let read = env.turn_read();
            let word = read.brand(subject);
            match read_binary(&read, word) {
                Some(view) => view.as_slice().to_vec(),
                None => match read_binary_bytes_any_offset(&read, word) {
                    Some(bytes) => bytes,
                    None => return BifRet::err(BifErr::BadArg),
                },
            }
        };
        let out = unit.repeat(total_len / unit_len);
        env.ctx
            .charge_work(u32::try_from(total_len / COPY_BYTES_PER_RED).unwrap_or(u32::MAX));
        return match dreamvm_core_heap::binary::try_alloc_binary_raw(&mut env.ctx.heap, &out) {
            Ok(w) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w)),
            Err(_) => BifRet::err(BifErr::SystemLimit),
        };
    }
    if dreamvm_core_heap::binary::check_offheap_binary_quota(total_len).is_err() {
        return BifRet::err(BifErr::SystemLimit);
    }
    let mut out: dreamvm_core_heap::region::TrackedBinVec =
        Vec::new_in(dreamvm_core_heap::origin_alloc::OriginAlloc::new());
    if out.try_reserve_exact(total_len).is_err() {
        return BifRet::err(BifErr::SystemLimit);
    }
    let mut roots =
        dreamvm_core_heap::ProcWordVec::new_in(dreamvm_core_heap::origin_alloc::OriginAlloc::new());
    roots.push(subject);
    crate::yielding::yield_core_bif(
        Box::new(BinaryCopyFill {
            unit_len,
            out,
            total_len,
        }),
        roots,
    )
}

/// A `binary:copy` output too long to write in one call: each slice appends
/// up to its budget of repeated `subject` bytes (rooted in `roots[0]`), and
/// the last publishes the binary without an upfront untracked `Vec<u8>` clone.
struct BinaryCopyFill {
    unit_len: usize,
    out: dreamvm_core_heap::region::TrackedBinVec,
    total_len: usize,
}

impl crate::yielding::CoreYieldingBif for BinaryCopyFill {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        _atoms: &AtomTable,
        _resources: &mut dreamvm_core_heap::cold_resources::ColdResourceTable,
        roots: &mut dreamvm_core_heap::ProcWordVec,
        reductions_budget: u32,
    ) -> crate::yielding::CoreYieldStep {
        use crate::yielding::CoreYieldStep;

        let start = self.out.len();
        let end = (reductions_budget.max(1) as usize)
            .saturating_mul(COPY_BYTES_PER_RED)
            .saturating_add(start)
            .min(self.total_len);
        let unit_len = self.unit_len;
        while self.out.len() < end {
            let have = self.out.len();
            if have < unit_len {
                let take = (unit_len - have).min(end - have);
                let subject = roots[0];
                let read = TurnRead::new(
                    [
                        &ctx.heap.young[..ctx.heap.young_top],
                        ctx.heap.old,
                        ctx.heap.lit,
                        &[],
                    ],
                    ctx.heap.bins,
                );
                let word = read.brand(subject);
                if let Some(view) = read_binary(&read, word) {
                    self.out
                        .extend_from_slice(&view.as_slice()[have..have + take]);
                } else if let Some((base_word, bit_off, _)) =
                    dreamvm_core_heap::binary::unwrap_bit_window_in_heap(&ctx.heap, subject)
                {
                    if let Some(view) = read_binary(&read, read.brand(base_word)) {
                        let src = view.as_slice();
                        let shift = (bit_off & 7) as u32;
                        let byte_start = (bit_off >> 3) + have;
                        if shift == 0 {
                            self.out
                                .extend_from_slice(&src[byte_start..byte_start + take]);
                        } else {
                            for i in 0..take {
                                let hi = src[byte_start + i] << shift;
                                let lo = src[byte_start + i + 1] >> (8 - shift);
                                self.out.push(hi | lo);
                            }
                        }
                    } else {
                        return CoreYieldStep::Failed {
                            err: BifErr::BadArg,
                            culprit: RawWord::nil(),
                            reductions: 1,
                        };
                    }
                } else {
                    return CoreYieldStep::Failed {
                        err: BifErr::BadArg,
                        culprit: RawWord::nil(),
                        reductions: 1,
                    };
                }
            } else {
                // The bytes so far repeat `unit`, so the next ones are a copy
                // of an earlier run at the same phase.
                let from = have % unit_len;
                let take = (have - from).min(end - have);
                self.out.extend_from_within(from..from + take);
            }
        }
        let reductions = u32::try_from((end - start).div_ceil(COPY_BYTES_PER_RED))
            .unwrap_or(u32::MAX)
            .max(1);
        if end < self.total_len {
            return CoreYieldStep::BudgetExhausted { reductions };
        }
        let filled = core::mem::replace(
            &mut self.out,
            Vec::new_in(dreamvm_core_heap::origin_alloc::OriginAlloc::new()),
        );
        let shared = Arc::new(dreamvm_core_heap::region::TrackedBinBox::from(filled));
        CoreYieldStep::Complete {
            result: dreamvm_core_heap::binary::alloc_shared_refc_bin_raw(&mut ctx.heap, shared),
            reductions,
        }
    }
}

fn cbif_erlang_make_fun_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(m_atom), Some(f_atom), Some(ar)) = (
        args[0].as_atom(BIF_RAW),
        args[1].as_atom(BIF_RAW),
        args[2].as_small(),
    ) else {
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
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, fun_w))
}

fn alloc_ascii_charlist(heap: &mut dreamvm_core_heap::HeapMut<'_>, s: &str) -> RawWord {
    let mut list = RawWord::nil();
    for b in s.bytes().rev() {
        list = heap.alloc_cons(RawWord::small(i64::from(b)), list);
    }
    list
}

fn format_external_identity_kind(
    env: &CoreBifEnv<'_, '_, '_>,
    word: RawWord,
    expected_kind: u8,
) -> Option<String> {
    let tail = env.ctx.heap.object_tail(word, TAG_BOXED)?;
    let hdr = dreamvm_core_word::HeaderWord(tail.first()?.0);
    if hdr.subtag_raw() != dreamvm_core_word::HDR_EXTERNAL_ID {
        return None;
    }
    let kind_ok = if expected_kind == dreamvm_core_word::erly_bridge::EXT_ID_KIND_REF {
        (hdr.flags() & 0b11) == expected_kind
    } else {
        hdr.flags() == expected_kind
    };
    if !kind_ok {
        return None;
    }
    if let Some(nodes) = env.meta.atoms.node_table()
        && let Some(text) =
            dreamvm_core_heap::term_printer::external_identity_text(nodes, env.meta.atoms, tail)
    {
        return Some(text);
    }
    dreamvm_core_heap::term_printer::external_identity_text(
        &env.meta.ets.nodes,
        env.meta.atoms,
        tail,
    )
}

fn cbif_erlang_pid_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = args[0].raw(BIF_RAW);
    let formatted = if let Some(local) = dreamvm_core_heap::term_printer::local_pid_text(w) {
        local
    } else if let Some(ext) =
        format_external_identity_kind(env, w, dreamvm_core_word::erly_bridge::EXT_ID_KIND_PID)
    {
        ext
    } else {
        return BifRet::err(BifErr::BadArg);
    };
    let list = alloc_ascii_charlist(&mut env.ctx.heap, &formatted);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, list))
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
    let mut cur = args[0].raw(BIF_RAW);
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
    // OTP resolves a nonzero channel (the atom index of a node name) through that
    // node's distribution entry and answers `badarg` unless the node is connected.
    // This layer keeps no connection state, so only this node's channel 0 resolves.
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
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, pid))
}

fn cbif_erlang_ref_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = args[0].raw(BIF_RAW);
    let Some(tail) = env.ctx.heap.object_tail(w, TAG_BOXED) else {
        return BifRet::err(BifErr::BadArg);
    };
    if tail.len() < 2 {
        return BifRet::err(BifErr::BadArg);
    }
    let sub = tail[0].0 & HDR_SUBTAG_MASK;
    let formatted = if sub == HDR_LOCAL_REF || sub == dreamvm_core_word::HDR_COLD_HANDLE {
        dreamvm_core_heap::term_printer::local_ref_text(tail[0].0, tail[1].0)
    } else if let Some(ext) =
        format_external_identity_kind(env, w, dreamvm_core_word::erly_bridge::EXT_ID_KIND_REF)
    {
        ext
    } else {
        return BifRet::err(BifErr::BadArg);
    };
    let list = alloc_ascii_charlist(&mut env.ctx.heap, &formatted);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, list))
}

fn cbif_erlang_port_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = args[0].raw(BIF_RAW);
    let formatted = if let Some(local) = dreamvm_core_heap::term_printer::local_port_text(w) {
        local
    } else if let Some(ext) =
        format_external_identity_kind(env, w, dreamvm_core_word::erly_bridge::EXT_ID_KIND_PORT)
    {
        ext
    } else {
        return BifRet::err(BifErr::BadArg);
    };
    let list = alloc_ascii_charlist(&mut env.ctx.heap, &formatted);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, list))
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
        BifRet::ok(BifVal::small(BIF_RAW, i64::from(env.ctx.extra_reds)))
    }

    #[test]
    fn adaptive_slot_cache_line_layout_and_overflow_safe_formula() {
        assert_eq!(core::mem::size_of::<AdaptiveBifSlot>(), 64);
        assert_eq!(core::mem::align_of::<AdaptiveBifSlot>(), 64);
        assert_eq!(compute_adaptive_reds(1, 0, 0), 1);
        assert_eq!(compute_adaptive_reds(1, 0, u64::MAX), 1);
        assert_eq!(compute_adaptive_reds(10, 4, 1024), 14);
        // Nearest-KiB rounding: a weighted charge below half a KiB rounds down, half rounds up.
        assert_eq!(compute_adaptive_reds(10, 1, 511), 10);
        assert_eq!(compute_adaptive_reds(10, 1, 512), 11);
        assert_eq!(compute_adaptive_reds(10, 3, 1535), 14);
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
            reentrant: None,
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
                hamt = map_put_raw(
                    &mut ctx.heap,
                    None,
                    hamt,
                    RawWord::small(i),
                    RawWord::small(i),
                )
                .unwrap();
            }
            let cons = ctx.heap.alloc_cons(RawWord::small(1), RawWord::nil());

            let b = |w: RawWord| BifVal::from_raw_unchecked_call(BIF_RAW, w);
            assert_eq!(
                shallow_args_byte_weight(&ctx.heap, &[BifVal::small(BIF_RAW, 42), b(cons)]),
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
                    &[BifVal::small(BIF_RAW, 7)],
                    Some((tick * 256, synthetic_clock_ns)),
                );
            }
            let stats = CoreBifRegistry::adaptive_stats(slot).expect("stats present");
            assert!(stats.base_cost > 100);

            // SimDriver (`real_sample = None`) MUST still charge exact `1 + extra_reds` (1 + 7 = 8)!
            let (_ret, sim_reds, overrun, warn) =
                CoreBifRegistry::call_adaptive(slot, &mut env, &[BifVal::small(BIF_RAW, 7)], None);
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
            assert_eq!(shallow_args_byte_weight(&ctx.heap, &[BifVal::from_raw_unchecked_call(BIF_RAW, large_list)]), 0);

            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            let b = |w: RawWord| BifVal::from_raw_unchecked_call(BIF_RAW, w);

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
            reentrant: None,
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
            reentrant: None,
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
    fn loaded_registrations_never_replace_a_compiled_in_slot() {
        let m = "test_dev_vis_static";
        let public = CoreBifRegistry::resolve_by_names(m, "pub_to_priv", 1)
            .expect("compiled-in public slot");
        let private = CoreBifRegistry::resolve_nif_stub_by_names(m, "priv_to_pub_to_priv", 1)
            .expect("compiled-in private slot");
        let loaded = |function, is_public| CoreBifRegistration {
            module: m,
            function,
            arity: 1,
            base_cost: 1,
            capability: None,
            is_public,
            wants_process: false,
            func: cbif_test_extra_reds,
            native_impl: "leaf-crate",
            origin: "unit",
            reentrant: None,
        };

        assert_eq!(
            CoreBifRegistry::upsert_dev_bif(&loaded("pub_to_priv", false), "vis_test", 1),
            None
        );
        assert_eq!(
            CoreBifRegistry::upsert_dev_bif(&loaded("priv_to_pub_to_priv", true), "vis_test", 2),
            None
        );
        assert_eq!(
            CoreBifRegistry::resolve_by_names(m, "pub_to_priv", 1),
            Some(public)
        );
        assert!(CoreBifRegistry::public_exports_for_module(m).contains(&("pub_to_priv", 1)));
        assert_eq!(
            CoreBifRegistry::resolve_by_names(m, "priv_to_pub_to_priv", 1),
            None
        );
        assert_eq!(
            CoreBifRegistry::resolve_nif_stub_by_names(m, "priv_to_pub_to_priv", 1),
            Some(private)
        );

        let added = CoreBifRegistry::upsert_dev_bif(&loaded("added_by_leaf", true), "vis_test", 3)
            .expect("a new MFA from any package is admitted");
        assert_eq!(
            CoreBifRegistry::resolve_by_names(m, "added_by_leaf", 1),
            None,
            "non-dev callers must stay isolated from process-global dev BIF registrations"
        );
        assert_eq!(
            CoreBifRegistry::resolve_by_names_checked(m, "added_by_leaf", 1, true),
            Some(added)
        );
    }

    #[test]
    fn a_generation_that_omits_a_row_retires_it() {
        let m = "test_dev_retire";
        let row = |function, is_public| CoreBifRegistration {
            module: m,
            function,
            arity: 1,
            base_cost: 1,
            capability: None,
            is_public,
            wants_process: false,
            func: cbif_test_extra_reds,
            native_impl: "leaf-crate",
            origin: "unit",
            reentrant: None,
        };
        let crate_name = "retire_test";
        CoreBifRegistry::upsert_dev_bif(&row("kept", true), crate_name, 1).unwrap();
        let dropped =
            CoreBifRegistry::upsert_dev_bif(&row("dropped", true), crate_name, 1).unwrap();
        CoreBifRegistry::upsert_dev_bif(&row("dropped_nif", false), crate_name, 1).unwrap();
        CoreBifRegistry::upsert_dev_bif(&row("kept", true), crate_name, 2).unwrap();

        let mut outcome = CoreBifRegistry::retire_dev_bifs(crate_name, 2);
        outcome.retired.sort_unstable();
        assert_eq!(outcome.retired, [(m, "dropped", 1), (m, "dropped_nif", 1)]);
        assert!(outcome.kept.is_empty());
        assert_eq!(
            CoreBifRegistry::retire_dev_bifs(crate_name, 2),
            DevBifRetirement::default()
        );
        assert_eq!(
            CoreBifRegistry::resolve_by_names(m, "kept", 1),
            None,
            "default non-dev lookup must not expose dev BIFs"
        );
        assert!(CoreBifRegistry::resolve_by_names_checked(m, "kept", 1, true).is_some());
        assert_eq!(
            CoreBifRegistry::resolve_by_names_checked(m, "dropped", 1, true),
            None
        );
        assert_eq!(
            CoreBifRegistry::resolve_nif_stub_by_names_checked(m, "dropped_nif", 1, true),
            None
        );
        assert!(CoreBifRegistry::public_exports_for_module(m).is_empty());
        assert_eq!(
            CoreBifRegistry::public_exports_for_module_checked(m, true),
            [("kept", 1)]
        );
        let summary = CoreBifRegistry::dev_crate_generations()
            .into_iter()
            .find(|s| s.crate_name == crate_name)
            .unwrap();
        assert_eq!((summary.dylib_gen, summary.bif_count), (2, 1));

        // A later generation that registers the row again revives its slot.
        assert_eq!(
            CoreBifRegistry::upsert_dev_bif(&row("dropped", true), crate_name, 3),
            Some(dropped)
        );
        assert_eq!(
            CoreBifRegistry::resolve_by_names_checked(m, "dropped", 1, true),
            Some(dropped)
        );
        assert_eq!(
            CoreBifRegistry::resolve_by_names_checked(m, "dropped", 1, false),
            None
        );
    }

    fn dummy_reentrant_start<'ctx, 'call, 'vm>(
        _env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        _args: &[BifVal<'call>],
        _caller_pid: RawWord,
        _dylib_gen: u32,
        _dev_entry_id: u64,
    ) -> Result<ReentrantStartOutcome, ReentrantStartErr> {
        Err(ReentrantStartErr::Fast(BifErr::BadArg))
    }

    fn cbif_ret_gen1<'call>(
        _env: &mut CoreBifEnv<'_, 'call, '_>,
        _args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        BifRet::ok(BifVal::small(BIF_RAW, 101))
    }

    fn cbif_ret_gen2<'call>(
        _env: &mut CoreBifEnv<'_, 'call, '_>,
        _args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        BifRet::ok(BifVal::small(BIF_RAW, 202))
    }

    inventory::submit! {
        CoreBifRegistration {
            module: "test_reentrant_static",
            function: "async_probe",
            arity: 0,
            base_cost: 3,
            capability: None,
            is_public: true,
            wants_process: true,
            func: cbif_ret_gen1,
            native_impl: "dreamvm-core-bif::test",
            origin: "unit",
            reentrant: Some(ReentrantBifEntry {
                schedule: ReentrantBifSchedule::Async,
                start: dummy_reentrant_start,
                error_info_module: Some("test_err_info"),
                dev_entry_id: 0,
            }),
        }
    }

    #[test]
    fn snapshot_slot_reentrant_flags_and_patched_visibility_contract() {
        assert_eq!(
            ReentrantBifSchedule::from_u8(0),
            Some(ReentrantBifSchedule::Async)
        );
        assert_eq!(
            ReentrantBifSchedule::from_u8(1),
            Some(ReentrantBifSchedule::Fiber)
        );
        assert_eq!(
            ReentrantBifSchedule::from_u8(2),
            Some(ReentrantBifSchedule::Thread)
        );
        assert_eq!(ReentrantBifSchedule::from_u8(3), None);

        // Static non-reentrant built-in slot.
        let hd_slot = CoreBifRegistry::resolve_by_names("erlang", "hd", 1).expect("hd/1");
        assert!(!CoreBifRegistry::is_dynamic_dev_slot(hd_slot));
        assert!(!CoreBifRegistry::is_reentrant_slot(hd_slot, false));
        let hd_snap = CoreBifRegistry::snapshot_slot(hd_slot, false).expect("hd snap");
        assert_eq!(
            (hd_snap.module, hd_snap.function, hd_snap.arity),
            ("erlang", "hd", 1)
        );
        assert!(hd_snap.is_public);
        assert_eq!(hd_snap.dylib_gen, 0);
        assert!(hd_snap.reentrant.is_none());
        assert!(hd_snap.adaptive.is_none());

        // Static inventory reentrant slot marks PARKING_SLOTS and reports is_reentrant_slot.
        let static_r = CoreBifRegistry::resolve_by_names("test_reentrant_static", "async_probe", 0)
            .expect("static reentrant");
        assert!(CoreBifRegistry::parks_caller(static_r));
        assert!(CoreBifRegistry::is_reentrant_slot(static_r, false));
        let static_snap = CoreBifRegistry::snapshot_slot(static_r, false).expect("static snap");
        assert_eq!(static_snap.base_cost, 3);
        let meta = static_snap.reentrant.expect("reentrant meta");
        assert_eq!(meta.schedule, ReentrantBifSchedule::Async);
        assert_eq!(meta.error_info_module, Some("test_err_info"));

        // Dynamic dev slot is always conservatively marked parking, snapshots atomically,
        // and `call_snapshot` runs the captured generation even after reload.
        let m = "test_dev_snapshot_contract";
        let gen1_reg = CoreBifRegistration {
            module: m,
            function: "swap_fn",
            arity: 0,
            base_cost: 5,
            capability: None,
            is_public: true,
            wants_process: false,
            func: cbif_ret_gen1,
            native_impl: "leaf-crate",
            origin: "unit",
            reentrant: None,
        };
        let slot = CoreBifRegistry::upsert_dev_bif(&gen1_reg, "snap_crate", 1).expect("gen1");
        assert!(CoreBifRegistry::is_dynamic_dev_slot(slot));
        assert!(CoreBifRegistry::parks_caller(slot));
        assert!(!CoreBifRegistry::is_reentrant_slot(slot, true));
        assert!(CoreBifRegistry::snapshot_slot(slot, false).is_none());
        let snap1 = CoreBifRegistry::snapshot_slot(slot, true).expect("snap1");
        assert_eq!((snap1.dylib_gen, snap1.base_cost), (1, 5));
        assert!(snap1.adaptive.is_some());

        // Reload gen2 as reentrant and verify `snap1` still dispatches gen1's func.
        let gen2_reg = CoreBifRegistration {
            func: cbif_ret_gen2,
            reentrant: Some(ReentrantBifEntry {
                schedule: ReentrantBifSchedule::Thread,
                start: dummy_reentrant_start,
                error_info_module: None,
                dev_entry_id: 42,
            }),
            ..gen1_reg
        };
        assert_eq!(
            CoreBifRegistry::upsert_dev_bif(&gen2_reg, "snap_crate", 2),
            Some(slot)
        );
        assert!(!CoreBifRegistry::is_reentrant_slot(slot, false));
        assert!(CoreBifRegistry::is_reentrant_slot(slot, true));
        let snap2 = CoreBifRegistry::snapshot_slot(slot, true).expect("snap2");
        assert_eq!(snap2.dylib_gen, 2);
        assert_eq!(snap2.reentrant.map(|r| r.dev_entry_id), Some(42));

        let mut owner = RegionOwner::with_capacity(256, 0);
        let atoms = AtomTable::new();
        let ets = EtsRegistry::new();
        let _ = owner.with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            let (ret, reds, _, _) =
                CoreBifRegistry::call_snapshot(slot, &snap1, &mut env, &[], None);
            assert_eq!(ret, BifRet::ok(BifVal::small(BIF_RAW, 101)));
            assert_eq!(reds, 1);
        });

        // Entry-patched dynamic row stays public if reloaded with `is_public = false`.
        let mod_a = atoms.intern(m);
        let fun_a = atoms.intern("patched_fn");
        let patched_pub = CoreBifRegistration {
            function: "patched_fn",
            is_public: true,
            ..gen1_reg
        };
        let pslot = CoreBifRegistry::upsert_dev_bif(&patched_pub, "snap_crate", 2).expect("patch");
        assert_eq!(
            CoreBifRegistry::resolve_atoms_for_entry_patch_checked(&atoms, mod_a, fun_a, 0, true),
            Some(pslot)
        );
        let patched_priv = CoreBifRegistration {
            is_public: false,
            ..patched_pub
        };
        assert_eq!(
            CoreBifRegistry::upsert_dev_bif(&patched_priv, "snap_crate", 3),
            Some(pslot)
        );
        assert_eq!(
            CoreBifRegistry::resolve_by_names_checked(m, "patched_fn", 0, true),
            Some(pslot)
        );
        assert!(
            CoreBifRegistry::snapshot_slot(pslot, true)
                .expect("patched snap")
                .is_public
        );
    }
}

#[cfg(test)]
mod binary_copy_tests {
    use super::*;
    use crate::RegionOwnerBifExt;
    use crate::yielding::{BifColdOutcome, CoreYieldStep, take_pending_cold_outcome};
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_heap::binary::sub_bitstring_slice_raw;
    use dreamvm_core_heap::cold_resources::ColdResourceTable;

    /// A long `binary:copy` output fills over bounded slices instead of in
    /// the call, and holds the subject's bytes, here three bytes starting
    /// three bits into their parent, repeated.
    #[test]
    fn long_copy_fills_in_bounded_slices() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(4096, 0);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                let parent = alloc_binary_raw(&mut env.ctx.heap, &[0x0A, 0x2B, 0x4C, 0x6D]);
                let subject = sub_bitstring_slice_raw(&mut env.ctx.heap, parent, 3, 24).unwrap();
                let unit = [0x51, 0x5A, 0x63];
                let count = 100_000usize;

                let small = BifVal::small(BIF_RAW, 2);
                let ret = cbif_binary_copy_2(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, subject), small],
                );
                let short = ret.into_result().unwrap().raw(crate::BIF_RAW);
                let read = env.turn_read();
                assert_eq!(
                    read_binary(&read, read.brand(short)).unwrap().as_slice(),
                    unit.repeat(2)
                );

                let ret = cbif_binary_copy_2(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, subject),
                        BifVal::small(BIF_RAW, count as i64),
                    ],
                );
                assert_eq!(ret, BifRet::cold_outcome(BIF_RAW));
                let Some(BifColdOutcome::Yield {
                    work: mut fill,
                    mut roots,
                }) = take_pending_cold_outcome().map(|b| *b)
                else {
                    panic!("a long copy yields");
                };
                let mut resources = ColdResourceTable::new();
                let mut slices = 0;
                let result = loop {
                    slices += 1;
                    match fill.step(env.ctx, &atoms, &mut resources, &mut roots, 16) {
                        CoreYieldStep::BudgetExhausted { reductions } => {
                            assert_eq!(reductions, 16);
                        }
                        CoreYieldStep::Complete { result, .. } => break result,
                        _ => panic!("binary:copy fill only pauses or completes"),
                    }
                };
                assert_eq!(slices, (3 * count).div_ceil(16 * COPY_BYTES_PER_RED));
                let read = env.turn_read();
                assert_eq!(
                    read_binary(&read, read.brand(result)).unwrap().as_slice(),
                    unit.repeat(count)
                );
            })
            .unwrap();
    }

    #[test]
    fn binary_copy_enforces_offheap_quota_before_allocating() {
        use dreamvm_core_heap::quota::{
            ExhaustionPolicy, IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
        };

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(4096, 0);
        let acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_binary_bytes: 32 * 1024,
            max_total_bytes: 256 * 1024,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::unlimited()
        });
        with_isolate_quota(Some(&acct), || {
            owner
                .with_bif_ctx(|ctx| {
                    let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                    let subj = alloc_binary_raw(&mut env.ctx.heap, &[0xAB; 1024]);
                    // 1024 * 64 = 64 KiB > 32 KiB binary quota -> refused with SystemLimit inline.
                    let ret_inline = cbif_binary_copy_2(
                        &mut env,
                        &[
                            BifVal::from_raw_unchecked_call(BIF_RAW, subj),
                            BifVal::small(BIF_RAW, 64),
                        ],
                    );
                    assert_eq!(ret_inline, BifRet::err(BifErr::SystemLimit));

                    // 1024 * 128 = 128 KiB > 64 KiB yielding threshold & > 32 KiB quota -> refused before yield.
                    let ret_yield = cbif_binary_copy_2(
                        &mut env,
                        &[
                            BifVal::from_raw_unchecked_call(BIF_RAW, subj),
                            BifVal::small(BIF_RAW, 128),
                        ],
                    );
                    assert_eq!(ret_yield, BifRet::err(BifErr::SystemLimit));
                    assert!(take_pending_cold_outcome().is_none());
                })
                .unwrap();
        });
    }

    #[test]
    fn parks_caller_atomic_bitset_matches_registered_parking_slots() {
        let _ = CoreBifRegistry::parks_caller(0);
        assert!(PARKING_SLOTS_READY.load(Ordering::Acquire));
        for slot in 0..(PARKING_BITSET_SLOTS + 64) {
            assert_eq!(
                CoreBifRegistry::parks_caller(slot),
                parks_caller_slow(slot),
                "atomic bitset mismatch at slot {slot}"
            );
        }
    }

    fn read_ascii_list(env: &CoreBifEnv<'_, '_, '_>, mut w: RawWord) -> String {
        let read = env.turn_read();
        let mut bytes = Vec::new();
        while let Some((h, t)) = read.as_cons(read.brand(w)) {
            bytes.push(h.raw().as_small().unwrap() as u8);
            w = t.raw();
        }
        assert!(w.is_nil(), "expected proper charlist");
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn pid_port_ref_to_list_format_external_identities_with_node_channel() {
        use dreamvm_core_word::NodeIdentityTable;
        use dreamvm_core_word::erly_bridge::{
            erly_pid_to_external_words, erly_port_to_external_words, erly_ref_to_external_identity,
        };
        use erly_symbols::{Atom, Pid, Port, Ref};

        let atoms = AtomTable::with_bootstrap();
        let nodes = Arc::new(NodeIdentityTable::new());
        atoms.attach_node_table(Arc::clone(&nodes));
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(4096, 0);

        let remote_name = "other@example";
        let remote_atom = Atom::from_static(remote_name);
        let expected_channel = atoms.intern(remote_name);

        let ext_pid = Pid::new(remote_atom.clone(), 42, 7, 3);
        let ext_port = Port::new(remote_atom.clone(), 99, 3);
        let ext_ref3 = Ref::new(remote_atom.clone(), 3, &[11, 22, 33]).unwrap();
        let ext_ref5 = Ref::new(remote_atom, 3, &[11, 22, 33, 44, 55]).unwrap();

        let alloc_boxed = |heap: &mut dreamvm_core_heap::HeapMut<'_>, words: &[RawWord]| {
            let top = heap.young_top;
            heap.young[top..top + words.len()].copy_from_slice(words);
            heap.young_top = top + words.len();
            RawWord::direct(TAG_BOXED, dreamvm_core_word::SPACE_YOUNG, top)
        };

        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);

                let pid_w = alloc_boxed(
                    &mut env.ctx.heap,
                    &erly_pid_to_external_words(&nodes, &ext_pid),
                );
                let port_w = alloc_boxed(
                    &mut env.ctx.heap,
                    &erly_port_to_external_words(&nodes, &ext_port),
                );
                let ref3_enc = erly_ref_to_external_identity(&nodes, &ext_ref3).unwrap();
                let ref3_w = alloc_boxed(&mut env.ctx.heap, ref3_enc.as_words());
                let ref5_enc = erly_ref_to_external_identity(&nodes, &ext_ref5).unwrap();
                let ref5_w = alloc_boxed(&mut env.ctx.heap, ref5_enc.as_words());

                let pid_out = cbif_erlang_pid_to_list_1(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, pid_w)],
                )
                .into_result()
                .unwrap();
                assert_eq!(
                    read_ascii_list(&env, pid_out.raw(crate::BIF_RAW)),
                    format!("<{expected_channel}.42.7>")
                );

                let port_out = cbif_erlang_port_to_list_1(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, port_w)],
                )
                .into_result()
                .unwrap();
                assert_eq!(
                    read_ascii_list(&env, port_out.raw(crate::BIF_RAW)),
                    format!("#Port<{expected_channel}.99>")
                );

                let ref3_out = cbif_erlang_ref_to_list_1(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, ref3_w)],
                )
                .into_result()
                .unwrap();
                assert_eq!(
                    read_ascii_list(&env, ref3_out.raw(crate::BIF_RAW)),
                    format!("#Ref<{expected_channel}.33.22.11>")
                );

                let ref5_out = cbif_erlang_ref_to_list_1(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, ref5_w)],
                )
                .into_result()
                .unwrap();
                assert_eq!(
                    read_ascii_list(&env, ref5_out.raw(crate::BIF_RAW)),
                    format!("#Ref<{expected_channel}.55.44.33.22.11>")
                );

                // Cross-kind rejection: each BIF must reject other external identity kinds.
                assert_eq!(
                    cbif_erlang_pid_to_list_1(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(BIF_RAW, port_w)]
                    ),
                    BifRet::err(BifErr::BadArg)
                );
                assert_eq!(
                    cbif_erlang_pid_to_list_1(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(BIF_RAW, ref3_w)]
                    ),
                    BifRet::err(BifErr::BadArg)
                );
                assert_eq!(
                    cbif_erlang_port_to_list_1(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(BIF_RAW, pid_w)]
                    ),
                    BifRet::err(BifErr::BadArg)
                );
                assert_eq!(
                    cbif_erlang_ref_to_list_1(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(BIF_RAW, pid_w)]
                    ),
                    BifRet::err(BifErr::BadArg)
                );
            })
            .unwrap();
    }

    #[test]
    fn standalone_iolist_to_binary_handles_unaligned_subbins_and_rejects_bad_tails() {
        use dreamvm_core_heap::binary::sub_bitstring_slice_raw;

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(4096, 0);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                // <<_:3, Sub:2/binary, _:5>> = <<0xAB, 0xCD, 0xEF>> -> Sub = <<0x5E, 0x6F>>.
                let orig = alloc_binary_raw(&mut env.ctx.heap, &[0xAB, 0xCD, 0xEF]);
                let unaligned = sub_bitstring_slice_raw(&mut env.ctx.heap, orig, 3, 16).unwrap();
                let partial = sub_bitstring_slice_raw(&mut env.ctx.heap, orig, 3, 5).unwrap();

                // Whole-byte unaligned sub-binary at root returns itself.
                let root_ret = cbif_erlang_iolist_to_binary(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, unaligned)],
                )
                .into_result()
                .unwrap();
                assert_eq!(root_ret.raw(crate::BIF_RAW), unaligned);

                // Inside a proper list and as an improper tail.
                let list = env.ctx.heap.alloc_cons(unaligned, RawWord::nil());
                let list_ret = cbif_erlang_iolist_to_binary(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, list)],
                )
                .into_result()
                .unwrap();
                let read = env.turn_read();
                assert_eq!(
                    read_binary(&read, read.brand(list_ret.raw(crate::BIF_RAW)))
                        .unwrap()
                        .as_slice(),
                    &[0x5E, 0x6F]
                );

                let improper = env.ctx.heap.alloc_cons(RawWord::small(1), unaligned);
                let imp_ret = cbif_erlang_iolist_to_binary(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, improper)],
                )
                .into_result()
                .unwrap();
                let read = env.turn_read();
                assert_eq!(
                    read_binary(&read, read.brand(imp_ret.raw(crate::BIF_RAW)))
                        .unwrap()
                        .as_slice(),
                    &[1, 0x5E, 0x6F]
                );

                // Partial-byte bitstring rejected at root, as head, and as improper tail.
                assert_eq!(
                    cbif_erlang_iolist_to_binary(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(BIF_RAW, partial)]
                    ),
                    BifRet::err(BifErr::BadArg)
                );
                let partial_head = env.ctx.heap.alloc_cons(partial, RawWord::nil());
                assert_eq!(
                    cbif_erlang_iolist_to_binary(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(BIF_RAW, partial_head)]
                    ),
                    BifRet::err(BifErr::BadArg)
                );
                let partial_tail = env.ctx.heap.alloc_cons(RawWord::small(1), partial);
                assert_eq!(
                    cbif_erlang_iolist_to_binary(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(BIF_RAW, partial_tail)]
                    ),
                    BifRet::err(BifErr::BadArg)
                );

                // Non-iodata improper byte tail `[1 | 2]` must raise BadArg.
                let bad_byte_tail = env
                    .ctx
                    .heap
                    .alloc_cons(RawWord::small(1), RawWord::small(2));
                assert_eq!(
                    cbif_erlang_iolist_to_binary(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(BIF_RAW, bad_byte_tail)]
                    ),
                    BifRet::err(BifErr::BadArg)
                );
            })
            .unwrap();
    }

    #[test]
    fn standalone_iolist_to_binary_bounds_exponential_dag_and_isolate_quota() {
        use dreamvm_core_heap::quota::{
            IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
        };

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();

        // Part 1: 30-level shared DAG `[B, B]` exceeding `MAX_BINARY_BYTES` (256 MiB)
        // in <= 128 heap words must fail with `SystemLimit` immediately without OOM.
        let mut owner = RegionOwner::with_capacity(256, 0);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                // Leaf binary is 16 MiB + 1 byte (2 heap words as RefcBin).
                // 30 levels of `[cur | cur]` add 60 heap words and expand to
                // `2^30 * (16 MiB + 1) > 16 PiB` without the ceiling.
                let leaf = vec![0x5Au8; 16 * 1024 * 1024 + 1];
                let mut dag = alloc_binary_raw(&mut env.ctx.heap, &leaf);
                for _ in 0..30 {
                    dag = env.ctx.heap.alloc_cons(dag, dag);
                }
                assert!(env.ctx.heap.young_top <= 64);
                assert_eq!(
                    cbif_erlang_iolist_to_binary(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(BIF_RAW, dag)]
                    ),
                    BifRet::err(BifErr::SystemLimit)
                );
            })
            .unwrap();

        // Part 2: active `IsolateMemoryQuota` bounds both incremental expansion and
        // final `try_alloc_binary_raw` allocation.
        let mut q_owner = RegionOwner::with_capacity(256, 0);
        q_owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                let leaf = alloc_binary_raw(&mut env.ctx.heap, &[0xAB; 128]);
                let mut dag = leaf;
                for _ in 0..30 {
                    dag = env.ctx.heap.alloc_cons(dag, dag);
                }
                let tight = IsolateQuotaAccount::new(IsolateMemoryQuota {
                    max_binary_bytes: 512,
                    ..IsolateMemoryQuota::unlimited()
                });
                let ret = with_isolate_quota(Some(&tight), || {
                    cbif_erlang_iolist_to_binary(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(BIF_RAW, dag)],
                    )
                });
                assert_eq!(ret, BifRet::err(BifErr::SystemLimit));

                // Also verify a smaller list that stays within `max_binary_bytes` itself
                // fails via `try_alloc_binary_raw` when live binary bytes leave no headroom.
                let pair = env.ctx.heap.alloc_cons(leaf, leaf);
                let tight_existing = IsolateQuotaAccount::new(IsolateMemoryQuota {
                    max_binary_bytes: 300,
                    ..IsolateMemoryQuota::unlimited()
                });
                let ret2 = with_isolate_quota(Some(&tight_existing), || {
                    // Pre-charge 200 live binary bytes by allocating a 200-byte RefcBin inside
                    // the quota scope so the 256-byte iolist passes `quota_cap` (300) during
                    // collection and is caught by `try_alloc_binary_raw`.
                    let _pre = dreamvm_core_heap::binary::try_alloc_binary_raw(
                        &mut env.ctx.heap,
                        &[0x11; 200],
                    )
                    .unwrap();
                    cbif_erlang_iolist_to_binary(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(BIF_RAW, pair)],
                    )
                });
                assert_eq!(ret2, BifRet::err(BifErr::SystemLimit));

                // Part 3: `[>quota prefix, bad_atom]` must raise `BadArg` without recording a
                // false quota refusal or tripping `TerminateIsolate`.
                let big_prefix = alloc_binary_raw(&mut env.ctx.heap, &[0x22; 600]);
                let inner_bad = env
                    .ctx
                    .heap
                    .alloc_cons(RawWord::atom(atoms.intern("bad")), RawWord::nil());
                let bad_tail_list = env.ctx.heap.alloc_cons(big_prefix, inner_bad);
                let bad_quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
                    max_binary_bytes: 512,
                    ..IsolateMemoryQuota::unlimited()
                });
                let ret3 = with_isolate_quota(Some(&bad_quota), || {
                    cbif_erlang_iolist_to_binary(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(BIF_RAW, bad_tail_list)],
                    )
                });
                assert_eq!(ret3, BifRet::err(BifErr::BadArg));
                assert_eq!(bad_quota.last_refusal_kind(), None);
            })
            .unwrap();
    }
}

#[cfg(test)]
mod otp_argument_contract_tests {
    use super::*;
    use crate::RegionOwnerBifExt;
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_heap::binary::sub_bitstring_slice_raw;

    /// The bytes of the binary a successful `iolist_to_binary/1` returned.
    fn flattened(env: &mut CoreBifEnv<'_, '_, '_>, ret: BifRet<'_>) -> Result<Vec<u8>, BifErr> {
        let val = ret.into_result()?;
        Ok(env
            .as_aligned_bytes(val.raw(crate::BIF_RAW))
            .expect("iolist_to_binary returns a whole-byte binary")
            .into_vec())
    }

    fn with_env(f: impl FnOnce(&mut CoreBifEnv<'_, '_, '_>, &AtomTable)) {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(512, 512);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                f(&mut env, &atoms);
            })
            .unwrap();
    }

    /// OTP 29.1.2: `iolist_to_binary([1|<<2>>])` and `[[1|<<2>>]|<<3>>]` flatten, while
    /// `[<<1>>|2]`, `[[1|2]]`, `[[]|5]`, `[1|<<1:3>>]` and a list with `<<1:3>>` as an
    /// element are `badarg`: a tail is a binary or a list, never a byte, and an element
    /// is a byte, a binary or a list.
    #[test]
    fn standalone_iolist_flattening_keeps_tails_apart_from_elements() {
        with_env(|env, _| {
            let flatten = |env: &mut CoreBifEnv<'_, '_, '_>, term| {
                let ret = cbif_erlang_iolist_to_binary(
                    env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, term)],
                );
                flattened(env, ret)
            };
            let bin = |env: &mut CoreBifEnv<'_, '_, '_>, bytes: &[u8]| {
                alloc_binary_raw(&mut env.ctx.heap, bytes)
            };
            let cons = |env: &mut CoreBifEnv<'_, '_, '_>, h, t| env.ctx.heap.alloc_cons(h, t);
            let byte = |n: i64| RawWord::small(n);
            let nil = RawWord::nil();

            let b2 = bin(env, &[2]);
            let t = cons(env, byte(1), b2);
            assert_eq!(flatten(env, t), Ok(vec![1, 2]));

            let b3 = bin(env, &[3]);
            let inner = cons(env, byte(1), b2);
            let t = cons(env, inner, b3);
            assert_eq!(flatten(env, t), Ok(vec![1, 2, 3]));

            let b1 = bin(env, &[1]);
            let t = cons(env, b1, byte(2));
            assert_eq!(flatten(env, t), Err(BifErr::BadArg));

            let improper = cons(env, byte(1), byte(2));
            let t = cons(env, improper, nil);
            assert_eq!(flatten(env, t), Err(BifErr::BadArg));

            let t = cons(env, nil, byte(5));
            assert_eq!(flatten(env, t), Err(BifErr::BadArg));

            let three_bits = bin(env, &[0b0010_0000]);
            let three_bits = sub_bitstring_slice_raw(&mut env.ctx.heap, three_bits, 0, 3).unwrap();
            let t = cons(env, byte(1), three_bits);
            assert_eq!(flatten(env, t), Err(BifErr::BadArg));
            let t = cons(env, three_bits, nil);
            assert_eq!(flatten(env, t), Err(BifErr::BadArg));

            // A byte-valued tail that is not a byte is still no tail.
            let t = cons(env, byte(1), byte(300));
            assert_eq!(flatten(env, t), Err(BifErr::BadArg));
        });
    }

    /// OTP 29.1.2 (`erl_iolist.c`) takes whole-byte bitstrings at any bit offset, as the
    /// whole iolist and as a fragment of one.
    #[test]
    fn standalone_iolist_flattening_reads_whole_byte_bitstrings_at_any_offset() {
        with_env(|env, _| {
            // 3 bits in, 16 bits long: `<<2#11010011, 2#00000110>>` out of
            // `<<2#10111010, 2#01100000, 2#11000000>>`.
            let src = alloc_binary_raw(&mut env.ctx.heap, &[0b1011_1010, 0b0110_0000, 0b1100_0000]);
            let shifted = sub_bitstring_slice_raw(&mut env.ctx.heap, src, 3, 16).unwrap();
            let expected = vec![0b1101_0011, 0b0000_0110];

            // The whole argument is returned as is, without a copy.
            let ret = cbif_erlang_iolist_to_binary(
                env,
                &[BifVal::from_raw_unchecked_call(BIF_RAW, shifted)],
            );
            assert_eq!(
                ret,
                BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, shifted))
            );

            // As an element and as a tail of a list it is flattened bit-aligned.
            let tail = env.ctx.heap.alloc_cons(RawWord::small(9), shifted);
            let ret = cbif_erlang_iolist_to_binary(
                env,
                &[BifVal::from_raw_unchecked_call(BIF_RAW, tail)],
            );
            let mut want = vec![9];
            want.extend_from_slice(&expected);
            assert_eq!(flattened(env, ret), Ok(want));

            let element = env.ctx.heap.alloc_cons(shifted, RawWord::nil());
            let ret = cbif_erlang_iolist_to_binary(
                env,
                &[BifVal::from_raw_unchecked_call(BIF_RAW, element)],
            );
            assert_eq!(flattened(env, ret), Ok(expected));
        });
    }

    /// OTP 29.1.2 `lists:keyfind(a, 2^59 - 1, [])` is `false` and `lists:keyfind(a,
    /// 2^59, [])` is `badarg`: the position is an OTP small integer from one up, and
    /// DREAM's own smalls go one bit further.
    #[test]
    fn key_search_positions_stop_at_otps_largest_small_integer() {
        with_env(|env, atoms| {
            let key = RawWord::atom(atoms.intern("a"));
            let search = |env: &CoreBifEnv<'_, '_, '_>, pos: i64| {
                lists_key_search(env, key, RawWord::small(pos), RawWord::nil())
            };
            assert_eq!(search(env, 1), Ok(None));
            assert_eq!(search(env, (1 << 59) - 1), Ok(None));
            assert_eq!(search(env, 1 << 59), Err(BifErr::BadArg));
            assert_eq!(search(env, (1 << 60) - 1), Err(BifErr::BadArg));
            assert_eq!(search(env, 0), Err(BifErr::BadArg));
            assert_eq!(search(env, -1), Err(BifErr::BadArg));
        });
    }

    /// OTP 29.1.2 casts a small-integer key (`-2^59..2^59`) to `f64` before comparing
    /// it with a float element, so `2^53 + 1` finds `{float(2^53)}`; a wider key is a
    /// bignum there and compares exactly, so `2^59 + 1` does not find `{float(2^59)}`.
    #[test]
    fn key_search_casts_only_otp_small_keys_to_float() {
        with_env(|env, _| {
            let mut find = |key: i64, float: f64| {
                let elem = env.ctx.heap.alloc_float(float);
                let tuple = env.ctx.heap.alloc_tuple(&[elem]);
                let list = env.ctx.heap.alloc_cons(tuple, RawWord::nil());
                let found = lists_key_search(env, RawWord::small(key), RawWord::small(1), list);
                found.unwrap().is_some()
            };
            // The lossy cast reaches every OTP small integer.
            assert!(find((1 << 53) + 1, (1u64 << 53) as f64));
            assert!(find((1 << 59) - 1, (1u64 << 59) as f64));
            assert!(find(-(1 << 59), -((1u64 << 59) as f64)));
            // Past it the comparison is exact.
            assert!(find(1 << 59, (1u64 << 59) as f64));
            assert!(!find((1 << 59) + 1, (1u64 << 59) as f64));
            assert!(!find(-(1 << 59) - 1, -((1u64 << 59) as f64)));
        });
    }
}
